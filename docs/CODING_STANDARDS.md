# Glide-Dock 代码规范

本规范基于当前 `v0.4.8` 工作区结构与现有实现整理，用于约束新增代码、重构拆分与提测前检查，确保性能、内存占用、Win32 资源生命周期与安装更新安全性保持一致。

## 1. 工作区分层与依赖边界

整个项目采用 Rust Workspace（`edition = "2024"`，`rust-version = "1.95"`），各 crate 职责与依赖隔离规则如下：

| Crate / 目录 | 定位 | 强制边界 |
| --- | --- | --- |
| `crates/dock-core` | 数据模型、几何与布局、动画求解、IPC 协议、`LockRecover` | 启用 `#![forbid(unsafe_code)]` 与 `#![warn(missing_docs)]`；禁止引入 `windows` crate 或 UI 依赖 |
| `crates/dock-storage` | `config.json` 加载、损坏备份、Schema 迁移、原子写入 | 启用 `#![warn(missing_docs)]`；禁止引入 `windows` crate；迁移必须基于 `serde_json::Value` |
| `crates/dock-render` | 与平台无关的场景/菜单/阴影命令构建与 `tiny-skia` 软件渲染 | 启用 `#![warn(missing_docs)]`；禁止引入 `windows` crate；缓存必须有固定容量上限 |
| `crates/dock-platform-windows` | Win32 / COM / DirectWrite / WUC / WinHTTP FFI 唯一系统边界 | 启用 `#![warn(missing_docs)]`；上层不直接散落调用裸 Win32 句柄管理，优先在此封装 RAII 类型 |
| `app` (`glide-dock`) | 组合根：主消息循环、输入处理、可选 D3D11/D2D/DComp 呈现、系统托盘、设置宿主、更新与守护 | 唯一有权持久化 `config.json` 的进程；图形后端出错必须可回退到 `tiny-skia` CPU 渲染 |
| `settings-ui` (`glide-settings`) | 按需启动的独立 Slint 设置与通知弹窗子进程 | 禁止直接写 `config.json`；所有配置更改通过 `WM_COPYDATA` 发回主进程 |
| `installer` (`glide-setup`) | Tauri 2 + React 19 + Fluent UI v9 安装、更新与管理向导 | 工作流与系统变更收口在 `installer/src/engine/`，并保持对虚拟沙箱测试的兼容 |
| `uninstaller` (`glide-uninstall`) | 独立卸载可执行文件 | 通过 `#[cfg(glide_uninstaller)]` 复用 `installer/src/engine/`，安装/升级路径必须在编译期裁剪掉 |

## 2. 模块组织与文档注释

- **按职责拆分单文件**：避免将输入、菜单、渲染、设置 IPC、安装步骤堆入单一巨型文件；遵循当前拆分结构（如 `app/src/app/{mod,input,items,menu,tray_menu,render,diagnostics,settings,frame_stats}.rs`、`app/src/update/{mod,provider,storage}.rs`、`installer/src/engine/{mod,apps,install,registry,shortcuts,uninstall,validation}.rs`）。
- **公共文档完整**：`crates/*` 均启用 `#![warn(missing_docs)]`，所有 `pub` 模块、结构体、枚举、变体与方法必须配有简洁清晰的 rustdoc 注释（说明职责与约束，不复述字段字面名）。
- **注释解释“为什么”**：关键常量、防重入顺序、降级路径、Win32 兼容 quirk 必须写明原因（例如为什么延后刷新显示器、为什么回退 CPU）。

## 3. `unsafe`、Win32 资源与异常安全

- **`unsafe` 最小化**：
  - `dock-core` 禁止任何 `unsafe`。
  - `dock-render`、`dock-storage`、`app/src/app/{mod,input,items,menu,tray_menu,render,diagnostics,settings}.rs`、`app/src/update/*.rs`、`installer/src/engine/*.rs`、`installer/src/elevation.rs` 保持零 `unsafe` 业务实现；Win32/D2D/IPC 交互统一收口在 `dock-platform-windows` 及对应系统边界模块（`app/src/presenter/`、`app/src/render_loop.rs`、`app/src/wndproc.rs`、`installer/src/main.rs`、`settings-ui/src/main.rs`）。
