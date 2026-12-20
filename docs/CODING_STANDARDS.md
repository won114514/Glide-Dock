# Glide-Dock 代码开发规范

本规范依据当前工作区（`v0.6.9`，Rust Edition `2024`，`rust-version = "1.95"`）的实际架构与源码约束制定，用于指导功能开发、模块重构、代码评审与提测验收。

---

## 1. 工作区分层与依赖边界

工作区严格分为**纯领域内核**、**平台与基础设施库**、**可执行组合根**三层，禁止逆向依赖或把 Windows API 泄露到平台无关库中。

```mermaid
flowchart TD
    subgraph L3["L3 · 可执行组合根"]
        App["app (glide-dock)"]
        Settings["settings-ui (glide-settings)"]
        Bootstrap["bootstrapper (glide-bootstrap)"]
        Installer["installer (glide-setup)"]
        Uninstaller["uninstaller (glide-uninstall)"]
    end

    subgraph L2["L2 · 基础设施与系统边界库"]
        Storage["dock-storage (0 unsafe / 无 Win32)"]
        Render["dock-render (0 unsafe / 无 Win32)"]
        Platform["dock-platform-windows (Win32 / COM / DWrite / WUC / WinHTTP)"]
    end

    subgraph L1["L1 · 纯领域内核"]
        Core["dock-core (#![forbid(unsafe_code)] / 仅依赖 serde)"]
    end

    App --> Core
    App --> Storage
    App --> Render
    App --> Platform
    Settings --> Core
    Settings --> Platform
    Bootstrap --> Core
    Bootstrap --> Platform
    Installer --> Core
    Installer --> Storage
    Installer --> Platform
    Uninstaller --> Core
    Uninstaller --> Storage
    Uninstaller --> Platform
    Storage --> Core
    Render --> Core
    Platform --> Core
```

### 各成员强制约束

| 成员 | Crate 属性 | 强制依赖与职责边界 |
| --- | --- | --- |
| `crates/dock-core` | `#![forbid(unsafe_code)]`、`#![warn(missing_docs)]` | 仅允许纯数据模型、布局几何、动效算法、IPC 类型与 `LockRecover`；**严禁**引入 `windows`、图形库、文件系统 I/O 或 UI 框架 |
| `crates/dock-storage` | `#![warn(missing_docs)]` | 负责 `config.json` 读写、迁移与目录定位；**严禁**引入 `windows` 与 `unsafe`；Schema 迁移必须在 `serde_json::Value` 层完成 |
| `crates/dock-render` | `#![warn(missing_docs)]` | 负责平台无关的 `DockFrame` / `DrawCommand` 生成与 `tiny-skia` 光栅化；**严禁**引入 `windows` 与 `unsafe`；所有内部缓存必须设定容量上限 |
| `crates/dock-platform-windows` | `#![warn(missing_docs)]` | Win32 / COM / DirectWrite / Windows.UI.Composition / WinHTTP 的系统封装层；优先在此沉淀可复用的 RAII 封装与安全原语 |
| `app` (`glide-dock`) | 组合根 | **唯一**有权落盘 `config.json` 的进程；图形后端异常必须可单向回退至 `tiny-skia` CPU 路径 |
| `settings-ui` (`glide-settings`) | 独立 Slint 进程 | **严禁**直接写 `config.json`；所有变更通过 `WM_COPYDATA` 发送给主进程 |
| `bootstrapper` (`glide-bootstrap`) | Win32 + Direct2D/DirectWrite | 轻量在线引导安装器（`Glide-Dock-WebSetup.exe`）；严禁引入 Slint 或 WebView2；下载与校验统一复用 `dock-platform-windows` |
| `installer` (`glide-setup`) | 原生 Slint 1.19 | 业务与系统状态变更统一收口在 `installer/src/engine/`，并保持对 `flow_tests` 虚拟沙箱的兼容 |
| `uninstaller` (`glide-uninstall`) | 条件编译卸载程序 | 通过 `#[cfg(glide_uninstaller)]` 复用 `installer/src/engine/`，安装/升级命令与载荷必须在编译期裁剪 |

---

