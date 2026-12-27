# Glide-Dock 系统架构总览

本文档基于当前工作区源码梳理 Glide-Dock 的模块分层、进程拓扑、事件驱动主循环、CPU/GPU 混合渲染管线、图标磁盘缓存、持久化迁移、双源更新/字体交付及事务化安装/卸载引擎。

---

## 1. 设计原则

Glide-Dock 面向 Windows 10 1809+ / Windows 11 x64，围绕五项核心工程约束演进：

1. **按需启用、低常驻内存**。主程序按需启动设置中心，动效收敛后停止帧调度。空闲 5 秒、15 秒和持续隐藏 60 秒分别触发不同级别的回收。后台线程按需初始化 STA COM 并在闲置后卸载未用库。
2. **纯算法与系统边界分层**：`dock-core`、`dock-storage`、`dock-render` 保持零 `unsafe` 且无 Windows API 依赖，可在任意单元测试与离屏渲染环境独立验证。
3. **单一配置写者**：只有主进程 `glide-dock.exe` 有权写入 `config.json`（300 ms 防抖后交由惰性单写者线程 `ConfigWriter` 原子替换，内容未变直接跳过落盘与 `.bak` 覆盖）；设置进程仅通过带 PID 与会话令牌校验的 `WM_COPYDATA` 上报变更，消除多进程写竞争。
4. **可降级、不断流**：GPU 加速（D3D11 + Direct2D + DirectComposition）默认为可选开关（`appearance.gpu_acceleration = false`），开启后任一阶段异常均可单向无感回退至 `tiny-skia` CPU 渲染；毛玻璃不可用时回退主题渐变；Low Integrity 下 UWP 激活失败时回退 `shell:AppsFolder\`。
5. **最小权限与可验证安全边界**：所有外部下载经由白名单 HTTPS WinHTTP 客户端与流式 SHA-256 校验；安装器/卸载器在普通权限启动，仅目标目录或计划任务需要系统权限时按需提权，并在失败时基于文件与注册表快照回滚。

---

## 2. 工作区 Crate 依赖架构

工作区由 4 个库 crate 与 5 个可执行程序组成（`Cargo.toml`，Rust Edition `2024`，`rust-version = "1.95"`）。

```mermaid
flowchart TD
    subgraph Executables["可执行目标 (Binaries)"]
        App["app (glide-dock.exe)\n组合根 / 主消息循环 / GPU-CPU 呈现 / 托盘 / 更新 / 守护"]
        Settings["settings-ui (glide-settings.exe)\nSlint 1.19 独立设置与通知弹窗进程"]
        Bootstrap["bootstrapper (glide-bootstrap / Glide-Dock-WebSetup.exe)\n纯 Win32 + Direct2D/DirectWrite 在线引导安装器"]
        Installer["installer (glide-setup / Setup.exe)\n原生 Slint 1.19 安装与维护向导"]
        Uninstaller["uninstaller (glide-uninstall)\n条件编译 #[cfg(glide_uninstaller)] 复用 installer/src/engine"]
    end

    subgraph Platform["平台与基础设施层"]
        Win["crates/dock-platform-windows\nWin32 / COM / DirectWrite / WUC / WinHTTP / IconCache"]
        Render["crates/dock-render\nDockFrame / DrawCommand / tiny-skia / 有界缓存 (0 unsafe)"]
        Storage["crates/dock-storage\nconfig.json 原子落盘 / Schema v0→v5 / 损坏备份 / 导出导入 (0 unsafe)"]
    end

    subgraph Domain["纯领域内核"]
        Core["crates/dock-core\n模型 / 布局 / MotionEngine / Magnification / IPC\n#![forbid(unsafe_code)]"]
    end

    App --> Core
    App --> Storage
    App --> Render
    App --> Win

    Settings --> Core
    Settings --> Win

    Bootstrap --> Core
    Bootstrap --> Win

    Installer --> Core
    Installer --> Storage
    Installer --> Win

    Uninstaller -.->|"编译期复用源码\n裁剪安装/升级命令"| Installer
    Uninstaller --> Core
    Uninstaller --> Storage
    Uninstaller --> Win

    Win --> Core
    Render --> Core
    Storage --> Core
