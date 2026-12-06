# 应用启动、图标缓存与商店应用

本文档说明 Glide-Dock 的条目解析（`.lnk` / 文件 / 目录 / URL / 商店应用）、`LauncherService` 异步启动队列、`WindowTracker` 运行状态追踪，以及面向冷启动低内存的 `.gdi` 图标磁盘缓存与延迟 COM 提取流水线。

**核心实现位置**：

- 数据模型与推断规则：`crates/dock-core/src/models.rs`（`LaunchType`、`DockItem`）
- 启动分派与快捷方式解析：`crates/dock-platform-windows/src/shell.rs`、`crates/dock-platform-windows/src/resolver.rs`
- 商店应用扫描与原生选择菜单：`crates/dock-platform-windows/src/store.rs`
- 磁盘缓存与图标提取：`crates/dock-platform-windows/src/icon_cache.rs`、`crates/dock-platform-windows/src/icons.rs`
- 窗口事件钩子与进程匹配：`crates/dock-platform-windows/src/tracker.rs`、`crates/dock-platform-windows/src/system.rs`
- 后台启动队列与主程序接线：`app/src/launcher.rs`、`app/src/app/{items,menu,render,input}.rs`

---

## 1. 端到端数据流架构

主线程从不直接阻塞在 `CreateProcessW`、`ShellExecuteExW` 或 Shell COM 扫描中；拖入、商店扫描、图标提取与应用启动均由独立命名工作线程异步完成并通过 `WM_APP + N` 回传 UI 线程。

```mermaid
flowchart TD
    Drop["资源管理器拖放 (WM_DROPFILES)"] --> Resolve["ResolveService\n(glide-dock-resolver · 延迟 STA COM)\n解析 IShellLinkW / 环境变量"]
    MenuStore["右键「添加商店应用...」"] --> Store["StoreAppService\n(glide-dock-store-apps · 延迟 STA COM)\n枚举 FOLDERID_AppsFolder"]

    Resolve -->|"WM_PATHS_RESOLVED (WM_APP+4)"| Insert["DockApp::items.rs\n构造 DockItem + normalize() + 300ms 写盘"]
    Store -->|"WM_APP_STORE_APPS (WM_APP+5)\nTrackPopupMenuEx 选择"| Insert

    Insert --> IconFlow["图标加载 (IconCache .gdi → IconService)"]
    Insert --> Click["用户点击图标 (WM_LBUTTONUP)"]

    Click --> Motion["MotionEngine::begin_launch()\n进入 Running / Waiting 状态"]
    Click --> Queue["LauncherService\n(2 线程 glide-launch-0/1 · 有界队列 16 · STA COM)"]
    Queue -->|"shell::launch()"| OS["CreateProcessW / ShellExecuteExW / AAM"]
    Queue -->|"WM_APP_LAUNCH_RESULT (WM_APP+3)"| Result["成功: 保持 Waiting\n失败: 140ms 回落 + 错误气泡"]

    OS -.->|"目标顶层窗口创建/显示/隐藏"| Hook["WindowTracker (SetWinEventHook)\nWM_APP_WINDOW_EVENT → 80ms 防抖"]
    Hook --> Running["visible_window_paths() PID 去重\n点亮/熄灭运行圆点并结束 Waiting"]
```

---

## 2. `LaunchType` 分派与推断规则

`DockConfig` 从 Schema `v3` 起显式持久化每个条目的 `launch_type`；`auto` 仅用于反序列化缺失字段，经 `DockConfig::normalize()` 后必定归一化为以下 6 种具体类型之一：

| `launch_type` | Serde 别名 | 目标形态 | 启动实现（`shell::launch`） |
| --- | --- | --- | --- |
| `exe` | — | `.exe` / `.com` | 展开 `%VAR%` 后调用 `CreateProcessW`（带标准用户 `CreateEnvironmentBlock`、原始 `arguments` 与有效工作目录）；失败时回退至快捷方式或 `ShellExecuteExW` |
| `shortcut` | `lnk` | `.lnk` 快捷方式 | 快捷方式存在时调用 `ShellExecuteExW("open")`（`SEE_MASK_NOASYNC \| SEE_MASK_FLAG_NO_UI`），保留快捷方式原生语义 |
| `file` | — | 普通文件 | `ShellExecuteExW("open")` |
| `folder` | — | 目录 | `ShellExecuteExW("open")` |
| `url` | — | `http://` / `https://` | `ShellExecuteExW("open")` |
| `packaged_app` | `packaged`, `uwp`, `store` | AppUserModelID（AUMID） | 剥离 `shell:AppsFolder\` 前缀，优先 `IApplicationActivationManager::ActivateApplication(..., AO_NONE)` |

### `DockItem::infer_launch_type()` 推断优先级

当 `launch_type == Auto` 时按严格顺序判定：

1. `ItemKind::Separator | Widget` → `File`；
2. `is_packaged_target(target)`（前缀 `shell:AppsFolder\` 或含 `!` 且不含 `\`、`/`、`:`）→ `PackagedApp`；
3. `http://` 或 `https://` → `Url`；
4. 扩展名为 `.lnk`，或存在 `shortcut_path` 且 `target_path` 为空 → `Shortcut`；
5. 扩展名为 `.exe` 或 `.com` → `Exe`；
6. `ItemKind::Folder` → `Folder`；
7. `ItemKind::Application` 且无扩展名 → `Shortcut`；
8. 其余情况 → `File`。