## 2. 模块拆分、命名与注释规范

1. **按职责纵向拆分，避免巨型单文件**：
   - `app/src/app/` 拆分为 `mod`、`input`、`items`、`menu`、`tray_menu`、`render`、`settings`、`diagnostics`、`frame_stats`。
   - `app/src/presenter/` 拆分为 `mod`、`gpu`、`d2d`、`mask`。
   - `app/src/update/` 拆分为 `mod`、`provider`、`storage`。
   - `crates/dock-core/src/motion/` 拆分为 `mod`、`tuning`、`hover`、`press`、`launch`、`status`、`compose`；`magnification/` 拆分为 `mod`、`anchors`、`controller`、`influence`、`settings`、`smoothing`。
   - `crates/dock-render/src/` 拆分为 `lib`、`scene`、`frame`、`painter`、`cache`、`icons`、`menu`、`shadow`、`text`、`text_backend`、`glyphs`、`preview/{mod,wallpaper,glass,icons}`。
   - `settings-ui/src/` 拆分为 `main`、`ipc`、`settings_window`、`font_manager_window`、`update_window`、`notice`、`fonts`、`preview`；`ui/` 拆分为 `styles`、`components`、`window-controls`、`font-manager`、`update-window`、`notice-dialog`、`settings` 与 `pages/*.slint`。
   - `bootstrapper/src/` 拆分为 `main`、`downloader`、`ui`。
   - `installer/src/` 在原生模式下包含 `native.rs`、`native/picker.rs`，以及根目录 `wizard.slint`、`interactions.slint`、`operation-stage.slint` 和 `assets/fonts/`；公共引擎 `installer/src/engine/` 拆分为 `mod`、`apps`、`install`、`uninstall`、`registry`、`shortcuts`、`validation`。
2. **公共 API 文档完整**：所有 `crates/*` 均启用 `#![warn(missing_docs)]` 且 CI 强制 `clippy ... -- -D warnings`。新增 `pub` 模块、结构体、枚举、变体与方法必须配有准确的 rustdoc，说明职责、单位（DIP vs 物理像素）与前置约束，不要机械复述字段名。
3. **注释解释“为什么”而非“做什么”**：关键防重入顺序（例如延迟处理 `WM_DPICHANGED`）、降级条件、Win32/DWM 兼容 quirk、延迟初始化动机（例如为什么懒初始化 STA COM 与 D2D 阴影效果）必须写明原因。
4. **命名与文件约定**：
   - 后台工作线程统一使用 `glide-*` 前缀命名（通过 `std::thread::Builder::new().name(...)` 创建）。
   - 系统互斥量统一使用 `Local\Glide-Dock.*` 命名空间（`SingleInstance`、`Guard`、`Setup.Operation`）。
   - 窗口类名统一使用 `Glide-Dock.*` 前缀（`DockWindow`、`MenuWindow`、`GlassBackdrop`、`SettingsIpc`）。

---

## 3. `unsafe` 边界、RAII 与异常安全

### 3.1 `unsafe` 最小化与分级边界

- **零 `unsafe` 区域（严格保持）**：
  - `crates/dock-core`（编译期 `#![forbid(unsafe_code)]` 强制）
  - `crates/dock-storage`、`crates/dock-render`
  - `app/src/` 中的纯业务逻辑文件：`preview.rs`、`text.rs`、`app/settings.rs`、`presenter/mod.rs`、`presenter/mask.rs`、`update/provider.rs`、`update/storage.rs`
  - `settings-ui/src/` 中的窗口与字体逻辑：`settings_window.rs`、`font_manager_window.rs`、`update_window.rs`、`notice.rs`、`fonts.rs`、`preview.rs`
  - `bootstrapper/src/main.rs`
  - `installer/src/` 中的策略与事务编排：`elevation.rs`、`version.rs`、`flow_tests.rs`、`native/picker.rs`、`engine/{apps,install,registry,uninstall}.rs`