- **RAII 管理句柄**：所有 Win32/COM/WinHTTP/剪贴板/进程/窗口句柄必须实现 `Drop`（参考 `GlassBackdrop`、`LayeredSurface`、`TrayIcon`、`WinHttpHandle`、`ProcessHandle`、`ClipboardSession`、`ClipboardMemory`、`ComGuard`、`MenuWindowPool`），禁止依赖手工配对释放。
- **跨边界与 `Send` / `Sync`**：自定义 `unsafe impl Send` / `unsafe impl Sync` 必须紧邻 `// SAFETY:` 注释，明确所有权转移或单线程所有约束。
- **UTF-16 转换**：向 Win32 API 传递宽字符串统一复用 `wide()` 生成以 `\0` 结尾的 `Vec<u16>`，确保缓冲区生命周期覆盖整个 FFI 调用。
- **窗口过程异常防线**：Win32 回调（如 `dock_wndproc`）外层使用 `std::panic::catch_unwind(AssertUnwindSafe(...))` 拦截 panic，禁止 panic 跨越 FFI 边界。涉及回调重入的事件（如显示配置变化）应先结束 `RefCell` 借用后再派发处理。

## 4. 消息循环、并发与内存控制

- **主线程纯事件驱动**：主消息循环基于 Win32 消息等待与分发，禁止引入 `tokio` 等重型异步运行时，空闲时不得挂起常驻动画定时器或轮询时钟。
- **高精度帧调度**：仅在悬停/启动/拖拽动效激活期间运行 `FrameScheduler`（优先使用 `CreateWaitableTimerExW` 与 `WM_TIMER` 回退），动画收敛后立即停止并重置空闲裁剪计时器（`TIMER_IDLE_TRIM`，30 秒后释放临时表面/缓存并整理工作集）。
- **命名后台线程 + 有界队列**：耗时操作（图标提取、快捷方式解析、商店应用枚举、进程启动、版本/字体下载）必须在 `std::thread::Builder` 创建的命名线程（`glide-*`）执行，通过 `mpsc` + `PostMessageW` 回传 UI 线程；高扇出队列（如 `LauncherService`：2 线程、队列上限 16）必须设明确上限。
- **COM 套间模型**：需要 Shell / KnownFolder / 快捷方式 / WIC 的工作线程统一在入口建立 `ComGuard::sta()`，正确处理同一线程已有套间模式的情况。
- **锁恢复而非硬崩溃**：共享 `Mutex` 统一通过 `LockRecover::lock_recover()` 获取；正常运行时路径与外部输入路径禁止使用 `.unwrap()`，渲染异常时记录日志并退化（例如 GPU → CPU、DirectWrite/系统字体兜底、毛玻璃 → 主题半透明渐变）。

## 5. 状态规范化、持久化与兼容性

- **域模型归一化**：所有来自配置或 IPC 的结构必须经由归一化方法（如 `DockConfig::normalize()`）校验：`f32` 字段先校验 `is_finite()` 再 `clamp` 到有效区间，`Option` 与字符串字段去空白并回退默认值。
- **渐进式 Schema 迁移**：`dock-storage` 读写 `config.json` 时：
  - 字段统一使用 `#[serde(default)]` 与可选字段 `#[serde(skip_serializing_if = "Option::is_none")]`。
  - 旧版本（`v0` -> `v1` -> `v2` -> `v3`）在 `serde_json::Value` 层就地迁移，保留未知字段以便将来扩展。
  - 若文件 `version` 高于当前支持版本或为非整数格式，自动切入只读模式，不得静默覆盖用户新版配置。
  - 写配置统一走“临时文件 `config.json.tmp` → `sync_all` → 替换原文件”；损坏文件先备份为 `.corrupt-<ms>.json` 再重建默认配置。
