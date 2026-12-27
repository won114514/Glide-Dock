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
    Drop["资源管理器拖放 (WM_DROPFILES)"] --> Resolve["ResolveService\n(glide-dock-resolver · 延迟 STA COM)\nIShellLinkW: 目标/参数/工作目录/图标位置\n空目标 → GetIDList → shell:::{GUID}"]
    MenuStore["右键「添加商店应用...」"] --> Store["StoreAppService\n(glide-dock-store-apps · 延迟 STA COM)\n枚举 FOLDERID_AppsFolder"]
    MenuSystem["右键「添加系统项...」"] --> System["SystemItemService\n(glide-dock-system-items · 延迟 STA COM)\nSHGetKnownFolderItem → shell:::{GUID}"]

    Resolve -->|"WM_PATHS_RESOLVED (WM_APP+4)"| Insert["DockApp::items.rs\n构造 DockItem + normalize() + 300ms 写盘"]
    Store -->|"WM_APP_STORE_APPS (WM_APP+5)\nTrackPopupMenuEx 选择"| Insert
    System -->|"WM_APP_SYSTEM_ITEMS (WM_APP+13)\nTrackPopupMenuEx 选择"| Insert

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

`DockConfig` 从 Schema `v3` 起显式持久化每个条目的 `launch_type`；`auto` 仅用于反序列化缺失字段，经 `DockConfig::normalize()` 后必定归一化为以下 7 种具体类型之一：