- **受控 `unsafe` 区域**：仅限系统边界模块（`crates/dock-platform-windows`、D3D11/D2D/DComp 呈现 `app/src/presenter/{gpu,d2d}.rs`、消息循环与窗口过程 `app/src/{main,wndproc,render_loop}.rs`、`settings-ui/src/{main,ipc}.rs`、`bootstrapper/src/{downloader,ui}.rs`、`installer/src/{main,native,engine/mod,engine/shortcuts,engine/validation}.rs` 以及 `app/` 中少量窄作用域 Win32 定时器/`PostMessageW`/剪贴板/进程查询调用）。
- **新增原则**：凡可沉淀到 `dock-platform-windows` 形成安全 RAII API 的 Win32/COM 调用，禁止在 `app/`、`settings-ui/` 或 `installer/` 中重复编写裸句柄操作。

### 3.2 `unsafe` 编写细则

1. **`Send` / `Sync` 与 `pub unsafe fn` 必须写 `// SAFETY:` / `# Safety`**：
   - 任何 `unsafe impl Send` / `unsafe impl Sync`（如 `dock-platform-windows/src/text.rs` 的 `SharedFactory`、`CustomFont`、`CachedTextFormat`）必须紧邻 `// SAFETY:` 注释说明线程安全不变量。
   - 暴露的 `pub unsafe fn`（如 `dock-platform-windows::window::copydata_payload`）必须在 rustdoc 中明确 `# Safety` 调用前提。
2. **句柄一律 RAII 托管（实现 `Drop`）**：禁止依靠手工配对调用 `CloseHandle` / `DestroyWindow` / `DeleteObject` / `RegCloseKey` / `CoUninitialize`。当前代表性 RAII 类型清单：
   - `dock-platform-windows`：`ComGuard`、`GlassBackdrop`、`WinHttpHandle`、`OwnedHandle`、`Key`（注册表）、`LayeredSurface`、`SingleInstance`、`WindowTracker`、`TrayIcon`。
   - `app`：`GpuSurface`、`FrameScheduler`、`LauncherService`、`ProcessHandle`、`ClipboardSession`、`ClipboardMemory`、`MenuWindowPool`、`TrayMenuView`。
   - `installer`：`engine::ProcessHandle`、`OperationLock`。
3. **UTF-16 字符串生命周期**：向 Win32 API 传递宽字符串统一使用 `dock_platform_windows::window::wide()` 生成以 `\0` 结尾的 `Vec<u16>`，确保该 `Vec<u16>` 在整个 FFI 调用期间保持存活。
4. **禁止 Panic 跨越 FFI 边界与重入借用冲突**：
   - `extern "system" fn dock_wndproc` 内必须以 `std::panic::catch_unwind(AssertUnwindSafe(...))` 兜底，捕获 panic 后记录日志并转交 `DefWindowProcW`。
   - 通过 `RefCell::try_borrow_mut()` 防范 Win32 同步重入；可能触发嵌套消息的显示变更事件（`WM_DPICHANGED`、`WM_DISPLAYCHANGE`、`WM_SETTINGCHANGE(SPI_SETWORKAREA)`）只置位 `Cell<bool>` 并投递 `WM_NULL`，待借用释放后在主循环统一执行 `apply_display_change()`。

---

## 4. 事件循环、并发、COM 与内存治理

1. **纯事件驱动主线程，禁止重型运行时**：
   - `glide-dock` 主循环采用 `MsgWaitForMultipleObjectsEx` 等待高精度可等待定时器与消息队列，**禁止**引入 `tokio`、`async-std` 等异步运行时。
   - 动效静止时必须停止 `FrameScheduler`，不得挂起常驻轮询定时器。
2. **高精度帧调度与步长保护**：
   - 动效激活期间使用 `FrameScheduler`（`CreateWaitableTimerExW` 优先，失败自动回退 `WM_TIMER`），从空闲唤醒的首帧零延迟启动。
   - 单帧时间步长 `dt` 统一截断至 `<= 0.034 s`（`MAX_FRAME_DT`），弹簧积分采用固定子步 `1 / 240 s`。