### `DockItem` 持久化字段语义

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `id` | `u32` | 稳定非零自增主键，重命名或迁移配置不破坏引用 |
| `display_name` | `String` | 悬停提示与菜单显示名 |
| `target_path` | `String` | EXE 路径、文件、目录、URL 或裸 AUMID |
| `shortcut_path` | `Option<String>` | `.lnk` 原路径，用于图标提取兜底与启动失败回退 |
| `arguments` | `Option<String>` | 保留快捷方式原始命令行参数，避免破坏引号语义 |
| `working_directory` | `Option<String>` | 原样传给 `CreateProcessW` / `ShellExecuteExW`（无有效目录时 `exe` 回退到父目录） |
| `launch_type` | `LaunchType` | `v3` 起显式落盘，避免每次点击重复解析 `.lnk` |

---

## 3. 点击启动、队列限流与运行态确认

```mermaid
sequenceDiagram
    participant UI as DockApp (UI 线程)
    participant Pool as LauncherService (2 线程 · 上限 16)
    participant OS as Windows Shell / 进程
    participant Tracker as WindowTracker (SetWinEventHook)

    UI->>UI: WM_LBUTTONUP → pointer_up() + motion.begin_launch()
    UI->>Pool: submit(LaunchRequest)
    alt 队列已满 (len >= 16)
        Pool-->>UI: 立即返回错误「启动队列已满，请稍后再试」
    else 入队成功
        Pool->>OS: 执行 shell::launch()
        Pool-->>UI: PostMessageW(WM_APP_LAUNCH_RESULT)
        alt 启动调用失败
            UI->>UI: motion.launch_failed() (140ms 回中) + 显示错误气泡 (2600ms)
        else 启动调用成功
            Note over UI: 仅表示投递成功，不直接点亮运行圆点，继续保持 Waiting 呼吸点
            OS-->>Tracker: 顶层窗口 EVENT_OBJECT_CREATE / SHOW
            Tracker-->>UI: WM_APP_WINDOW_EVENT → TIMER_RUNNING (80ms 防抖)
            UI->>UI: visible_window_paths() PID 去重 + paths_match 零分配比对
            UI->>UI: window_detected() 结束 Waiting 并点亮运行圆点
        end
    end
    Note over UI: 若 12 秒内无可见顶层窗口（托盘/后台应用），Waiting 自动超时回到 Idle
```

- **右键辅助动作**：`shell::reveal()` 对商店应用打开 `shell:AppsFolder`，对目录直接打开，对普通文件调用 `explorer.exe /select,"<path>"`（过滤引号）；「开始菜单」组件通过 `open_start_menu()` 发送 `VK_LWIN` 按键事件，不拉起 `cmd.exe` 或 PowerShell。

---

## 4. 商店应用（`AppsFolder`）扫描与 Low Integrity 回退

### 4.1 按需枚举 `FOLDERID_AppsFolder`

点击 Dock 空白处右键菜单 **添加商店应用...** 时：

1. `StoreAppService` 在 `glide-dock-store-apps` 线程按需初始化 `ComGuard::sta()`，调用 `SHGetKnownFolderItem(&FOLDERID_AppsFolder)` 并绑定 `IShellFolder::EnumObjects`。
2. 遍历 `IEnumIDList` 读取 `SIGDN_DESKTOPABSOLUTEPARSING` 与 `SIGDN_NORMALDISPLAY`，仅保留 `is_packaged_target(&aumid)` 为真的 UWP/MSIX 应用（跳过普通 Win32 快捷方式），大小写不敏感去重并按显示名排序。
3. 回传 UI 线程后通过原生 `TrackPopupMenuEx` 展示选择菜单；选中项转换为 `ResolvedEntry::packaged_app`，复用拖入路径的去重、图标加载与落盘流程。

> 之所以采用 `FOLDERID_AppsFolder` 而非 WinRT `PackageManager::FindPackages()`，是因为普通桌面进程调用后者常遇 `E_ACCESSDENIED`；而 `AppsFolder` 直接反映当前用户开始菜单中的可启动项，权限模型稳定。

### 4.2 Low Integrity 回退