```

### 各成员核心职责对照

| 成员 | 产物名 | `unsafe` 策略 | 关键职责与子模块 |
| --- | --- | --- | --- |
| `crates/dock-core` | library | `#![forbid(unsafe_code)]` | `models`、`state`、`layout`、`geometry`、`animation`、`events`、`fonts`、`settings_ipc`、`sync`、`theme`、`motion/*`、`magnification/*` |
| `crates/dock-storage` | library | 0 `unsafe` | `ConfigStore` 原子写入、Schema `v0→v1→v2→v3→v4→v5→v6` 迁移、只读高版本保护、损坏备份、配置导出/导入校验、`config_dir`/`log_dir`/`icon_cache_dir`/`icons_dir` |
| `crates/dock-render` | library | 0 `unsafe` | `scene`、`frame`（`DockFrame`/`DrawCommand`/`HitShape`）、`painter`、`cache`、`icons`、`menu`、`shadow`、`text`、`text_backend`、`glyphs`、`preview` |
| `crates/dock-platform-windows` | library | Win32/COM/WUC/WinHTTP 封装层 | `window`、`surface`、`glass`、`monitor`、`text`、`icons`、`icon_cache`、`resolver`、`shell`、`store`、`tracker`、`tray`、`dragdrop`、`startup`、`http`、`release`、`font_release`、`fonts`、`registry`、`process`、`system`、`com`、`error` |
| `app` | `glide-dock.exe` | 系统胶水 + D3D11/D2D/DComp 边界 | `main`、`wndproc`、`render_loop`、`guard`、`launcher`、`font_manager`、`text`、`preview`、`presenter/{mod,gpu,d2d,mask}`、`update/{mod,provider,storage}`、`app/{mod,input,items,menu,tray_menu,render,settings,diagnostics,frame_stats}` |
| `settings-ui` | `glide-settings.exe` | 仅 `main.rs`（DPI）与 `ipc.rs`（Win32 消息窗） | `main`、`ipc`、`settings_window`、`font_manager_window`、`update_window`、`notice`、`fonts`、`preview` 与 `ui/*.slint`（6 页设置 + `FontManagerWindow` + `UpdateWindow` + `NoticeDialog`） |
| `bootstrapper` | `glide-bootstrap` (`Glide-Dock-WebSetup.exe`) | `main.rs` 0 `unsafe`；`downloader.rs`/`ui.rs` Win32/D2D 边界 | `main`、`downloader`、`ui`；纯 Win32 + Direct2D/DirectWrite（无 WebView2/Slint 运行时开销），复用 `dock-platform-windows` 双源探测、断点续传与 SHA-256 校验 |
| `installer` | `glide-setup` (`Setup.exe`) | 仅 `main.rs`、`native.rs`、`engine/{mod,shortcuts,validation}.rs` | `native.rs`、`native/picker.rs`、`wizard.slint`、`interactions.slint`、`operation-stage.slint`、内置 `assets/fonts/GlideSetupSans-*.ttf` 与 `pub static` 载荷 |
| `uninstaller` | `glide-uninstall` | 与 `installer` 共享源码，裁剪安装逻辑 | `uninstaller/Cargo.toml` 指向 `../installer/src/main.rs`，与 `glide-setup` 共用 `wizard.slint` |

---

## 3. 多进程运行时与 IPC 架构

运行时最多涉及 5 类进程，除主进程外均按需创建或在安装维护阶段短期存活。

```mermaid
flowchart LR
    Dock["glide-dock.exe\n(主进程 · 唯一配置写者)\n单实例互斥量 Local\\Glide-Dock.SingleInstance"]
    Guard["glide-dock.exe --guard\n(隐藏守护进程 · CREATE_NO_WINDOW)\n互斥量 Local\\Glide-Dock.Guard"]
    Settings["glide-settings.exe\n(按需拉起 · 关闭即退出)\n独立 Slint 软件渲染窗口"]
    UacWorker["受控提权工作进程\n--glide-startup-worker / --glide-font-worker"]
    WebSetup["Glide-Dock-WebSetup.exe\n(Win32 + Direct2D/DirectWrite)\n约 0.54 MiB 在线引导安装器"]
    Setup["Setup.exe / 卸载程序.exe\n(原生 Slint 1.19)\n互斥量 Local\\Glide-Dock.Setup.Operation"]

    WebSetup -.->|"确认下载 + SHA-256 校验\n自动拉起 Setup.exe"| Setup
    Guard -->|"监控主进程句柄\n非 0 退出按 1/2/4/8/15s 重启\n每轮循环 trim_working_set"| Dock
    Dock -->|"1. stdin 写入 UiBootstrap JSON\n2. WM_COPYDATA (DockToUiEvent)"| Settings
    Settings -->|"WM_COPYDATA (SettingsCommand)\n连续 Apply 自动合并"| Dock
    Dock -.->|"UAC runas (仅需要权限时)"| UacWorker
    Setup -.->|"Local\Glide-Dock.Guard.Stop\n全目录枚举 + WM_CLOSE + 强退兜底\n或 --auto-update 自动关闭收尾"| Dock
```

### 设置中心 IPC 握手与生命周期时序