- **有界缓存**：文本排版、图像光栅化与菜单背景等热路径缓存必须有固定容量上限（例如 `TextLayoutCache` 64、`RasterCache` 32、`MenuBackdropCache` 2），防止长时间运行内存膨胀。

## 6. 安全校验：IPC、网络与安装路径

- **跨进程通信校验**：`WM_COPYDATA` 消息必须同时核对魔法标记（`COPYDATA_UI_MAGIC`）、载荷上限（1 MiB）以及 `window_process_id` 匹配的期望对端 PID，拒绝来源不明或超限数据包。
- **受限 HTTP 客户端**：下载更新与字体包的客户端（`dock-platform-windows/src/http.rs`）强制仅允许 HTTPS 与 `is_allowed_host` 白名单域名，开启 `WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP` 禁止协议降级，并在请求结束后再次调用 `validate_final_url` 复核最终重定向主机；安装包、压缩包与字体包使用前必须通过流式 SHA-256 校验（`release.rs`、`font_release.rs`、`update/mod.rs`）。
- **安装路径与提权边界**：
  - 安装/卸载与配置目录校验（`installer/src/engine/validation.rs`、`elevation.rs`）必须拒绝相对路径、盘符根目录、系统受保护目录、路径逃逸及重解析点。
  - 按需提权工作进程只接受受控参数令牌，并二次校验来源目录与可执行文件版本策略；受影响操作失败时基于注册表/文件快照自动回滚。

## 7. 前端与 UI 规范（Slint & Tauri）

- **Slint (`settings-ui/`)**：
  - 样式常量与配色令牌统一置于 `ui/styles.slint`，复用控件置于 `ui/components.slint` 与 `ui/window-controls.slint`，各设置分区按页面拆分在 `ui/pages/*.slint`。
  - 页面内不保留冗余轮询定时器：当前仅“诊断与维护”与“关于”页在展示时启用 2 秒刷新，切换离开或窗口关闭立即停止。
- **Tauri + React + Fluent UI v9 (`installer/ui/`)**：
  - 界面交互严格基于 `@fluentui/react-components` 与 `@fluentui/react-icons`，与 Fluent 深浅主题令牌保持一致。
  - 新增或调整 `#[tauri::command]` 时，同步更新 `installer/capabilities/setup.json` 能力白名单，并保持 `installer/permissions/autogenerated/*.toml` 同步；前端构建产物输出至 `target/installer-ui`。
  - 后端调用抽象集中在 `src/backend.ts` 与 `src/useInstaller.ts`，确保可通过 `tests/mock.ts` 独立执行 TypeScript 类型检查与 Playwright UI 测试。

## 8. 测试与提测门槛

- **测试沙箱隔离**：需要落盘的单元测试优先写入工作区内 `target/test-data`（参考 `test_data_dir()`），并在测试结束时清理，禁止假设宿主 `%TEMP%` 必定可写。
- **系统状态虚拟化**：涉及注册表、`Program Files` 或开始菜单快捷方式的安装/升级/回滚/卸载流程测试（`installer/src/flow_tests.rs`），使用 `RegRoot` / `RegKey` / `RegValue` 与目录沙箱替代修改宿主真实系统状态。
- **每次改动提交前须确认**：
  1. `cargo fmt --all -- --check`
  2. `cargo clippy --locked --workspace --all-targets -- -D warnings`
  3. `cargo test --locked --workspace`
  4. `cargo run --locked -p glide-dock -- --selftest`（及 `GLIDE_DOCK_RENDERER=cpu`）与 `cargo run --locked -p glide-settings -- --selftest`
  5. 若改动 `installer/ui` 或 `scripts/`：`npm run build`、`npm test` 与 `node --test scripts/tests/publish-cnb.test.mjs scripts/tests/mirror-github-release.test.mjs`