3. **两阶段空闲内存回收**：
   - 动效收敛进入静止后依次触发 `TIMER_CACHE_TRIM`（**5 s**，调用 `Renderer::trim_auxiliary_caches()` + `DockPresenter::trim()` 释放辅助缓存、D2D 临时阴影源/上传缓冲及 `IDXGIDevice3::Trim()`）与 `TIMER_IDLE_TRIM`（**15 s**，调用 `Renderer::trim_caches()` 释放主画布 + `DockPresenter::trim()` + `EmptyWorkingSet`）。
   - 后台事件触发的非交互重绘（如 `animate_background()` 更新运行圆点）**不得**取消或重置空闲回收计时器。
   - 守护进程（`guard.rs`）在每轮等待主进程前主动调用 `trim_working_set()`。
4. **命名后台线程与有界队列**：
   - 所有阻塞操作（图标提取、快捷方式解析、商店应用枚举、进程启动、更新与字体下载）必须在命名工作线程（`glide-*`）执行，通过 `mpsc` 队列 + `PostMessageW(WM_APP + N)` 回传 UI 线程。
   - 易受用户连点放大的任务队列必须设置上限（如 `LauncherService`：2 线程 `glide-launch-0/1`，队列上限 `16`）。
   - 异步图标结果必须携带单调递增的 `generation` 代数校验，丢弃配置/DPI 变化前的陈旧结果。
5. **延迟 STA COM 与按需卸载**：
   - 需要 Shell / WIC / 快捷方式的工作线程（`IconService`、`ResolveService`、`StoreAppService`）应按需延迟初始化 `Option<ComGuard>`（`ComGuard::sta()`），避免冷启动在缓存全命中时加载重型 Shell DLL。
   - `IconService` 在 COM 激活后通过 2 秒超时等待触发 `CoFreeUnusedLibrariesEx(0, Some(0))` 及时释放闲置 DLL。