```mermaid
sequenceDiagram
    participant Dock as glide-dock.exe (UI 线程)
    participant Settings as glide-settings.exe (主线程 + 2 IPC 线程)

    Dock->>Settings: 启动子进程 (--dock-hwnd) 并通过 stdin 写入 UiBootstrap JSON
    Settings->>Settings: 创建隐藏消息窗 Glide-Dock.SettingsIpc + 启动 500ms 宿主存活看门狗
    Settings->>Dock: WM_COPYDATA (COPYDATA_UI_MAGIC=0x47445549): RegisterUiWindow(ipc_hwnd)
    Dock->>Dock: SettingsHost 校验发送方 PID == 子进程 PID 且载荷 <= 1 MiB
    loop 实时双向同步
        Settings->>Settings: 发送线程合并连续 SettingsCommand::Apply（约 16ms 窗口）
        Settings->>Dock: WM_COPYDATA: SettingsCommand (Apply / RefreshDiagnostics / CheckForUpdates / DownloadUpdate / ...)
        Dock->>Dock: DockConfig::normalize() + 精确字段应用 + 300ms 防抖异步落盘
        Dock->>Settings: WM_COPYDATA (异步合并 SettingsEventSender): DockToUiEvent::UpdateSettings / UpdateWindow / UpdateNotice
    end
    Note over Settings: 仅在「诊断与维护」(页 4) 打开时启用 2s 轮询定时器；切换至「关于」(页 5) 触发单次静默检查
    alt 用户关闭所有设置、更新、字体管理与通知窗口，或 Dock 退出被 500ms 看门狗发现
        opt 宿主仍可接收消息
            Settings->>Dock: 发送最后一条合并后的 Apply，随后发送 UiClosed
        end
        Settings->>Settings: 等待发送线程退出，销毁 IPC 窗口并等待监听线程退出
    end
```

---

## 4. 主线程事件循环与后台服务模型

主进程严格遵守**纯消息驱动单线程 UI + 命名后台线程**模式，不引入 `tokio` 等异步运行时。

```mermaid
flowchart TD
    Loop["main.rs::message_loop\nMsgWaitForMultipleObjectsEx(frame_timer, QS_ALLINPUT)"]

    Loop -->|"WaitableTimer 触发\n(或回退 WM_TIMER=1)"| Tick["DockApp::on_frame_tick()\n单调时钟 dt <= 34ms"]
    Loop -->|"Win32 输入/系统消息"| WndProc["wndproc.rs::dock_wndproc\ncatch_unwind + try_borrow_mut"]

    WndProc -->|"WM_DPICHANGED / WM_DISPLAYCHANGE /\nWM_SETTINGCHANGE(SPI_SETWORKAREA)"| Defer["标记 display_changed = true\nPostMessageW(WM_NULL)\n退出 RefCell 借用后执行重排"]
    WndProc -->|"鼠标 / 拖放 / 托盘 / COPYDATA"| Input["app/input.rs & app/menu.rs & app/tray_menu.rs"]
    WndProc -->|"定时器消息"| Timers["TIMER_TOOLTIP(420ms) / TIMER_SAVE(300ms)\nTIMER_ERROR(2600ms) / TIMER_RUNNING(80ms)\nTIMER_CACHE_TRIM(5s) / TIMER_IDLE_TRIM(15s)"]

    subgraph Workers["命名后台工作线程 (std::thread::Builder)"]
        WIcon["glide-dock-icons (1 线程)\nIconService · 延迟 STA COM\n闲置 2s 调 CoFreeUnusedLibrariesEx"]
        WResolve["glide-dock-resolver (1 线程)\nResolveService · 延迟 STA COM"]
        WStore["glide-dock-store-apps (1 线程)\nStoreAppService · 延迟 STA COM"]
        WLaunch["glide-launch-0 / glide-launch-1 (2 线程)\nLauncherService · 有界队列上限 16 · STA COM"]
        WUpdate["glide-update-worker (1 线程 + 2 探测线程)\nUpdateService · CNB/GitHub 竞速 + SHA-256"]
        WFont["glide-font-manager (1 线程 + 2 竞速线程)\nFontManageService · 字体包下载/解压/提权"]
    end

    WIcon -->|"WM_ICON_READY (WM_APP+1)"| WndProc
    WResolve -->|"WM_PATHS_RESOLVED (WM_APP+4)"| WndProc
    WStore -->|"WM_APP_STORE_APPS (WM_APP+5)"| WndProc
    WLaunch -->|"WM_APP_LAUNCH_RESULT (WM_APP+3)"| WndProc
    WUpdate -->|"WM_APP_SETTINGS_COMMAND (WM_APP+7)"| WndProc
    WFont -->|"WM_APP_FONT_MANAGE (WM_APP+10)"| WndProc

    Hook["WindowTracker (UI 线程 SetWinEventHook)\nEVENT_OBJECT_CREATE..HIDE"] -->|"WM_APP_WINDOW_EVENT (WM_APP+2)\nAtomicBool 合并 + 80ms 防抖"| WndProc
```

