# Glide-Dock

Windows 11 桌面 Dock 工具，主体由 Rust 编写，设置界面与安装/卸载向导采用独立的 Slint 进程，并提供纯 Win32 + Direct2D/DirectWrite 编写的轻量在线引导安装器（`Glide-Dock-WebSetup.exe`）。

核心设计目标是**按需启用、保持低驻留、不接管用户配置**：Dock 主程序初始为空栏，需要哪些应用或目录由用户自行拖入或通过菜单添加，仅在产生交互动效时推进高帧率重绘。

<p align="center">
  <img src="preview/01-dock-dark.png" alt="Glide-Dock 深色外观预览" width="800" />
</p>

## 目录

- [当前功能与实际行为](#当前功能与实际行为)
- [尚未实现的功能](#尚未实现的功能)
- [渲染、字体与进程模型](#渲染字体与进程模型)
- [仓库结构与相关文档](#仓库结构与相关文档)
- [本地构建、测试与打包](#本地构建测试与打包)
- [常用命令行参数](#常用命令行参数)
- [配置与数据位置](#配置与数据位置)
- [开源许可](#开源许可)

---

## 当前功能与实际行为

### 应用管理与启动

- **空 Dock 起步与按需添加**：`glide-dock.exe` 主程序默认不扫盘也不自动导入桌面快捷方式；支持从资源管理器拖入 `.exe`、`.lnk`、`.url`、文件夹或普通文件，拖拽排序时周边图标通过弹簧物理实时挤位让出空隙（向上拖出触发移除提示角标），也可在设置或右键菜单开启**锁定布局**防止误修改。
- **按需菜单与管理员/新窗口启动**：右键 Dock 空白区可打开 `设置...`、`添加开始菜单`、`添加分隔线`、`添加商店应用...`、`退出 Glide-Dock`；右键应用图标支持 `切换到窗口`、`打开新窗口`（运行中）、`以管理员身份运行`、`打开文件位置` 与 `从 Dock 移除`。
- **首次安装可选预填**：仅在运行首次安装向导（`setup.exe`）时，“常用应用”步骤会可选列出从开始菜单/桌面读取到的常见快捷方式供勾选，也可直接跳过保持空栏。
- **后台队列启动与运行状态跟踪**：左键点击通过独立工作线程队列（`LauncherService`，2 线程、上限 16 项）异步启动目标应用，避免阻塞主窗口消息循环；结合 WinEvent 钩子（含 UWP `ApplicationFrameWindow` 与 Cloak 过滤）显示运行指示圆点，并支持点击已运行应用时聚焦、多窗切换或最小化。

### 渲染、外观与交互

- **CPU 默认渲染与可选 GPU 加速**：默认采用 `tiny-skia` CPU 光栅化（`gpu_acceleration` 默认为 `false`）；在设置中心“外观”页开启“GPU 加速”后启用 D3D11 + Direct2D + DirectComposition 路径，若初始化或提交失败则自动单向回退到 CPU 渲染，无需重启。设置环境变量 `GLIDE_DOCK_RENDERER=cpu` 可强制使用 CPU 路径。
- **六档背景材质**支持毛玻璃（默认）、液态玻璃、晶透玻璃、清透玻璃、极简半透和纯透明。可在设置中心或托盘菜单切换材质。纯透明及 0% 透明度下仍保留图标间隙的悬停和右键热区。
- **液态玻璃 · 清透透镜**在桌面层按像素折射静态壁纸。使用动态壁纸或置顶显示时，由 Windows 合成器实时折射桌面和后方窗口，弯折从外沿逐渐过渡到清透的中心。亮弧随指针移动。外观页的“实时折射”默认开启，可单独关闭窗口内容折射。开启实时折射后，Windows 贴靠预览位置稳定时会在本机读取一次 Dock 背后的合成画面，用壁纸的弯折曲线处理边缘，中心保持实时。画面仅在内存中处理，不写入文件或上传。关闭实时折射或系统不支持取样时，预览期间保留原生玻璃和高光。预览使用 36 DIP 圆角，实际圆角由外观设置控制。“清透玻璃”仍为独立的无模糊材质。
- **屏幕位置、动态层级与全屏让步**：响应 DPI 与显示器变化事件并重新布局；支持桌面同级（默认）、动态层级、始终置顶三种层级，在前景窗口切换及展示桌面后主动恢复目标 Z 序，支持“全屏应用让步”与屏幕底边悬停唤醒（带触发/保持滞回防抖动）。
- **自动隐藏（始终 / 智能）**：支持在设置中心“行为”页启用自动隐藏，提供“始终自动隐藏”与“智能隐藏（仅当窗口遮挡 Dock 区域时）”两种策略及延迟调节；隐藏时配合工作区底边区域裁剪平滑滑出并在完全收起后停止帧循环，鼠标贴近底边即可唤出到最前一层。
- **全局快捷键与键盘导航**：默认注册 `Ctrl + Alt + D`（可在“行为”页录制自定义快捷键，或选用 `Alt + Space` / `` Alt + ` `` 等预设）快速呼出/隐藏 Dock；呼出后支持 `←/→`、`Home/End`、`Enter/Space`、数字键 `1–9`、`Shift+F10` 与 `Esc` 全键盘导航，失焦自动收起。
- **动画与空闲省电**：内置 6 套悬停动画预设（默认 `GlideZoom`）与 4 套启动动画预设（默认 `GlideLaunch`），可调节放大倍率、时长、弹性与影响范围，并支持跟随系统“减少动态效果”。空闲期间不运行常驻动画循环，连续空闲 5 秒先清理辅助与 GPU 临时缓存，满 15 秒释放主画布并整理进程工作集。
- **独立弹窗菜单**：图标右键菜单与托盘右键菜单使用独立的分层弹出窗口（`MenuWindowPool` / `TrayMenuView`），支持多选分隔、子菜单与 DPI 缩放，不与主 Dock 共用窗口表面。

### 设置中心、托盘、自动更新与守护

- **按需启动的独立设置进程**：设置界面（`glide-settings.exe`，Rust + Slint）不会常驻后台；点击托盘图标、Dock 右键菜单或执行 `--settings` 时才启动，关闭设置窗口即退出并释放界面与字体选择资源。
- **双向实时同步**：主进程通过 `stdin` 初始化并将实时配置通过 `WM_COPYDATA`（含 PID 校验及 1 MiB 上限检查）推送给设置窗口；所有修改均由 `glide-dock.exe` 作为唯一写者以原子写入方式（300 ms 防抖）保存到 `config.json`。设置窗口包含 **常规、外观、行为、动画、诊断与维护、关于** 6 个主页面及「开源许可与声明」子页，并配合独立的 **字体资源管理器（`FontManagerWindow`）**、**软件更新窗口（`UpdateWindow`）** 与 **提示弹窗（`NoticeDialog`）**。
- **全局统一字体与本地/云端字体管理**：Dock 主栏、设置中心、字体资源管理器、更新窗与通知弹窗统一使用一套全局中/英文字体配置（默认调用系统字体：中文微软雅黑、英文 Segoe UI）；字体资源已拆分至独立双平台仓库 [`won114514/fonts`](https://github.com/won114514/fonts)（[CNB 镜像](https://cnb.cool/won114514/fonts)），可在设置中心“常规”页打开独立「字体资源管理器」或通过安装器实时拉取云端 `catalog.json`、查看压缩包体积、多选批量安装/卸载字体包（按需合并为单次 UAC 确认），并支持导入本地 `.ttf`/`.otf` 字体文件，同时写入 `%LOCALAPPDATA%\Glide-Dock\fonts-catalog-cache.json` 与独立 `font.json` 元数据。
- **双源自动更新与按需下载、断点续传、崩溃守护**：正式安装版可在“关于”页检查更新，支持 CNB OpenAPI（`api.cnb.cool`，只读公共令牌）与 GitHub Releases 双源（智能路由下优先最快源并支持跨源断点续传、HTTP Range 续传、指数退避重试与全量 SHA-256 校验）；在“关于”页手动检查后弹出独立 `UpdateWindow` 由用户按需下载与随时取消，后台自动检查则静默下载校验完成后直接弹出就绪更新窗；确认安装后启动 `Setup.exe --auto-update` 静默升级并在完成后自动关闭窗口拉起新版；支持 `--guard` 异常退出自动拉起（指数退避 `1s / 2s / 4s / 8s / 15s`，60 秒内最多重启 5 次，稳定运行 10 分钟重置计数），配合 `Local\Glide-Dock.Guard.Stop` 事件支持更新前零竞态优雅停机。

### 在线引导安装器、原生安装器与卸载程序

- **轻量在线引导安装器（`bootstrapper/` → `Glide-Dock-WebSetup.exe`）**：纯 Win32 + Direct2D/DirectWrite 编写（ThinLTO 约 `0.54 MiB`），随官方网站静态文件直接分发（不包含在 GitHub/CNB Release 中），复用主工程 `dock-platform-windows` 的白名单 HTTPS、双源探测与 SHA-256 校验；视觉与原生安装进度页统一，启动后并发查询最新稳定版元信息与 `.sha256`，经用户点击「确认下载」后拉取完整安装包（支持断点续传），校验通过自动启动安装向导，再次打开命中本地校验缓存时直接显示「启动安装」。
- **原生 Slint 安装向导（`installer/` → `Glide-Dock-v<version>-Setup.exe`）**：基于 Slint 1.19 构建，无需 WebView2 Runtime 或 .NET；支持 Windows 11 原生 DWM 圆角、明暗主题跟随、内置轻量开源字体子集 `Glide Setup Sans`（400/500，SIL OFL 1.1）、`[profile.installer]` 体积优化（ThinLTO）及 zip 压缩内嵌卸载器；支持全新安装、版本升级、修复/更改目录、快捷方式配置与可选云端字体安装，仅在需要系统权限时触发 UAC。
- **独立卸载程序（`uninstaller/`）**：通过 `#[cfg(glide_uninstaller)]` 编译期物理隔离安装/升级路径生成单独的 `Glide-Dock 卸载程序.exe`，支持正常与静默卸载，并基于快照在失败时回滚；卸载默认保留用户的 `config.json` 配置。

### 界面与动效预览

#### Dock 外观、交互与动效

<p align="center">
  <img src="preview/02-dock-light.png" alt="浅色主题 Dock" width="400" />
  <img src="preview/04-dock-tooltip.png" alt="悬停名称气泡" width="400" />
  <br />
  <img src="preview/05-dock-menu.png" alt="Dock 图标右键菜单" width="400" />
  <img src="preview/07-dock-drag.png" alt="拖拽重排与插入指示" width="400" />
  <br />
  <img src="preview/41-dock-liquid-glass-dark.png" alt="液态玻璃 · 深色桌面" width="400" />
  <img src="preview/42-dock-liquid-glass-light.png" alt="液态玻璃 · 浅色桌面" width="400" />
  <br />
  <img src="preview/40-dock-transparent-dark.png" alt="纯透明材质预览" width="400" />
  <br />
  <img src="preview/15-motion-glide-zoom.png" alt="Glide Zoom 悬停预设" width="400" />
  <img src="preview/19-motion-glow.png" alt="Glow 悬浮光晕预设" width="400" />
</p>

#### 设置中心、字体管理与更新窗口（Slint UI）

<p align="center">
  <img src="preview/11-settings-light.png" alt="设置中心 · 常规（浅色）" width="400" />
  <img src="preview/12-settings-dark.png" alt="设置中心 · 外观（深色）" width="400" />
  <br />
  <img src="preview/30-settings-behavior-light.png" alt="设置中心 · 行为（浅色）" width="400" />
  <img src="preview/31-settings-motion-dark.png" alt="设置中心 · 动画（深色）" width="400" />
  <br />
  <img src="preview/32-settings-diagnostics-dark.png" alt="设置中心 · 诊断与维护（深色）" width="400" />
  <img src="preview/33-settings-about-light.png" alt="设置中心 · 关于与更新（浅色）" width="400" />
  <br />
  <img src="preview/34-font-manager-light.png" alt="字体资源管理器（浅色）" width="400" />
  <img src="preview/35-settings-open-source-light.png" alt="设置中心 · 开源许可与声明（浅色）" width="400" />
  <br />
  <img src="preview/36-update-available-light.png" alt="软件更新窗口 · 发现新版本（浅色）" width="400" />
  <img src="preview/37-update-ready-dark.png" alt="软件更新窗口 · 已就绪可安装（深色）" width="400" />
</p>

#### 安装与维护向导（旧版 Fluent UI 历史截图）

<p align="center">
  <img src="preview/25-installer-fluent-light.png" alt="安装器浅色向导" width="400" />
  <img src="preview/26-installer-fluent-dark.png" alt="安装器深色向导" width="400" />
</p>

---

## 尚未实现的功能

以下能力在当前版本中明确尚未完成，实际行为以对应模块实现为准：

- **多显示器固定选择（`display_id`）**：配置结构中预留了相关模型思路，但尚未开放按显示器固定绑定与跨屏持久化。

---

## 渲染、字体与进程模型

| 组件 | 可执行文件 / Crate | 运行时职责 |
| --- | --- | --- |
| 核心模型与算法 | `crates/dock-core` | `#![forbid(unsafe_code)]`，状态规范化、布局几何、悬停/启动动画、IPC 协议 |
| 配置持久化 | `crates/dock-storage` | Schema v0→v5 迁移、`.corrupt-<ms>.json` 损坏备份、只读高版本保护、原子落盘 |
| 场景绘制 | `crates/dock-render` | 与窗口解耦的命令构建、`tiny-skia` 软渲染与有界缓存（排版/光栅/菜单背景） |
| 系统边界 | `crates/dock-platform-windows` | Win32 窗口、DWM/HostBackdrop、WinEvent、Shell/COM STA、DirectWrite、WinHTTP 白名单与 SHA-256 校验 |
| Dock 主进程 | `app` (`glide-dock.exe`) | 纯消息驱动循环、可选 GPU 呈现与 CPU 回退、托盘与独立菜单弹窗、配置唯一写者 |
| 设置中心 | `settings-ui` (`glide-settings.exe`) | 按需拉起的 Slint 界面进程，负责设置中心、字体资源管理器、独立更新窗与通知弹窗 |
| 在线引导安装器 | `bootstrapper` (`glide-bootstrap.exe` → `Glide-Dock-WebSetup.exe`) | 纯 Win32 + Direct2D/DirectWrite 在线下载壳，双源元数据探测、断点续传、SHA-256 校验与本地缓存启动 |
| 安装 / 卸载程序 | `installer` (`Setup.exe`) / `uninstaller` (`Glide-Dock 卸载程序.exe`) | 原生 Slint 1.19（无 WebView2 依赖，内置 `Glide Setup Sans` 子集），支持安全路径校验与快照回滚 |

---

## 仓库结构与相关文档

```text
Glide-Dock/
├── app/                          # Dock 主程序（glide-dock.exe）
├── settings-ui/                  # 独立设置中心与通知窗（glide-settings.exe，Slint）
├── bootstrapper/                 # 轻量在线引导安装器（Glide-Dock-WebSetup.exe，Win32 + Direct2D/DirectWrite）
├── installer/                    # 原生 Slint 安装、升级与维护向导（含 assets/fonts 轻量字体子集）
├── uninstaller/                  # 独立卸载可执行文件（条件编译复用 installer/src/engine）
├── crates/
│   ├── dock-core/                # 纯 Rust 模型、动画、布局与 IPC 类型（禁止 unsafe）
│   ├── dock-storage/             # 配置读取、原子保存与 Schema 迁移
│   ├── dock-render/              # 场景构建与 tiny-skia 软件光栅器
│   └── dock-platform-windows/    # Win32 / COM / DirectWrite / WUC / WinHTTP 封装层
├── assets/
│   ├── brand/                    # 图标、SVG 与多分辨率 PNG/ICO
│   └── start-menu/               # “添加开始菜单”按钮图标资源
├── docs/                         # 项目文档与版本说明
├── preview/                      # 离线及实机对比预览图
└── scripts/                      # 打包、原生/在线安装包构建（含 build-bootstrap.ps1）与发布镜像脚本
```

延伸文档：

- [文档中心](docs/README.md) — 全仓库文档导航与系统鸟瞰
- [系统架构总览](docs/ARCHITECTURE.md) — Crate 分层依赖图、多进程与 IPC 拓扑、事件循环、混合渲染、`.gdi` 图标缓存与事务化安装引擎
- [代码开发规范](docs/CODING_STANDARDS.md) — 分层约束、`unsafe` 边界与 RAII 规范、Win32/IPC/HTTP 安全要求与提测标准
- [动效、帧调度与渲染管线](docs/ANIMATION.md) — 五层动效引擎、`Glide Zoom` 连续放大场、6 套悬停 / 4 套启动预设与 CPU/GPU 呈现
- [应用启动、图标缓存与商店应用](docs/LAUNCHER.md) — `LauncherService` 异步启动队列、`AppsFolder` UWP 接入与 `.gdi` 图标磁盘缓存
- [GitHub 与 CNB 双平台发布](docs/RELEASING.md) — CI 7 任务流水线、离线包门禁、官网直链引导器与双平台发布恢复机制
- [预览图生成说明](preview/README.md) — 离线场景与实机截图的生成与验收方式
- [安装器开发说明](installer/README.md) — 原生 Slint 安装向导与在线引导器构建说明
- [隐私政策](docs/PRIVACY_POLICY.md) — 零后台遥测承诺、桌面端按需授权与反馈数据处理清单、HTTPS 白名单与清理规则
- [用户协议](docs/USER_AGREEMENT.md) — 最终用户许可及使用协议、开源许可边界与免责条款

---

## 本地构建、测试与打包

### 环境要求

- **操作系统**：Windows 10 / 11 x64（毛玻璃效果与现代化交互主要面向 Windows 11 调试验证）
- **Rust 工具链**：1.95+（Workspace `edition = "2024"`、`rust-version = "1.95"`）及 Visual Studio Build Tools（MSVC 链接器与 Windows SDK）
- **Node.js**：仅在运行发布脚本单元测试时所需
- **运行时零额外依赖**：`glide-dock.exe`、`glide-settings.exe`、`Glide-Dock-WebSetup.exe`、`Setup.exe` 与 `Glide-Dock 卸载程序.exe` 均不依赖 WebView2，也不依赖 .NET

### 常用开发与验证命令

```powershell
# 1. 运行主程序
cargo run --locked -p glide-dock

# 2. 格式、Clippy 与全工作区单元测试（含原生安装器/卸载器与引导器）
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace

# 3. 最小化端到端自检
cargo run --locked -p glide-dock -- --selftest
cargo run --locked -p glide-settings -- --selftest

# 4. 发布脚本单元测试（可选）
node --test scripts/tests/publish-cnb.test.mjs scripts/tests/mirror-github-release.test.mjs

# 5. 构建便携包与原生离线安装包（CI/正式发版默认方式）
powershell -ExecutionPolicy Bypass -File scripts\package.ps1
powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1 -OutputDirectory dist\installer

# （可选）本地构建在线引导安装器（供官网静态文件更新）
powershell -ExecutionPolicy Bypass -File scripts\build-bootstrap.ps1 -OutputDirectory dist\bootstrap
```

---

## 常用命令行参数

| 参数 | 说明 |
| --- | --- |
| `--settings` | 若已有实例运行则唤醒并打开设置窗口，否则启动 Dock 并打开设置窗口 |
| `--demo` | 使用独立示例配置预览效果，不覆盖当前用户正式配置 |
| `--config <path>` | 指定配置文件路径运行 |
| `--autostart` | 开机自启模式 |
| `--guard` / `--guard-pid <pid>` | 以守护进程模式运行，监控主进程异常退出并按指数退避策略重启 |
| `--selftest` | 无头/离屏快速自检渲染与核心逻辑后退出（`glide-dock` / `glide-settings` 均支持） |
| `--render-preview [dir]` | 生成预览图：`glide-dock` 优先调用实机 DWM `GlassBackdrop`（不可用时自动退化为无边离屏合成，可选 `--preview-icons auto\|showcase\|system`）；`glide-settings` 经 Slint 软件渲染器生成全部 6 个设置页面、开源许可子页、字体资源管理器与更新窗口预览图 |

---

## 配置与数据位置

- **配置文件**：`%APPDATA%\Glide-Dock\config.json`（使用 `config.json.tmp` + `sync_all` + 替换原子落盘；无法解析的文件自动备份为 `config.json.corrupt-<timestamp>.json`）；图标磁盘缓存位于 `%LOCALAPPDATA%\Glide-Dock\icon-cache\*.gdi`
- **更新与字体缓存目录**：在线引导安装器与主程序更新器共用 `%LOCALAPPDATA%\Glide-Dock\Updates\` 下载及 `.download` 断点续传缓存；从独立字体仓库 `won114514/fonts` 下载的云端目录缓存位于 `%LOCALAPPDATA%\Glide-Dock\fonts-catalog-cache.json`，字体断点下载缓存位于 `%LOCALAPPDATA%\Glide-Dock\FontCache\downloads\`；解压后的字体包按目录写入安装目录 `assets\fonts\<Dir>\`（附带 `font.json`），只读安装目录会在设置/安装时按需通过单次 UAC 请求写入
- **安装注册表位置**：写入 `HKCU` 或 `HKLM` 下的 `Software\Microsoft\Windows\CurrentVersion\Uninstall\Glide-Dock`（仅注册 `DisplayName`、`InstallLocation`、`UninstallString`、`NoModify`、`NoRepair` 等标准卸载元数据）

---

## 开源许可

本仓库代码基于 **MIT OR Apache-2.0** 双许可协议发布，详见 [LICENSE-MIT](LICENSE-MIT) 与 [LICENSE-APACHE](LICENSE-APACHE)。

原生安装向导内置的轻量界面字体子集 `Glide Setup Sans`（`400`/`500` 字重，源自 Noto Sans SC，见 `installer/assets/fonts/OFL.txt`）以及独立字体仓库 `won114514/fonts` 分发的可选开源字体均采用 **SIL Open Font License 1.1（OFL-1.1）**。
