# Glide-Dock 文档中心

本目录维护 Glide-Dock（当前工作区版本 `v0.6.9`，Rust Edition `2024` / `rust-version = "1.95"`）的架构设计、代码开发规范、核心子系统说明、发版流程及历史发布说明。所有技术细节与常量均直接对照仓库源码核实。

## 文档导航

| 文档 | 适用读者 | 核心内容 |
| --- | --- | --- |
| [系统架构总览](ARCHITECTURE.md) | 架构评审、新贡献者、重构维护者 | 工作区分层依赖图、多进程与 IPC 拓扑、主消息循环与后台线程、CPU/GPU 混合渲染与两阶段空闲回收、`.gdi` 图标磁盘缓存、配置 Schema 迁移、双源更新/字体交付与事务化安装引擎 |
| [代码开发规范](CODING_STANDARDS.md) | 所有贡献者 | 工作区依赖隔离、模块拆分与 rustdoc 要求、`unsafe` 边界与 RAII 生命周期、事件循环与内存治理、状态规范化与持久化、IPC/WinHTTP/路径/提权安全红线、Slint 原生设置/安装器与 Win32/Direct2D 引导器规范、提测检查清单 |
| [动效、帧调度与渲染管线](ANIMATION.md) | 动效与图形渲染开发者 | `MotionEngine` 五层架构、`Glide Zoom` 连续放大场、6 套悬停与 4 套启动预设、高精度帧调度、`DockFrame` / `DrawCommand` 双后端呈现、GPU 单向回退与性能验收基准 |
| [应用启动、图标缓存与商店应用](LAUNCHER.md) | Shell/启动器与性能开发者 | `LaunchType` 分派矩阵、`LauncherService` 异步启动队列、`ResolveService` 快捷方式解析、`StoreAppService` `AppsFolder` 扫描、`.gdi` 图标磁盘缓存与延迟 COM 卸载、`WindowTracker` 运行态追踪 |
| [图标包制作规范](ICON_PACKS.md) | 图标包作者、设计师、贡献者 | 目录结构、`pack.json` 清单与预留云端 Schema、三级匹配优先级、系统键与内置应用别名表、WIC 格式与 ZIP 安全限制及视觉一致性设计建议 |
| [GitHub 与 CNB 双平台发布](RELEASING.md) | 维护者与发版负责人 | CI/CD 7 任务流水线、离线包完整性与体积门禁、官网直链 `Glide-Dock-WebSetup.exe` 分发、GitHub Release 与 CNB Release 双源发布及故障恢复 |
| [版本发布说明](releases/) | 用户与维护者 | `v0.4.2` 至 `v0.6.9` 各版本变更记录（供 GitHub / CNB Release 自动引用） |
| [隐私政策](PRIVACY_POLICY.md) | 所有用户与合规审查者 | 零后台遥测承诺、桌面端按需授权与反馈数据范围、磁盘与注册表存储路径、HTTPS 白名单请求与清理机制 |
| [用户协议](USER_AGREEMENT.md) | 所有用户与分发者 | 最终用户许可、MIT OR Apache-2.0 与 SIL OFL 1.1 许可边界、系统操作授权、用户义务及免责与责任限制条款 |

仓库内其他专题说明：

- [项目总览（README）](../README.md) — 产品定位、功能范围、快速构建与命令行参数
- [安装器开发说明](../installer/README.md) — 原生 Slint 安装向导与在线引导安装器（`Glide-Dock-WebSetup.exe`）构建说明
- [预览图生成与视觉验收](../preview/README.md) — 离线与实机预览图清单及生成方式

## 系统鸟瞰

```mermaid
flowchart LR
    subgraph User["用户交互层"]
        DockWin["glide-dock.exe\n(主消息循环 + 分层窗口/托盘)"]
        SettingsWin["glide-settings.exe\n(按需启动 Slint 设置/通知窗)"]
        GuardProc["glide-dock.exe --guard\n(隐藏崩溃守护进程)"]
        WebSetup["Glide-Dock-WebSetup.exe\n(Win32 + Direct2D/DirectWrite)"]
        SetupExe["Setup.exe / Glide-Dock 卸载程序.exe\n(原生 Slint 1.19)"]
    end

    subgraph Libs["工作区核心库"]
        Core["dock-core\n模型 / 布局 / 动效 / IPC\n(forbid unsafe)"]
        Storage["dock-storage\n原子落盘 / Schema v0→v5"]
        Render["dock-render\nDockFrame / tiny-skia / 有界缓存"]
        Win["dock-platform-windows\nWin32 / COM / DWrite / WUC / WinHTTP"]
    end

    DockWin --> Core
    DockWin --> Storage
    DockWin --> Render
    DockWin --> Win
    SettingsWin --> Core
    SettingsWin --> Win
    WebSetup --> Core
    WebSetup --> Win
    SetupExe --> Core
    SetupExe --> Storage
    SetupExe --> Win

    WebSetup -.->|"确认下载 + SHA-256 校验\n自动拉起 Setup.exe"| SetupExe
    DockWin <-->|"stdin 启动 + WM_COPYDATA\n(GDUI / 1 MiB / PID 校验)"| SettingsWin
    GuardProc -.->|"监控退出 + 指数退避重启"| DockWin
```

## 快速阅读建议

1. **首次参与开发**：先读 [系统架构总览](ARCHITECTURE.md) 了解 crate 边界与运行时线程/进程模型，再阅读 [代码开发规范](CODING_STANDARDS.md) 确认 `unsafe`、RAII、缓存与提测门槛。
2. **修改动效、布局或 GPU/CPU 渲染**：重点阅读 [动效、帧调度与渲染管线](ANIMATION.md) 及架构文档中的渲染与空闲回收章节。
3. **修改拖放、图标、快捷方式或 UWP 启动**：重点阅读 [应用启动、图标缓存与商店应用](LAUNCHER.md)。
4. **准备发版或排查 CI / CNB 镜像**：阅读 [GitHub 与 CNB 双平台发布](RELEASING.md)。