### 自定义 `WM_APP` 消息与定时器一览

| 类别 | 标识符 | 值 / 周期 | 用途 |
| --- | --- | --- | --- |
| 自定义消息 | `WM_ICON_READY` | `WM_APP + 1` | 图标提取完成通知 |
| 自定义消息 | `WM_APP_WINDOW_EVENT` | `WM_APP + 2` | `WindowTracker` 顶层窗口变化通知 |
| 自定义消息 | `WM_APP_LAUNCH_RESULT` | `WM_APP + 3` | `LauncherService` 启动成功/失败结果 |
| 自定义消息 | `WM_PATHS_RESOLVED` | `WM_APP + 4` | `ResolveService` 拖放路径解析完成 |
| 自定义消息 | `WM_APP_STORE_APPS` | `WM_APP + 5` | `StoreAppService` 商店应用列表就绪 |
| 自定义消息 | `WM_APP_TRAY` | `WM_APP + 6` | 系统托盘图标交互事件 |
| 自定义消息 | `WM_APP_SETTINGS_COMMAND` | `WM_APP + 7` | 后台更新线程唤醒主线程同步设置视图 |
| 自定义消息 | `WM_APP_OPEN_SETTINGS` | `WM_APP + 8` | 二次运行 `--settings` 唤醒已有实例打开设置 |
| 自定义消息 | `WM_APP_ENSURE_TRAY` | `WM_APP + 9` | `--autostart` 唤醒已有实例补建托盘 |
| 自定义消息 | `WM_APP_FONT_MANAGE` | `WM_APP + 10` | `FontManageService` 字体安装/卸载进度回传 |
| 自定义消息 | `WM_APP_ICON_MANAGE` | `WM_APP + 20` | `IconManageService` 图标包导入/删除/扫描及单图校验进度回传 |
| 自定义消息 | `WM_APP_ICON_PICKED` | `WM_APP + 21` | `IconPickerService` 右键非阻塞自定义图标选择结果回传 |
| 定时器 | `TIMER_FRAME` (`1`) | 随显示器刷新率 | `FrameScheduler` 回退帧定时 |
| 定时器 | `TIMER_TOOLTIP` (`2`) | `420 ms` | 悬停提示气泡延迟显示 |
| 定时器 | `TIMER_SAVE` (`3`) | `300 ms` | `config.json` 写盘防抖 |
| 定时器 | `TIMER_ERROR` (`4`) | `2600 ms` | 错误提示气泡自动消失 |
| 定时器 | `TIMER_MENU` (`5`) | `60 ms`（30 s 兜底） | 右键菜单失焦关闭检测 |
| 定时器 | `TIMER_RUNNING` (`6`) | `80 ms` | 合并窗口事件突发后的运行状态刷新 |
| 定时器 | `TIMER_TRAY_MENU` (`7`) | `40 ms` | 托盘自定义弹出菜单外部点击检测 |
| 定时器 | `TIMER_TRAY_RETRY` (`8`) | `1/2/4/8/16/29 s` | 开机壳层未就绪时的托盘注册退避重试 |
| 定时器 | `TIMER_IDLE_TRIM` (`9`) | `15 000 ms` | 释放画布和缓存，检查工作集回收条件 |
| 定时器 | `TIMER_CACHE_TRIM` (`10`) | `5 000 ms` | 轻度空闲回收（辅助缓存 + GPU/D2D 临时资源 + `IDXGIDevice3::Trim`） |
| 定时器 | `TIMER_AUTO_HIDE` (`11`) | `50–5000 ms` | 按用户设置延迟隐藏 |
| 定时器 | `TIMER_EDGE_POLL` (`12`) | `100 ms` | 按需检测屏幕边缘 |
| 定时器 | `TIMER_DISPLAY_SYNC` (`13`) | `180 ms` | 合并显示和 Shell 状态变更 |
| 定时器 | `TIMER_RECYCLE_POLL` (`14`) | `5 s` | 查询已固定的回收站 |
| 定时器 | `TIMER_GLASS_RETRY` (`15`) | `1/2/4/8/15 s` | 分阶段恢复原生玻璃 |
| 定时器 | `TIMER_STARTUP` (`16`) | 按阶段调度 | 智能隐藏采样、窗口重试和启动健康检查 |
| 定时器 | `TIMER_LAUNCH_WAIT` (`17`) | 最近的等待截止时间 | 无持续动画时一次性唤醒 |
| 定时器 | `TIMER_GPU_RETRY` (`18`) | `16/33/66/120 ms` | GPU 持续繁忙时延迟重试 |
| 定时器 | `TIMER_LONG_HIDDEN_TRIM` (`19`) | `60 s` | 持续隐藏且无交互时清理图标与呈现资源 |