`IApplicationActivationManager` 会拒绝 Low Integrity 进程调用（例如直接从受低完整性标记的工作区运行 `target\release\glide-dock.exe`）：

1. 优先尝试 `IApplicationActivationManager::ActivateApplication`；
2. 若 COM 创建或激活失败，自动回退至既有 `.lnk` 快捷方式或 `ShellExecuteExW("open", "shell:AppsFolder\\<aumid>")`；
3. 回退仍失败时再通过 `WM_APP_LAUNCH_RESULT` 向 UI 报告错误。

正式打包产物（`scripts/package.ps1`、`scripts/build-installer.ps1`）会显式设置并校验 **Medium 完整性标签（`S-1-16-8192`）**，安装版中 AAM 可正常工作。

---

## 5. `.gdi` 图标磁盘缓存与延迟 COM 提取

为避免启动首帧就拉起 `IShellItemImageFactory`、WIC 及缩略图 Shell 扩展 DLL 导致启动慢与工作集膨胀，图标系统采用磁盘二进制缓存 + 延迟 COM 架构：

```mermaid
flowchart LR
    Req["DockApp::dispatch_icon_requests()\n(候选路径列表 + 目标像素边长)"] --> Sync{"!force_refresh 且\nIconCache::load() 命中?"}
    Sync -->|"命中"| Fast["直接写入 IconMap\n首帧即刻渲染 (0 COM 加载)"]
    Sync -->|"未命中 / 失效"| Async["入队 IconService (glide-dock-icons)\n携带单调递增 generation"]
    Async --> CheckGen{"generation 已过期?"}
    CheckGen -->|"是"| Drop["立即丢弃过期请求"]
    CheckGen -->|"否"| LazyCom["首次 miss 延迟初始化 ComGuard::sta()\nIShellItemImageFactory::GetImage\nGetDIBits + 单遍原地预乘归一化"]
    LazyCom --> Save["原子写 .tmp → rename .gdi\n每 16 次写入超 256 项按 mtime 裁剪至 192"]
    Save --> Notify["PostMessageW(WM_ICON_READY)\n队列空闲 2 秒调用 CoFreeUnusedLibrariesEx"]
```

### `.gdi` 缓存文件格式与失效策略（`crates/dock-platform-windows/src/icon_cache.rs`）

- **存储目录**：`%LOCALAPPDATA%\Glide-Dock\icon-cache\*.gdi`（`dock_storage::icon_cache_dir()`）。
- **文件名键**：对 `("GDIC", version=1, requested_size, [len + lowercase(path)]..., count)` 计算 SHA-256，取前 16 字节编码为 32 位小写十六进制文件名。
- **二进制布局**：48 字节小端序文件头（`MAGIC="GDIC"`、`version=1`、`requested_size`、`width`、`height`、`flags`、`stamps_hash`、`cached_at_secs`、`rgba_checksum`）+ 精确长度的预乘 RGBA 像素体（最大边长 `1024 px`）。
- **失效校验**：
  - **普通文件**：记录 `file_size + last_write_time`，文件替换或更新立即失效。
  - **目录**：忽略普通子文件增删（避免固定“下载”目录频繁失效），仅监控目录内 `desktop.ini` 的大小与修改时间。
  - **缺失路径**：打标 `"M"`，若原先缺失的 `.lnk` 重新出现则立即失效以恢复快捷方式自定义图标。
  - **虚拟路径（`shell:*` 商店应用）**：置 `FLAG_VIRTUAL`，采用 **7 天 TTL**（`PACKAGED_TTL_SECS = 7 * 24 * 3600`）定期刷新。
  - **完整性校验**：验证精确文件字节长度与 64 位 FNV-1a 像素校验和；损坏文件静默忽略并重新提取。

---

## 6. 验证与测试覆盖

```powershell
# 核心模型 launch_type 推断与去重、存储迁移、平台解析与磁盘缓存单测
cargo test --locked -p dock-core
cargo test --locked -p dock-platform-windows icon_cache
cargo test --locked -p dock-platform-windows resolve
cargo test --locked -p glide-dock launcher
```

关键测试覆盖点：

- `icon_cache::tests`：常规文件存取与尺寸隔离、目标更新与缺失 `.lnk` 恢复失效、文件夹仅响应 `desktop.ini` 变更、头部魔数与像素 FNV-1a 损坏拦截、虚拟路径 7 天 TTL 过期与旧条目裁剪；
- `shell` / `resolver` 测试：真实 `.lnk` 解析为 `LaunchType::Exe` 并保留命令行参数与工作目录；
- `launcher` 测试：2 线程并发派发与 16 项有界队列溢出拒绝；
- Medium 完整性打包验证：使用 `scripts/package.ps1` 生成的产物实测商店应用枚举、AUMID 图标提取与 AAM 激活。