| `launch_type` | Serde 别名 | 目标形态 | 启动实现（`shell::launch`） |
| --- | --- | --- | --- |
| `exe` | — | `.exe` / `.com` | 展开 `%VAR%` 后调用 `CreateProcessW`（带标准用户 `CreateEnvironmentBlock`、原始 `arguments` 与有效工作目录）；失败时回退至 `ShellExecuteExW` |
| `shortcut` | `lnk` | 未能解析的 `.lnk`，`target_path` 就是快捷方式本身 | `ShellExecuteExW("open")`（`SEE_MASK_NOASYNC \| SEE_MASK_FLAG_NO_UI`），保留快捷方式原生语义 |
| `shell_item` | `shell`, `virtual` | `shell:::{GUID}` 命名空间解析名（此电脑、回收站、控制面板、网络） | `ShellExecuteExW("open")`；失败回退至系统目录下的 `explorer.exe "<解析名>"`。不传参数与工作目录 |
| `file` | — | 普通文件 | `ShellExecuteExW("open")` |
| `folder` | — | 目录 | `ShellExecuteExW("open")` |
| `url` | — | `http://` / `https://` | `ShellExecuteExW("open")` |
| `packaged_app` | `packaged`, `uwp`, `store` | AppUserModelID（AUMID） | 剥离 `shell:AppsFolder\` 前缀，优先 `IApplicationActivationManager::ActivateApplication(..., AO_NONE)` |

### `infer_launch_type()` 推断优先级

判定逻辑只有一份实现：`dock_core::models::infer_launch_type(target, kind)`，`DockItem::infer_launch_type()` 与平台层 `shell::resolve()` 共同委托它，避免两侧漂移。

当 `launch_type == Auto` 时按严格顺序判定：

1. `ItemKind::Separator | Widget` → `File`（在 `DockItem` 方法内短路）；
2. `is_shell_item_target(target)`（`shell:::` 前缀或裸 `::{`）→ `ShellItem`；
3. `is_packaged_target(target)`（前缀 `shell:AppsFolder\` 或含 `!` 且不含 `\`、`/`、`:`）→ `PackagedApp`；
4. `http://` 或 `https://` → `Url`；
5. 扩展名为 `.lnk` → `Shortcut`；
6. 扩展名为 `.exe` 或 `.com` → `Exe`；
7. `ItemKind::Folder` → `Folder`；
8. `ItemKind::Application` 且无扩展名 → `Shortcut`；
9. 其余情况 → `File`。

`DockItem::normalize()` 还会把裸 `::{GUID}` 规范化为 `shell:::{GUID}`（`canonical_shell_target`），并清理空白 `icon_location`。

### `DockItem` 持久化字段语义

自 Schema `v5` 起 **不再保存 `shortcut_path`**：快捷方式在添加时就被完整解析进 `target_path` / `arguments` / `working_directory` / `icon_location`，因此 `config.json` 自包含，导出后不依赖原始 `.lnk` 是否仍存在于本机。

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `id` | `u32` | 稳定非零自增主键，重命名或迁移配置不破坏引用 |
| `display_name` | `String` | 悬停提示与菜单显示名；虚拟项取 `SIGDN_NORMALDISPLAY` 的本地化名 |
| `target_path` | `String` | 唯一启动依据：EXE 路径、文件、目录、URL、裸 AUMID、`shell:::{GUID}`，或未解析的 `.lnk` |
| `icon_location` | `Option<String>` | 快捷方式自定义图标，形如 `路径,索引`；索引可为负（资源 ID，如 `shell32.dll,-21764`），`0` 也显式写出。`None` 表示用目标自带图标 |
| `custom_icon` | `Option<String>` | Schema `v6` 新增：用户手动指定的图标覆盖，形如 `custom/<sha256_16>.<ext>`（托管于 `%APPDATA%\Glide-Dock\icons\custom\`）或 `pack/<pack_id>/<rel_path>`（图标包手动挑图）。优先级高于全局 `appearance.icon_pack` 与目标自带图标 |
| `arguments` | `Option<String>` | 保留快捷方式原始命令行参数，避免破坏引号语义 |
| `working_directory` | `Option<String>` | 原样传给 `CreateProcessW` / `ShellExecuteExW`（无有效目录时 `exe` 回退到父目录） |
| `launch_type` | `LaunchType` | `v3` 起显式落盘，避免每次点击重复解析 `.lnk` |

去重键为 `target_path + arguments + working_directory`（大小写不敏感）。**`icon_location` 不参与去重**：条目身份是「启动什么」，不是「用哪个图标」。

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

- **右键辅助动作**：`shell::reveal()` 对商店应用打开 `shell:AppsFolder`，对 `shell_item` 直接打开其解析名，对目录直接打开，对普通文件调用 `explorer.exe /select,"<path>"`（过滤引号）；「开始菜单」组件通过 `open_start_menu()` 发送 `VK_LWIN` 按键事件，不拉起 `cmd.exe` 或 PowerShell。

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
2. 若 COM 创建或激活失败，自动回退至 `ShellExecuteExW("open", "shell:AppsFolder\\<aumid>")`；
3. 回退仍失败时再通过 `WM_APP_LAUNCH_RESULT` 向 UI 报告错误。

正式打包产物（`scripts/package.ps1`、`scripts/build-installer.ps1`）会显式设置并校验 **Medium 完整性标签（`S-1-16-8192`）**，安装版中 AAM 可正常工作。

### 4.3 系统项（此电脑 / 回收站 / 控制面板 / 网络）

这些文件夹没有文件系统路径，拖放入口（`HDROP`）也拿不到它们，因此由右键菜单 **添加系统项...** 提供，流程与商店应用同构（`crates/dock-platform-windows/src/system_items.rs`）：

1. `SystemItemService` 在 `glide-dock-system-items` 线程按需初始化 STA，对 `FOLDERID_ComputerFolder` / `RecycleBinFolder` / `ControlPanelFolder` / `NetworkFolder` 调 `SHGetKnownFolderItem`。
2. 读 `SIGDN_DESKTOPABSOLUTEPARSING` 得规范解析名、`SIGDN_NORMALDISPLAY` 得本地化显示名，经 `canonical_shell_target` 统一为 `shell:::{GUID}`。
3. `WM_APP_SYSTEM_ITEMS`（`WM_APP + 13`）回传后走原生 `TrackPopupMenuEx` 选择，转成 `ResolvedEntry::system_item` 复用拖入路径的去重与落盘。

> **不硬编码 CLSID**：Known Folder ID 与命名空间 CLSID 不是同一个 GUID（`FOLDERID_ComputerFolder = {0AC0837C-…}`，此电脑是 `{20D04FE0-…}`），控制面板/网络也有多套 GUID。让 shell 自己给出当前系统的规范解析名，零猜测且天然跨机可用。

`shell_item` 与 `packaged_app` 一样豁免 `compute_unresolved` 的存在性检查（虚拟路径 `Path::exists()` 恒为假）。其运行圆点不会点亮，因为 `paths_match` 匹配不到虚拟路径，与商店应用回退路径的现状一致。

### 4.4 `.lnk` 完整解析与 v4 → v5 迁移

`resolve_shortcut` 除目标/参数/工作目录外还读 `GetIconLocation`；当 `GetPath` 为空（指向命名空间项）时改走 `GetIDList` → `SHCreateItemFromIDList` → `SIGDN_DESKTOPABSOLUTEPARSING`，得到 `shell:::{GUID}`。PIDL 与 `PWSTR` 均由 RAII 守卫 `CoTaskMemFree`，任一步失败都回落到「`target_path` = `.lnk` 自身」的旧行为，绝不丢条目。

刻意**不调用 `IShellLinkW::Resolve()`**：即使带 `SLR_NO_UI` 仍可能搜索卷/网络阻塞数秒，且修复后的绝对路径依然不可跨机移植，对自包含导出没有增益。

Schema `v5` 删除了 `shortcut_path`。迁移在 `dock-storage` 的纯 JSON 层完成（该 crate 严禁 `windows` 与 `unsafe`）：已解析的条目直接删字段；只有快捷方式路径的条目把它提升为 `target_path` 并置 `launch_type = auto`。随后主进程在 `outcome.migrated` 当次，用 `ResolveService::request_replace` 对残留 `.lnk` 条目做**一次性有界（≤32 条）后台重解析**，保留原 id 与原槽位升级为可移植形式；解析失败则保持原样。

### 4.5 回收站交互（拖入删除 / 右键清空 / 状态刷新）

固定了回收站条目（`shell:::{645FF040-5081-101B-9F08-00AA002F954E}`，`is_recycle_bin_target` 识别）后：

- **拖入删除**：`WM_DROPFILES` 命中回收站图标时不走 `AddPaths`，改投 `RecycleJob::Delete`，由 `glide-dock-recycle` 线程以 `SHFileOperationW(FO_DELETE, FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT)` 送入回收站。不弹确认框（拖入是明确手势且结果可从回收站恢复）；锁定态仍整体拒绝拖入。
- **右键清空**：条目菜单为「打开 / 清空回收站 / 从 Dock 移除」。清空走 `SHEmptyRecycleBinW`，**保留 shell 原生确认**（不传 `SHERB_NOCONFIRMATION`），因为清空不可逆；确认与执行都在工作线程，不阻塞 Dock 消息循环。
- **状态刷新**：`SHQueryRecycleBinW` 读取全驱动器 bin 内容。固定 bin 时启动 `TIMER_RECYCLE_POLL`（5 s，移除 bin 即停），外部删除/清空也能刷新；删除/清空作业完成后立即再读。计数变化或作业成功时对该条目走 `IconService::request_fresh` **绕过磁盘缓存**（虚拟路径默认 7 天 TTL 会否则长期返回旧的满/空图标），shell 的 `IShellItemImageFactory` 自动给出满/空图标。计数存于 `DockState.recycle_bin_count`（仅运行时、不落盘），tooltip 显示「回收站（N 项）/（空）」。

所有 shell 调用都在专用 STA 工作线程，结果经 `WM_APP_RECYCLE_RESULT`（`WM_APP + 14`）回传；失败走既有错误气泡。

---

## 5. `.gdi` 图标磁盘缓存与延迟 COM 提取

Dock 首先请求屏幕内的图标，再向两侧各预取最多 8 项。已按当前尺寸加载的图标可以直接复用，即使 Shell 返回的位图小于请求尺寸。磁盘读写和 Shell 提取均由后台线程完成。

```mermaid
flowchart LR
    Req["DockApp::request_viewport_icons"] --> Queue["IconService 请求队列<br/>至多 256 项"]
    Queue --> Cache{"可复用磁盘缓存？"}
    Cache -->|"命中"| Ready["结果队列<br/>至多 16 项"]
    Cache -->|"未命中或强制刷新"| Extract["按需初始化 STA COM<br/>调用 Shell 提取图标"]
    Extract -->|"成功"| Save["写入 .gdi 文件"]
    Save --> Ready
    Extract -->|"失败"| Ready
    Ready --> Notify["WM_ICON_READY"]
    Notify --> UI["主线程取出结果、更新 IconMap<br/>若还有条目则继续入队"]
```

队列满时工作线程暂停提取，主线程取走结果后继续。滚动会替换过时的普通请求，保留回收站的强制刷新。缓存按实际共享的像素数据计费。空闲 5 秒后只保留可见区及预取范围内的图标，持续隐藏 60 秒后清空缓存、取消待处理任务并丢弃迟到的结果。重新显示时恢复请求。

工作线程空闲 2 秒后调用 `CoFreeUnusedLibrariesEx`。磁盘缓存每写入 16 次检查一次容量，超过 256 项时按修改时间裁剪到 192 项。

### `.gdi` 缓存文件格式与失效策略（`crates/dock-platform-windows/src/icon_cache.rs`）

- **存储目录**：`%LOCALAPPDATA%\Glide-Dock\icon-cache\*.gdi`（`dock_storage::icon_cache_dir()`）。
- **自定义图标与图标包目录**：`%APPDATA%\Glide-Dock\icons\custom\`（内容哈希去重托管单图）与 `%APPDATA%\Glide-Dock\icons\packs\<pack_id>\`（本地导入的文件夹/ZIP 图标包，支持可选 `pack.json` 与云端扩展元数据）；通过 WIC (`IWICImagingFactory`) 原生解码 `.png` / `.ico`（多帧择优）/ `.webp` / `.jpg` / `.jpeg` / `.bmp`，仍直接复用 `.gdi` 磁盘缓存（冷启动命中零 COM / 零 WIC）。
- **文件名键**使用 `("GDIC", version=2, requested_size, [len + lowercase(path)]..., count)` 的 SHA-256 摘要，取前 16 字节编码为 32 位小写十六进制文件名。
- **二进制布局**由 48 字节小端序文件头（`MAGIC="GDIC"`、`version=2`、`requested_size`、`width`、`height`、`flags`、`stamps_hash`、`cached_at_secs`、`rgba_checksum`）和精确长度的预乘 RGBA 像素数据组成，最大边长为 `512 px`。
- **失效校验**：
  - **普通文件**：记录 `file_size + last_write_time`，文件替换或更新立即失效。
  - **目录**：忽略普通子文件增删（避免固定“下载”目录频繁失效），仅监控目录内 `desktop.ini` 的大小与修改时间。
  - **缺失路径**：打标 `"M"`，路径重新出现则立即失效。
  - **图标索引（`icon_location`）**：哈希键含完整 `路径,索引` 串（不同索引天然是不同条目），但 stat 前先剥掉 `,索引` 后缀只对真实容器文件取元数据，否则容器更新后缓存永不失效。
  - **虚拟路径（`shell:*`，含商店应用与 `shell:::{GUID}` 系统项）**：置 `FLAG_VIRTUAL`，采用 **7 天 TTL**（`PACKAGED_TTL_SECS = 7 * 24 * 3600`）定期刷新。提取时同样强制 `SIIGBF_ICONONLY`，避免命名空间项返回黑底缩略图。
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