登录启动时，`wait_for_desktop_report` 每 100 ms 采样，连续 6 次稳定后继续。5 秒内未稳定时，首次显示使用绘制背景，随后通过 `TIMER_GLASS_RETRY` 尝试恢复原生玻璃。智能隐藏独立采样，连续 5 次判断一致或达到 2 秒后结束。登录与 Shell 变化后的健康检查上限分别为 18 秒和 8 秒，连续健康 4 次和 3 次即可提前结束。

显示前先在隐藏状态下准备首帧与输入区域。批量显示后核对实际可见性、置顶状态和层级。Dock 未显示时隐藏两窗，分别延迟 100、300、1000、3000 ms 重试。玻璃异常时隐藏玻璃，保留 Dock 并重绘半透明背景。

---

## 5. 混合渲染、输入掩码与分阶段空闲回收架构

场景生成与像素呈现在 `DockFrame` 处解耦：无论 CPU 还是 GPU 路径，都消费同一套 `Vec<DrawCommand>` 与 `Vec<HitShape>`，保证视觉与命中几何完全一致。

```mermaid
flowchart LR
    State["DockState + MotionSnapshot\n+ FrameLayout + IconMap"] --> Prepare["dock_render::Renderer::prepare_frame()\n生成 DockFrame"]
    Prepare --> Cmds["DrawCommand 列表 (10 种命令)\nFill / FillVerticalGradient / Stroke / StrokeVerticalGradient\nLine / Circle / Polygon / Glow / Shadow / Bitmap"]
    Prepare --> Hits["HitShape 列表\n(扫描线精确圆角命中几何)"]

    subgraph Presenter["app/src/presenter/DockPresenter"]
        Gate{"gpu_acceleration == true\n且 !gpu_blocked\n且 RENDERER != cpu ?"}
        CPU["CPU 路径 (默认)\ntiny-skia 脏区域擦除复用 Canvas\n→ LayeredSurface::present_dirty()\n(UpdateLayeredWindowIndirect)"]
        GPU["GPU 路径 (可选)\nD3D11 + Direct2D (D2dPainter)\n优先 R8G8B8A8_UNORM 直传\n→ DXGI Flip-Sequential SwapChain\n→ DirectComposition Visual"]
        Mask["InputMask 增量扫描行差分\n→ UpdateLayeredWindowIndirect\n写入 alpha=1 命中区 / alpha=0 穿透区"]
        Glass["GlassBackdrop (底层独立 HWND)\nWUC HostBackdropBrush + D2D1GaussianBlur + Saturation\nfrosted(18·DPI) / crystal(6·DPI)，其余走无边框半透或纯透明热区"]
    end

    Cmds --> Gate
    Gate -->|"否 (默认或已回退)"| CPU
    Gate -->|"是"| GPU
    Hits --> Mask
    GPU --> Mask
    GPU -.->|"初始化 / Present / 附着 / WM_PAINT 设备丢失失败\n置 gpu_blocked = true 并立即 CPU 重绘"| CPU
    Glass -.->|"DeferWindowPos 统一置序于主 Dock 下方\n异常即停用并限时恢复"| GPU
    Glass -.->|"DeferWindowPos 统一置序于主 Dock 下方\n异常即停用并限时恢复"| CPU
```

### GPU/CPU 回退与两阶段空闲回收状态机

```mermaid
stateDiagram-v2
    [*] --> ActiveAnimation: 输入 / 悬停 / 启动 / 拖拽触发 animate()
    ActiveAnimation --> SettledIdle: 动效收敛，提交静止帧并启动 5s 与 15s 空闲定时器

    SettledIdle --> ActiveAnimation: 用户交互 animate() / animate_menu()，取消空闲定时器
    SettledIdle --> SettledIdle: 后台运行点刷新 animate_background()，不重置空闲计时器

    SettledIdle --> Stage1Trimmed: 满 5 秒 (TIMER_CACHE_TRIM)，执行 trim_auxiliary_caches + presenter.trim
    Stage1Trimmed --> ActiveAnimation: 用户交互唤醒（首帧零延迟）
    Stage1Trimmed --> Stage2Trimmed: 满 15 秒 (TIMER_IDLE_TRIM)，释放主画布并按需整理工作集
    Stage2Trimmed --> ActiveAnimation: 用户交互唤醒
    Stage2Trimmed --> HiddenTrimmed: 隐藏满 60 秒且仍空闲，取消图标请求并清空缓存
    HiddenTrimmed --> ActiveAnimation: 显示并重新请求可见范围的图标
```

### 核心有界缓存清单