6. **无硬崩溃与可降级**：
   - 共享 `Mutex` 统一通过 `dock_core::LockRecover::lock_recover()` 获取，避免毒化锁导致级联 panic。
   - 运行时代码与外部输入路径禁止 `.unwrap()` / `.expect()`；渲染、字体、毛玻璃、网络异常须记录 `tracing` 日志并走明确退化路径。
   - 所有热路径缓存必须有固定容量上限（参见 [系统架构总览 §5](ARCHITECTURE.md#核心有界缓存清单)）。

---

## 5. 领域模型归一化与持久化规范

1. **入口即归一化**：所有反序列化或通过 IPC 抵达的配置必须经过 `DockConfig::normalize()`：
   - 所有 `f32` 字段先检查 `is_finite()` 再 `clamp` 到合法区间（非有限值回退默认值）。
   - 未知枚举预设字符串（`HoverPreset`、`LaunchPreset`）自动回退默认值，不得判定整份配置损坏。
   - `LaunchType::Auto` 仅用于反序列化缺省值，归一化时必须解析为具体类型；路径去重（大小写不敏感，分隔线豁免）并修复唯一非零 `id` 与 `next_item_id`。
2. **向后/向前兼容的 Schema 演化（`dock-storage`）**：
   - 持久化字段使用 `#[serde(default)]`，可选字段使用 `#[serde(skip_serializing_if = "Option::is_none")]`。
   - 升级 Schema 时在 `migrate_value` 中按步递增（当前 `v0 → v1 → v2 → v3 → v4 → v5`）并保留未知 JSON 字段。
   - 遇到 `version > CONFIG_VERSION` 或非整数 `version` 时，自动切入 `read_only = true` 模式，**严禁**静默覆盖用户的新版配置。
3. **原子落盘与损坏保全**：
   - 写入必须遵循“同目录 `config.json.tmp` → `write_all` → `sync_all()` → `fs::rename()`”原子替换，且在主进程做 300 ms 防抖。
   - 无法解析或结构损坏的文件先复制备份为 `config.json.corrupt-<unix_ms>.json`，再重建默认配置继续启动。
   - 磁盘图标缓存（`.gdi`）写入同样采用 `<stem>.<pid>-<seq>.tmp` → `flush()` → `rename()`，校验 48 字节头部、精确文件长度、路径时间戳与 FNV-1a 校验和。

---

## 6. 安全边界规范（IPC / 网络 / 路径 / 提权）

1. **跨进程通信（`WM_COPYDATA`）**：
   - 发送与接收双向必须同时核验：`dwData == COPYDATA_UI_MAGIC`（`0x4744_5549`）、载荷长度 `<= MAX_COPYDATA_BYTES`（`1 MiB`）、以及 `window_process_id(sender_hwnd)` 严格等于期望对端 PID。
   - 不满足任一条件立即丢弃并返回，不得反序列化不可信字节。
2. **受限 WinHTTP 下载客户端（`dock-platform-windows/src/http.rs`）**：
   - 仅允许 `https://` 协议；主机名经 `is_valid_dns_host`（拒绝 `@`、`:port`、控制字符、`..`）及 `is_allowed_host` 白名单（GitHub / CNB 及其官方内容分发后缀）双重校验。
   - 强制开启 `WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP`，并在 `WinHttpReceiveResponse` 后通过 `validate_final_url` 复核最终重定向 URL。
   - 严格作用域的只读 CNB OpenAPI 令牌仅允许发送至 `api.cnb.cool` 并禁用重定向（`WINHTTP_OPTION_REDIRECT_POLICY_NEVER`）。
   - 所有下载支持 HTTP `Range` 断点续传与 `<dest>.meta.json` 状态校验（差异化超时：`METADATA_TIMEOUTS_MS` 10s/10s/15s/20s，`DOWNLOAD_TIMEOUTS_MS` 15s/15s/30s/45s，字节上限 128 MiB 安装包 / 160 MiB 字体包 / 80 MiB 单字体解压），完成时必做全量 SHA-256 校验，失败立即清理损坏文件。
   - CI/本地发布脚本严禁将 `CNB_TOKEN` 或 `GITHUB_TOKEN` 透传到预签名对象存储或公开下载 URL。
3. **安装路径、压缩包与 UAC 提权工作进程**：
   - 路径校验（`installer/src/engine/validation.rs`）必须拒绝相对路径、盘符根目录、系统保留设备名、尾部点/空格、`Windows` 与 `AppData\Glide-Dock` 目录、任意祖先路径的重解析点（symlink/junction），以及全新安装时的非空目录。
   - ZIP 解压必须校验 `enclosed_name()` 防止目录穿越，拒绝符号链接并验证声明字节数与条目上限。
   - 提权工作进程（`--glide-startup-worker`、`--glide-font-worker`、`--glide-worker`）仅接受十六进制编码 JSON 载荷（或通过 `@<temp_file>` 传递批量字体操作清单，带上限限制），进入后必须二次验证 `is_elevated()`、目标路径归属（如字体目标必须等于 `<exe_dir>\assets\fonts` 且通过安全的相对目录名、扩展名与字体文件存在性校验）及版本号升级合法性；失败时基于目录与注册表快照自动回滚。

---

## 7. 前端与 UI 规范（Slint & Win32/Direct2D）

### 7.1 `settings-ui/`（Rust + Slint 1.19）

- 颜色、圆角、字号与动画时长令牌统一收口于 `ui/styles.slint`（`global SettingsStyle`）；复用控件统一放于 `ui/components.slint` 与 `ui/window-controls.slint`；各设置分区独立拆分在 `ui/pages/{general,appearance,behavior,motion,diagnostics,about,open-source,support}.slint`。
- 新增或修改 `.slint` 文件时，同步更新 `settings-ui/build.rs` 中的 `cargo:rerun-if-changed` 清单。
- **按需轮询**：禁止常驻全局定时器。`UiAppState::sync_live_timer` 仅在设置窗口打开且位于第 4 页（诊断与维护）时启用 2 秒定时刷新，切页或关窗即停；切换至第 5 页（关于）时仅触发一次静默检查。
- 窗口关闭检查设置页、字体管理窗、更新窗与通知窗四态，全部关闭或 500 ms 宿主看门狗检测到 Dock 退出后立即结束进程。

### 7.2 原生安装器（Slint）与在线引导器（Win32 + Direct2D/DirectWrite）

- **原生安装器（`installer/*.slint`）**：向导与卸载界面共享 `wizard.slint`，动效原语收口于 `interactions.slint`，紧凑进度/结果舞台收口于 `operation-stage.slint`；窗口 DWM 圆角与宿主桥接集中在 `installer/src/native.rs`，文件选择封装在 `native/picker.rs`。界面仅内嵌 SIL OFL 1.1 轻量字体子集 `Glide Setup Sans`（`400`/`500`），严禁将可选云端字体包打入安装包载荷。
- **内嵌载荷与瘦身规范**：`installer/build.rs` 必须以 `pub static`（禁止 `pub const`）导出内嵌载荷与卸载器，避免重复复制进 `.rdata`；原生构建统一使用 `[profile.installer]`（`opt-level = "z"`、`lto = "thin"`、`codegen-units = 4`、`panic = "abort"`），主程序 `glide-dock` 保持 `[profile.release]`。
- **在线引导器（`bootstrapper/`）**：视觉布局与 `operation-stage.slint` 对齐（`640×480` 逻辑像素），复用 `dock-platform-windows` 完成双源元信息探测、断点续传与 SHA-256 校验；Direct2D/DirectWrite 画刷需缓存复用，COM 资源限定于 UI 线程（`thread_local!`），异步工作回调必须经由 `worker_gen` 代数守卫防串扰；交互按钮与链接统一使用 `IDC_HAND` 光标并保持流畅弹簧/三次缓动过渡。
- **分发完整性**：`build-installer.ps1` 与 `build-bootstrap.ps1` 产出可执行文件后均必须设置并校验 Medium 完整性标签（`S-1-16-8192`），失败不得写出 `.sha256`。

---

## 8. 测试与提测门槛

### 8.1 测试编写约定

- **沙箱隔离**：需要写文件的单元测试统一写入工作区内 `target/test-data`（参考 `dock_platform_windows::test_data_dir()`），测试结束清理临时目录，不假设宿主 `%TEMP%` 或全局环境可写。
- **系统状态虚拟化**：安装/升级/回滚/卸载流程集成测试（`installer/src/flow_tests.rs`）必须通过虚拟注册表（`RegRoot` / `RegKey` / `RegValue`）与重定向 Known Folder 沙箱运行，禁止污染宿主真实注册表或开始菜单。

### 8.2 提交与合并前必过清单

```powershell
# 1. Rust 代码格式与零警告 Clippy（与 CI rust-checks 参数对齐，覆盖原生安装/卸载器与引导器）
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets --profile ci -- -D warnings
cargo clippy --locked -p glide-dock -p glide-settings -p dock-platform-windows --features glide-dock/store --all-targets --profile ci -- -D warnings

# 2. 全工作区单元测试（CI 使用单线程确保涉及全局/进程环境的测试确定性）
$env:RUST_TEST_THREADS = '1'
cargo test --locked --workspace --profile ci
Remove-Item Env:RUST_TEST_THREADS

# 3. 主程序与设置进程自检（验证默认与强制 CPU 两条渲染路径）
cargo run --locked -p glide-dock -- --selftest
$env:GLIDE_DOCK_RENDERER = 'cpu'
cargo run --locked -p glide-dock -- --selftest
Remove-Item Env:GLIDE_DOCK_RENDERER
cargo run --locked -p glide-settings -- --selftest

# 4. 改动 scripts/ 或发版逻辑时：Node 内置测试套件（26 项）
node --test scripts/tests/publish-cnb.test.mjs scripts/tests/mirror-github-release.test.mjs

# 5. 改动打包或引导器时：构建原生离线包（CI 发布），按需单独构建官网用在线引导包
.\scripts\build-installer.ps1 -OutputDirectory dist\installer
.\scripts\build-bootstrap.ps1 -OutputDirectory dist\bootstrap
```

- 涉及动效、渲染或外观改动时，还应执行 `cargo run --locked -p glide-dock -- --render-preview preview` 复核视觉输出，并使用 `GLIDE_DOCK_GPU_TEST_FAULT`（`init` / `present` / `busy`）及 `GLIDE_DOCK_FRAME_STATS=1` 验证 GPU 回退与帧率功耗指标。