| 所属模块 | 缓存结构 | 上限 / 策略 | 清理时机 |
| --- | --- | --- | --- |
| `dock-render` | `RenderCaches::menu_backdrops` | `2`（FIFO） | 5 s 阶段清空 |
| `dock-render` | `RenderCaches::raster` | 文本条 + 占位图分开索引，字节与条目双重预算（stamp LRU） | 5 s 阶段 / 字体切换清空 |
| `dock-render` | `RenderCaches::layout` | `64`（`Box<str>` 键，零分配命中，stamp LRU） | 5 s 阶段 / 字体切换清空 |
| `dock-render` | `RenderCaches::shadows` | 位置与透明度无关裁剪遮罩（`ShadowKey`） | 5 s 阶段清空 |
| `dock-render` | `Renderer::canvas` | `1`（主帧像素缓冲，支持局部脏区擦除） | 仅 15 s 深度回收释放 |
| `dock-render` | `IconMap` | 同时限制条目数和像素字节数，按共享位图增量计费 | 空闲 5 秒后保留可见区与两侧各 8 项预取内容，持续隐藏 60 秒后清空 |
| `dock-platform-windows` | `TextRenderer` 文本格式缓存 | `16`（DirectWrite `IDWriteTextFormat`） | 字体变化重建 |
| `dock-platform-windows` | `IconCache`（磁盘 `.gdi`） | `256` 触发裁剪至 `192`（24h 惰性 mtime 刷新） | 每 16 次写入自动巡检 |
| `app` (`d2d.rs`) | `D2dPainter::polygons` | `8`（FIFO） | 随 `GpuSurface` 生命周期 |
| `app` (`d2d.rs`) | `D2dPainter::textures` | 按 `Weak<Pixmap>` 存活自动淘汰 | 每 64 帧巡检 + 5 s/15 s `trim()` |
| `app` (`d2d.rs`) | `D2dPainter::{shadow_source, upload}` | 临时模糊源与 staging 缓冲（`256 KiB` 保留上限） | `trim()` 释放 + `IDXGIDevice3::Trim()` |

---

## 6. 图标提取与 `.gdi` 磁盘缓存架构

为避免主线程被磁盘读写或 Shell / WIC / 缩略图 DLL 阻塞，图标加载全面异步化：UI 线程仅向有界可合并队列派发请求，后台线程优先校验 `.gdi` 磁盘缓存，未命中再延迟初始化 COM 提取，闲置 2 秒卸载未用库。

```mermaid
sequenceDiagram
    participant UI as DockApp (UI 线程)
    participant Worker as IconService (glide-dock-icons 线程)
    participant Disk as IconCache (%LOCALAPPDATA%\Glide-Dock\icon-cache\*.gdi)
    participant Shell as Shell COM (IShellItemImageFactory)

    UI->>Worker: request_viewport_icons() 优先请求可见区缺失的图标，再预取相邻图标
    Note over Worker: 待处理队列上限 256 项，滚动时保留强制刷新请求
    Worker->>Disk: 校验 48B GDIC 头 + 路径时间戳 + FNV-1a 校验（24h 惰性 mtime 刷新）
    alt 磁盘缓存命中 (且非强制刷新)
        Disk-->>Worker: 返回预乘 RGBA IconImage（零 COM 初始化）
    else 未命中或已失效
        Worker->>Worker: 首次 miss 才延迟初始化 ComGuard::sta()
        Worker->>Shell: IShellItemImageFactory::GetImage → GetDIBits → 必要缩放与预乘归一化
        Shell-->>Worker: Premultiplied RGBA
        Worker->>Disk: 原子写 .tmp → rename .gdi（每 16 次写入超 256 项裁剪至 192）
    end
    Worker->>Worker: 丢弃过期或已取消的结果，结果队列满 16 项后暂停提取
    Worker-->>UI: 合并唤醒 PostMessageW(WM_ICON_READY)
    UI->>Worker: drain() 取回结果，唤醒工作线程并补充未入队的请求
    Note over Worker: 队列空闲 2 秒后调用 CoFreeUnusedLibrariesEx(0, 0) 卸载闲置 DLL
```

---

## 7. 配置持久化与 Schema 演进架构

配置文件和备份的读取、保存与导出都受 4 MiB 限制。序列化优先使用缩进格式，接近上限时改用紧凑 JSON。完整备份要求显式提供 `items` 数组，允许空数组。仅导入设置时先将修改合并到当前配置的副本中。

主进程等待正在写盘的任务结束，校验候选配置的序列化大小，再保存当前编辑、创建导入前备份并原子替换文件。写入成功后才更新界面。常规保存由 `ConfigWriter` 合并任务，线程创建失败时改为同步保存。内容未变时跳过写入和 `.bak` 轮换。

```mermaid
flowchart LR
    Read["读取 %APPDATA%\\Glide-Dock\\config.json"]
    Read --> Exists{"文件存在?"}
    Exists -->|"否"| Fresh["返回 DockConfig::default()\n(不主动落盘)"]
    Exists -->|"是"| Parse{"合法 JSON Object\n且版本合法?"}

    Parse -->|"语法损坏 / 非对象 / 结构无法反序列化"| Corrupt["复制备份为\nconfig.json.corrupt-ms.json\n重建默认配置"]
    Parse -->|"version > 5 或非整数版本"| ReadOnly["尽最大努力解析 + normalize()\n标记 read_only = true\n禁止静默覆盖新版配置"]
    Parse -->|"0 <= version <= 5"| Migrate["Value 层顺序迁移\nv0 → v1 → v2 → v3 → v4 → v5\n保留未知字段"]

    Migrate --> Norm["DockConfig::normalize()\n校验 finite/clamp / 推断 launch_type\n去重路径 / 分配唯一 ID"]
    Norm --> Save["主进程防抖 300ms 原子写入\nconfig.json.tmp → sync_all() → rename()"]
```

---

## 8. 双源自动更新与云端字体交付架构

自动更新（`won114514/Glide-Dock`）与独立云端字体仓库（`won114514/fonts`）共用 `dock_core::ReleaseRouteMode`（`Smart` / `Cnb` / `Github`）、`dock_platform_windows::release`（CNB OpenAPI v1 `api.cnb.cool` 与 GitHub Releases API）、`dock_platform_windows::http`（差异化超时 + HTTP Range 断点续传 + `<dest>.meta.json` 跨源校验 + 3 次指数退避重试）和全量 SHA-256 校验基础设施。

```mermaid
sequenceDiagram
    participant Dock as UpdateService / FontManageService
    participant CNB as CNB OpenAPI (api.cnb.cool)
    participant GH as GitHub Release (api.github.com)
    participant Local as 本地磁盘 (%LOCALAPPDATA% / assets/fonts)

    par Smart 路由并发探测
        Dock->>CNB: HTTPS GET (仅对 api.cnb.cool 附带只读 Bearer，禁重定向)
        Dock->>GH: HTTPS GET (allowlist + 重定向终点复核 validate_final_url)
    end
    Note over Dock: 更新检测：CNB 享 350ms 延迟偏好；字体目录：CNB 享 400ms 优先宽限期
    Dock->>Local: HTTP Range 分段断点续传 + 流式哈希（跨源自动切换 + 全量 SHA-256 校验）
    Dock->>Dock: 更新包校验 .sha256；字体压缩包校验云端 catalog.json (v2) sha256 与字节数
    alt 后台自动更新校验就绪 / 关于页手动检查
        Dock->>Local: 后台自动路径静默下载校验后直接弹出独立 UpdateWindow（已就绪态可直接安装）；<br/>关于页手动检查仅拉取元数据并弹出 UpdateWindow，由用户点击后再下载
    else 安装更新 (仅 managed 安装版可用)
        Dock->>Local: 启动 Setup.exe --auto-update → 静默升级并拉起新版后自动关闭向导
    else 字体包批量管理
        Dock->>Local: 2 路并发解压至 %TEMP% 并写出 <Dir>/font.json 独立元数据
        Note over Dock: 若安装目录只读，合并为单次 --glide-font-worker (UAC) 批量安装/卸载
    end
```

---

## 9. 事务化安装器与编译期隔离卸载器架构

`installer`（`glide-setup`）与 `uninstaller`（`glide-uninstall`）共享 `installer/src/engine/`，通过 `installer/build.rs` 根据 `CARGO_PKG_NAME` 注入 `#[cfg(glide_uninstaller)]` 在编译期物理隔离安装与升级路径。两者均基于 **Slint 1.19 原生窗口**构建（零 WebView2 依赖）。

```mermaid
flowchart TD
    NativeUI["原生 Slint 界面\nwizard.slint / interactions.slint / operation-stage.slint\nGlide Setup Sans 400/500 (SIL OFL 1.1) + Win11 DWM 圆角"] --> Host["installer/src/native.rs + native/picker.rs\n[profile.installer] ThinLTO · 零 WebView2 依赖"]

    Host --> Mode{"编译模式\n#[cfg(glide_uninstaller)]?"}
    Mode -->|"否: glide-setup\npub static 嵌入 payload.zip\n+ 单条目 zip 压缩卸载程序"| EngineAll["完整引擎\n安装 / 升级 / 首次配置 / 云端字体 / 卸载\n（常驻 STA IconWorker + 会话应用缓存 + 载荷索引缓存）"]
    Mode -->|"是: glide-uninstall\n空嵌入载荷"| EngineUn["纯卸载引擎\n仅保留卸载状态查询、执行、完成与窗口紧凑切换"]

    subgraph TxInstall["事务化安装 / 升级 (engine/install.rs)"]
        Lock["互斥锁 Local\\Glide-Dock.Setup.Operation\n+ validation.rs 路径/重解析点/容量校验"]
        Stage["解压载荷至同盘 .Glide-Dock-stage-{token}\n+ 四阶段停机（Guard.Stop / WM_CLOSE 6s / 无窗进程优先强退 4s）"]
        Swap["旧目录带重试移至 .Glide-Dock-backup-{token}\n迁移已有字体 + 补写 font.json → 原子切换 stage"]
        Commit["成功: 清理 backup 与旧版 Inno Setup 注册表\nwrite_uninstaller 支持原始 PE 或单条目 zip 解压\n失败: 基于目录与注册表快照自动回滚"]
        Lock --> Stage --> Swap --> Commit
    end

    EngineAll --> TxInstall
    EngineUn --> Un["engine/uninstall.rs\n从 %TEMP% 临时副本运行以解除目录占用\n10×150ms 重试删除 / 默认保留 config.json"]
```

- **单份静态内嵌与体积瘦身**：`installer/build.rs` 将载荷与卸载器导出为 `pub static`（避免 `pub const` 多处引用导致双份内嵌）；`scripts/build-installer.ps1` 使用 `[profile.installer]`（`opt-level = "z"`、`lto = "thin"`、`codegen-units = 4`、`panic = "abort"`），并对内嵌 `glide-uninstall.exe` 执行 zip 压缩，由 `write_uninstaller` 在安装时按格式解包写出（兼容原始 PE 与单条目 zip）。

---

## 10. 在线引导安装器架构（`bootstrapper/`）

`bootstrapper`（`glide-bootstrap` → `Glide-Dock-WebSetup.exe`）是零外部运行时依赖的纯 Win32 + Direct2D/DirectWrite 下载壳（ThinLTO 约 `0.54 MiB`），随官网仓库 `Glide-dock-homepage/public/` 作为静态文件直接分发（不包含在 GitHub/CNB Release 中），与原生安装器的紧凑 `OperationStage`（`640×480` 逻辑像素）视觉风格完全一致：

- **模块划分**：`main.rs`（窗口创建、消息入口与单实例/参数转发）、`downloader.rs`（复用 `dock-platform-windows::{http,release}` 与 SHA-256 校验，读写共享缓存目录 `%LOCALAPPDATA%\Glide-Dock\Updates\`）、`ui.rs`（Win32 + Direct2D/DirectWrite 自绘 UI、Delta-time 弹簧/三次缓动动效引擎、缓存画刷、`IDC_HAND` 光标与源切换滑动指示条）。
- **状态机与缓存复用**：`Checking`（并发探测 CNB / GitHub 最新稳定版元信息与 `.sha256`）→ `Ready`（显示版本/来源切换与大小；命中本地校验通过缓存直接显示「启动安装」，否则显示「确认下载」/「继续下载」）→ `Downloading`（HTTP Range 断点续传与实时进度/速率）→ `Verifying`（全量 SHA-256 校验）→ 自动拉起离线 `Setup.exe` 并退出。
- **并发与生命周期安全**：后台线程通过 `worker_gen` 代数令牌防止过期异步消息覆盖新状态；COM/Direct2D 资源通过 `thread_local!` 限定于 UI 线程，避免跨线程析构。

---

## 11. 双端联动官方公告系统

官方公告采用单一纯静态源 `announcements/announcements.json`（Schema v1，`256 KiB` / `100` 条上限），通过 `scripts/announcements.mjs` 维护创建、校验、过期、紧急撤回与双源发布：

- **纯领域判定（`dock-core::announcements`）**：零外部依赖实现 RFC 3339 时间解析、SemVer 核心区间匹配、白名单 URL 校验（仅放行 `github.com/won114514/...`、`cnb.cool/won114514/...` 与商店 PDP URI；商店版禁用外部安装包链接）、置顶/严重度/时间确定性排序及弹窗去重/延后规则。
- **桌面端拉取与状态（`dock-platform-windows::announcements` + `app/src/announcements/`）**：复用 WinHTTP HTTPS 白名单并发竞速读取 CNB 与 GitHub Raw 文件；状态与缓存原子落盘于 `%LOCALAPPDATA%\Glide-Dock\announcements-state.json`（`read_ids` / `dismissed_ids` 各有界上限 `200`）；`settings-ui` 仅回传公告 ID，所有跳转与内置动作统一由 `glide-dock.exe` 复核执行。
- **桌面端界面与官网同步**：桌面端提供独立弹窗 `AnnouncementWindow` 与设置中心「关于 → 官方公告」子页；官网由 `scripts/sync-content.mjs` 同步生成构建期 `src/content/generated/announcements.json` 与静态 `/announcements.json`，挂载可关闭横幅 `AnnouncementBanner` 与 `/announcements` 归档页。详见 [ANNOUNCEMENTS.md](ANNOUNCEMENTS.md)。
