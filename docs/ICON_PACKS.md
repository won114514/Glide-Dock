# Glide-Dock 图标包制作规范

本文档定义 Glide-Dock（Schema `v6`）本地与未来云端可扩展图标包的目录结构、`pack.json` 清单格式、自动匹配规则、打包与导入安全限制以及视觉一致性设计建议。所有字段名、匹配优先级与体积/深度上限均直接对照仓库源码核实。

**相关源码**：

- 领域模型、校验与三级匹配：`crates/dock-core/src/icon_packs.rs`
- 目录扫描、文件夹与 ZIP 安全导入：`crates/dock-platform-windows/src/icon_packs.rs`
- WIC 图像解码与缩放：`crates/dock-platform-windows/src/icons.rs`
- 渲染适配与等比居中绘制：`crates/dock-render/src/scene.rs`、`app/src/app/render/icons.rs`

---

## 1. 快速开始（最小可用图标包）

Glide-Dock 同时支持**带清单图标包**与**无清单纯图片文件夹 / ZIP**。只要目录内含有受支持的图标图片即可导入使用，文件名匹配常见应用名或别名即可自动生效。

### 推荐目录结构

```text
minimal-rounded/
├── pack.json                  # 可选但强烈推荐：元信息与显式映射规则
├── preview.png                # 可选：包宣传图（不会自动匹配名为 Preview 的应用）
├── apps/                      # 可选子目录分类（路径总段数 ≤ 4）
│   ├── code.png
│   ├── msedge.png
│   ├── chrome.png
│   └── wechat.png
├── system/
│   ├── start_menu.png
│   ├── recycle_bin_empty.png
│   ├── recycle_bin_full.png
│   ├── this_pc.png
│   ├── control_panel.png
│   └── network.png
└── generic/
    ├── folder.png
    ├── file.png
    └── url.png
```

### 最小 `pack.json` 示例

```json
{
  "version": 1,
  "id": "minimal-rounded",
  "name": "Minimal Rounded 极简圆角",
  "author": "Your Name",
  "description": "统一 256×256 正视圆角矩形与柔和光影风格，适配浅色与深色主题。",
  "tags": ["rounded", "minimal", "unified"],
  "pack_version": "1.0.0",
  "license": "CC-BY-4.0",
  "mapping": {
    "executables": {
      "code": "apps/code.png",
      "my-internal-tool": "apps/internal-tool.png"
    },
    "packaged_apps": {
      "microsoft.windowscalculator": "apps/calc.png"
    },
    "names": {
      "自定义工具": "apps/internal-tool.png"
    },
    "system": {
      "start_menu": "system/start_menu.png",
      "recycle_bin_empty": "system/recycle_bin_empty.png",
      "recycle_bin_full": "system/recycle_bin_full.png"
    },
    "folder_fallback": "generic/folder.png",
    "file_fallback": "generic/file.png",
    "url_fallback": "generic/url.png"
  }
}
```

---

## 2. 安装位置与命名规范

### 2.1 存储路径

| 用途 | 路径 | 说明 |
| --- | --- | --- |
| 图标包目录 | `%APPDATA%\Glide-Dock\icons\packs\<pack_id>\` | 每个子目录为一个图标包；可通过 UI 导入或手动复制至此 |
| 单项自定义托管目录 | `%APPDATA%\Glide-Dock\icons\custom\<sha256_16>.<ext>` | 用户单独挑选的图片按内容 SHA-256 前 16 位十六进制去重托管，图标包制作者无需操作 |

### 2.2 标识符（`id` / 目录名）规则

`pack_id` 必须严格满足以下条件：

- 仅允许 **ASCII 小写字母**（`a-z`）、**数字**（`0-9`）、连字符（`-`）与下划线（`_`）。
- 长度：`1` 至 `64` 字节。
- 不能为 `.` 或 `..`，不能以 `.` 开头，不能包含空格、大写字母、中文或其他特殊字符。

> [!IMPORTANT]
> - **手动放入 `packs\` 目录时**：如果子目录名不符合上述规则（例如含空格、大写字母或中文），扫描器会**直接忽略**该图标包；并且加载时会以目录名覆盖清单中的 `id`。
> - **通过 UI 导入时**：若 `pack.json` 缺失或 `id` 无效，导入器会从文件夹名 / ZIP 文件名 / 单层根目录名自动生成安全 ID（仅保留 `a-z`/`0-9`/`_`，空格、`.`、`-` 转为单个 `-`，最长截断至 `48` 字节，纯中文等无 ASCII 字符时会退化为 `pack`）；若 ID 与已安装包冲突，会自动追加 `-2` ~ `-999` 避免覆盖。因此公开发布的图标包应始终在 `pack.json` 中显式填写合法 `id`。

### 2.3 图片相对路径与保留文件名

- **路径分隔符**：`pack.json` 内统一使用正斜杠 `/`（解析时会将 `\` 转换为 `/`，但建议直接写 `/`）。
- **相对路径约束**：
  - 不能为空、不能以 `/` 开头、不能包含 `:` 或控制字符、不能包含 `.` / `..` 路径段；
  - 最大长度 `260` 字节；
  - 最大路径段深度 **`4`**（含文件名在内，即最多 **3 层子目录**，如 `a/b/c/icon.png` 合法，`a/b/c/d/icon.png` 会被忽略）。
- **自动忽略的目录/文件**：所有以 `.` 开头的隐藏文件或目录（如 `.DS_Store`、`.git`）以及 `__MACOSX/` 均会被扫描和导入逻辑跳过。
- **横幅/预览图保留名**：主干名（不含扩展名，不区分大小写）为 `preview`、`banner`、`thumbnail` 的图片**不会参与普通应用的自动匹配**，且在图标管理器的 `2×2` 卡片缩略图预览中会被优先跳过（仅当包内没有其他图片时才用作卡片预览）。

---

## 3. 支持格式与图像处理规则

### 3.1 扩展名与同名优选顺序

Glide-Dock 通过 Windows Imaging Component（WIC）原生解码以下 **6 种**图像格式；当同一主干名存在多个文件时，按下列优先级择优（编号越小越优先）：

| 优先级 | 扩展名 | 推荐度 | 说明 |
| --- | --- | --- | --- |
| 1 | `.png` | **首选** | 无损透明通道，兼容所有 Windows 10/11 环境与 WIC 管线 |
| 2 | `.ico` | 推荐 | 多帧 `.ico` 会检查全部帧并挑选 `≥ 目标尺寸` 的最清晰帧（全小于目标时取最大帧）；异常旧格式自动回退 Shell 解码 |
| 3 | `.webp` | 可选 | 体积小、支持透明通道，需系统具备 WIC WebP 解码器（Windows 10/11 默认支持常见版本） |
| 4 | `.bmp` | 不推荐 | 体积较大，通常不适合分发图标包 |
| 5 | `.jpg` / `.jpeg` | 不推荐 | **不支持透明通道**，仅适用于自带完整圆角/方形底色场景的特殊包（透明背景需求请勿使用） |

> [!NOTE]
> - 图标包内**不支持 `.svg`、`.gif`、`.avif`、`.icns`、`.exe`、`.dll`**，扫描和导入时非上述 6 种扩展名的文件会被忽略（单独为某个 Dock 项挑选自定义图标时额外支持从 `.exe`/`.dll` 提取 `256 px` PNG）。
> - 若两个文件主干名与扩展名优先级相同，优先**目录层级更浅**的文件；层级仍相同时按相对路径字典序靠前者优先。

### 3.2 解码与体积限制

| 限制项 | 上限 | 触发行为 |
| --- | --- | --- |
| 单个图片文件大小 | `16 MiB` | 拒绝导入该包（或解码失败） |
| 单帧图片宽高 | `8192 × 8192 px` | 解码拒绝 |
| 单个图标包图片数量 | `4096` 个 | 导入拒绝（手动放入目录时超出部分停止扫描） |
| 图标包总体积（ZIP 文件本身及解压后图片总大小） | `256 MiB` | 导入拒绝 |
| `pack.json` 文件大小 | `2 MiB` | 导入拒绝（超过则退回默认合成清单） |
| 运行时最大提取边长 | `512 px` | 超出目标尺寸时使用 WIC `HighQualityCubic` 等比缩小 |

---

## 4. `pack.json` 清单规范

`pack.json` 必须位于图标包根目录（ZIP 导入时允许整体包在一层共同顶层目录内，例如 `MyPack/pack.json` 会自动剥离 `MyPack/`），编码为 **UTF-8**（建议无 BOM）。

### 4.1 顶层字段

| 字段 | 类型 | 必填 | 默认值 | 校验与说明 |
| --- | --- | --- | --- | --- |
| `version` | `u32` | 推荐 | `1` | 清单 Schema 版本；仅接受 `0` 或 `1`（归一化为 `1`），其余值拒绝 |
| `id` | `string` | 推荐 | 由目录/文件名生成 | 合法 `pack_id`（`a-z` / `0-9` / `-` / `_`，1~64 字节） |
| `name` | `string` | 推荐 | 同 `id` | 面向用户展示的图标包名称（支持中文与空格） |
| `author` | `string` | 可选 | `""` | 作者署名 |
| `description` | `string` | 可选 | `""` | 风格简介与适用说明 |
| `tags` | `string[]` | 可选 | `[]` | 风格标签，如 `["rounded", "dark", "minimal"]`；每项去除首尾空白后须非空且 `≤ 32` 字节，超限项会被丢弃 |
| `pack_version` | `string` | 可选 | `""` | 图标包自身版本（如 `"1.2.0"`），仅供展示与维护 |
| `license` | `string` | 可选 | `"本地导入"` | 许可协议摘要（如 `"CC-BY-4.0"`、`"MIT"`、`"仅限个人使用"`） |
| `source` | `string` | 预留 | `"local"` | 来源渠道：`"local"` 或 `"cloud"`；本地导入时强制写为 `"local"` |
| `archive` | `string` | 预留 | `""` | 供未来云端目录使用；若非空，必须以 `.zip` 结尾（不区分大小写）且不含 `/`、`\`、`..` |
| `archive_bytes` | `u64` | 预留 | `0` | 供未来云端目录使用的归档字节数 |
| `sha256` | `string` | 预留 | `""` | 供未来云端目录使用；若非空，必须为 64 位十六进制 SHA-256 摘要（归一化为小写） |
| `mapping` | `object` | 可选 | `{}` | 显式匹配规则表，详见 §4.2 |

> [!WARNING]
> 若 `pack.json` 存在 JSON 语法错误、`version > 1`、`sha256` 格式错误、`archive` 非法或非空 `id` 不合法，整个 `pack.json` 会被判定无效并**静默退回合成的默认清单**（仅使用目录/压缩包名与自动文件名匹配）。制作完成后务必用 JSON 校验器检查，并在图标管理器中确认名称、作者与匹配数符合预期。

### 4.2 `mapping` 显式映射字段

`mapping` 内所有键在归一化时都会执行 `trim().to_ascii_lowercase()`，所有值必须是通过 §2.3 校验的包内相对图片路径（无效条目会被静默丢弃）：

| 字段 | 类型 | 键（Key）格式说明 | 示例 |
| --- | --- | --- | --- |
| `executables` | `map<string, string>` | 可执行文件主干名，**不含 `.exe`**，小写 | `"code": "apps/vscode.png"` |
| `packaged_apps` | `map<string, string>` | 商店应用 AUMID（可选剥离 `shell:AppsFolder\` 前缀），支持以下任一粒度：完整 AUMID、`!` 前包名、`_` 前族名、最后一个 `.` 后尾名、去除 `windows` 前缀的尾名 | `"microsoft.windowscalculator": "apps/calc.png"` |
| `names` | `map<string, string>` | Dock 条目的 `display_name`（ASCII 小写） | `"网易云音乐": "apps/music.png"` |
| `system` | `map<string, string>` | 系统内置键，见 §5.2 | `"recycle_bin_full": "system/bin-full.png"` |
| `folder_fallback` | `string?` | 普通文件夹未命中精确规则时的兜底图标 | `"generic/folder.png"` |
| `file_fallback` | `string?` | 普通文件未命中精确规则时的兜底图标 | `"generic/file.png"` |
| `url_fallback` | `string?` | `http://` / `https://` 快捷方式未命中时的兜底图标 | `"generic/url.png"` |

### 4.3 预留云端目录清单格式（`CloudIconPackCatalog`）

供后续云端图标包仓库对接使用，当前版本仅定义并校验该 Schema，尚未启用在线拉取：

```json
{
  "version": 1,
  "tag": "v1.0.0",
  "generated_at": "2026-12-26T00:00:00Z",
  "packs": [
    {
      "version": 1,
      "id": "example-pack",
      "name": "Example Pack",
      "author": "Author",
      "description": "Uniform rounded icons",
      "tags": ["rounded"],
      "pack_version": "1.0.0",
      "license": "CC-BY-4.0",
      "source": "cloud",
      "archive": "example-pack-1.0.0.zip",
      "archive_bytes": 1048576,
      "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
      "mapping": {}
    }
  ]
}
```

---

## 5. 图标解析优先级与自动匹配规则

### 5.1 全局渲染优先级

```mermaid
flowchart TD
    Start["Dock 项目图标解析"] --> P0{"P0: 存在 manual custom_icon?\n(本地托管单图 或 包内自选)"}
    P0 -- 是 --> UseManual["使用手动指定图标"]
    P0 -- 否 --> P1{"P1: 已激活图标包且 match_item() 命中?"}
    P1 -- 是 --> UsePack["使用图标包自动匹配图标"]
    P1 -- 否 --> P2["P2: 回退程序原生/系统图标\n(若已激活图标包则标为「未匹配」)"]
```

- **Step A — `pack.json` 显式映射**（最优先）：
  1. 系统项：`system`（回收站先查 `recycle_bin_full` / `recycle_bin_empty`，未命中再查 `recycle_bin`）；
  2. 商店应用（`PackagedApp`）：`packaged_apps`（依次尝试完整 AUMID → `!` 前 → `_` 前 → 末段 `.` 后 → 去除 `windows` 前缀）；
  3. 常规应用/快捷方式（`Exe` / `Shortcut`）：`executables`（主干名不含 `.exe`）；
  4. 所有项：`names`（匹配 `display_name`）。
- **Step B — 文件名 + 内置别名自动匹配**：
  1. 匹配时先查精确小写主干名，未命中再查**紧凑键**（去除所有空白、`-`、`_`、`.` 后转小写，因此 `VS-Code.png`、`vs_code.png`、`vscode.png` 等价）。
  2. 依次尝试：系统内置 Token → EXE 主干名（或 `PackagedApp` 各级 key）+ 内置别名组 → `display_name` + 内置别名组。
  3. 对于通用可执行文件名（`app`、`launcher`、`client`、`main`、`update`、`run`、`bin`、`start`、`game`），额外取其**父目录名**走别名匹配（例如 `C:\Edge\launcher.exe` 会命中 `edge.png`）。
- **Step C — 按类型兜底**：
  1. 普通文件夹（非系统项）：`mapping.folder_fallback` → 文件名 `_folder`、`folder`、`文件夹`；
  2. URL 快捷方式：`mapping.url_fallback` → 文件名 `_url`、`_link`、`url`、`globe`、`web`；
  3. 普通文件：`mapping.file_fallback` → 文件名 `_file`、`file`、`document`、`文件`。

> [!NOTE]
> 分隔符（`Separator`）不参与图标匹配；开始菜单小组件（`Widget` / `start_menu`）会正常参与图标包匹配，命中时渲染包内图标，未命中时回退至内置矢量图标。

### 5.2 系统项映射键与自动识别文件名

| 系统项 | 识别依据 | `mapping.system` 键 | 自动匹配文件名（任一，不含扩展名） |
| --- | --- | --- | --- |
| 开始菜单 | `Widget` 且 `target_path == "start_menu"` | `start_menu` | `_start_menu`, `start_menu`, `startmenu`, `windows`, `start`, `开始菜单` |
| 回收站（空） | 回收站 Shell GUID 且空 | `recycle_bin_empty`（回退 `recycle_bin`） | `_recycle_bin_empty`, `_recycle_empty`, `recycle_bin_empty`, `trash_empty`, `empty_trash`, `bin_empty`, `_recycle_bin`, `recycle_bin`, `recyclebin`, `trash`, `回收站` |
| 回收站（满） | 回收站 Shell GUID 且非空 | `recycle_bin_full`（回退 `recycle_bin`） | `_recycle_bin_full`, `_recycle_full`, `recycle_bin_full`, `trash_full`, `full_trash`, `bin_full`, `_recycle_bin`, `recycle_bin`, `recyclebin`, `trash`, `回收站` |
| 回收站（未知态） | 回收站 Shell GUID 且未取得计数 | `recycle_bin` | `_recycle_bin`, `recycle_bin`, `recyclebin`, `recycle_bin_empty`, `trash`, `trash_empty`, `回收站` |
| 此电脑 | `{20D04FE0-3AEA-1069-A2D8-08002B30309D}` | `this_pc` | `_this_pc`, `this_pc`, `thispc`, `computer`, `my_computer`, `pc`, `此电脑` |
| 控制面板 | `{26EE0668-A00A-44D7-9371-BEB064C98683}` 或 `{5399E694-6CE5-4D6C-8FCE-1D8870FDCBA0}` | `control_panel` | `_control_panel`, `control_panel`, `controlpanel`, `settings`, `控制面板` |
| 网络 | `{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}` | `network` | `_network`, `network`, `网络` |

### 5.3 内置常见应用别名表

当包内未在 `pack.json` 中显式配置时，只要文件名使用下表**任意一个名称**（含紧凑写法）即可自动命中对应 Windows 应用：

| 分类 | 标准键（主干名） | 等价别名 |
| --- | --- | --- |
| **系统工具** | `explorer` | `fileexplorer`, `file explorer`, `finder`, `文件资源管理器` |
| | `windowsterminal` | `wt`, `terminal`, `windows terminal`, `终端` |
| | `powershell` | `pwsh`, `windows powershell` |
| | `cmd` | `commandprompt`, `command prompt`, `命令提示符` |
| | `notepad` | `记事本` |
| | `calc` | `calculator`, `windowscalculator`, `计算器` |
| | `mspaint` | `paint`, `画图` |
| | `snippingtool` | `screensketch`, `screenshot`, `截图工具` |
| | `mstsc` | `remotedesktop`, `远程桌面` |
| | `taskmgr` | `taskmanager`, `任务管理器` |
| | `regedit` | `registryeditor`, `注册表编辑器` |
| | `7zfm` | `7zip`, `7-zip` |
| | `everything` | — |
| **浏览器** | `msedge` | `edge`, `microsoftedge`, `microsoft edge`, `edge浏览器` |
| | `chrome` | `googlechrome`, `google chrome`, `谷歌浏览器` |
| | `firefox` | `mozillafirefox`, `火狐浏览器` |
| **开发工具** | `code` | `vscode`, `visualstudiocode`, `visual studio code`, `vs code` |
| | `devenv` | `visualstudio`, `visual studio` |
| | `idea64` | `idea`, `intellij`, `intellijidea` |
| | `pycharm64` | `pycharm` |
| | `clion64` | `clion` |
| | `rustrover64` | `rustrover` |
| | `webstorm64` | `webstorm` |
| | `goland64` | `goland` |
| | `rider64` | `rider` |
| | `cursor` / `trae` / `zed` | — |
| | `postman` | — |
| | `docker desktop` | `docker`, `dockerdesktop` |
| | `git-bash` | `gitbash`, `git`, `mintty` |
| | `notepad++` | `notepadplusplus`, `npp` |
| **通讯与办公** | `wechat` | `weixin`, `微信` |
| | `qq` | `tencentqq`, `tim` |
| | `discord` | `discordcanary`, `discordptb` |
| | `telegram` | `tg`, `telegramdesktop` |
| | `dingtalk` | `钉钉` |
| | `feishu` | `lark`, `飞书` |
| | `slack` | — |
| | `zoom` | `zoomus` |
| | `teams` | `msteams`, `microsoftteams` |
| | `winword` | `word`, `microsoftword` |
| | `excel` | `microsoftexcel` |
| | `powerpnt` | `powerpoint`, `ppt`, `microsoftpowerpoint` |
| | `outlook` | `olk`, `microsoftoutlook` |
| | `onenote` | `microsoftonenote` |
| | `wps` | `wpsoffice` |
| | `notion` / `obsidian` | — |
| **创意与影音** | `blender` / `figma` | — |
| | `photoshop` | `ps`, `adobephotoshop` |
| | `illustrator` | `ai`, `adobeillustrator` |
| | `afterfx` | `ae`, `aftereffects`, `adobeaftereffects` |
| | `premiere` | `pr`, `adobepremierepro` |
| | `obs64` | `obs`, `obsstudio`, `obs studio` |
| | `spotify` | `音乐` |
| | `vlc` | `vlcmediaplayer` |
| | `potplayermini64` | `potplayer`, `potplayermini` |
| | `cloudmusic` | `neteasecloudmusic`, `netease`, `网易云音乐` |
| | `qqmusic` | `qq音乐` |
| | `bilibili` | `哔哩哔哩` |
| **游戏与网络** | `steam` | `steamwebhelper` |
| | `clash-verge` | `clashverge`, `clash`, `clashvergerev` |

> [!TIP]
> 在「图标管理器 → Dock 应用图标 → 从包挑图」弹窗中，搜索框会按相对路径进行**不区分大小写的子串匹配**。给图标取清晰、语义化的文件名（如 `apps/vscode.png`、`games/steam.png`）也能极大提升用户手动挑选效率。

---

## 6. 视觉一致性设计建议

以下是面向美观度与 Glide-Dock 渲染特性的**推荐设计规范**（非硬性校验限制）：

### 6.1 画布尺寸与比例

- **画布比例**：严格 **`1:1` 正方形**。Glide-Dock 渲染时会按 `min(rect.width / w, rect.height / h)` 等比居中缩放（不会裁切或拉伸），非正方形画布会导致视觉尺寸明显偏小。
- **推荐分辨率**：
  - **PNG / WebP 推荐 `256×256 px`**（或 `512×512 px` 供高 DPI 放大预览，但单包总体积需控制在合理范围内；Glide-Dock 运行时请求档位为 `64 / 96 / 128 / 160 / 192 / 256 px`，最大悬停放大 `3.5×`，因此 `256 px` 对常见 Dock 尺寸与悬停放大均足够锐利）。
  - **ICO**：如提供多帧 `.ico`，建议包含 `16 / 32 / 48 / 64 / 128 / 256 px` 帧并采用 PNG 压缩格式。
- **色彩空间**：sRGB，8 位 RGBA（保留完整透明通道）。

### 6.2 安全边距与视觉网格（Optical Grid）

在 Dock 中，不同形状（方形、圆形、异形）如果都铺满画布边缘，视觉重量会极不协调。建议统一采用 **1024px 基准参考网格**（等比导出为 `256px`）：

| 元素 | 1024px 网格参考值 | 导出 256px 对应值 | 说明 |
| --- | --- | --- | --- |
| 透明安全边距（四周） | `100 px`（≈ 9.8%） | `25 px` | 为悬停倾斜、圆角抗锯齿与阴影留出呼吸空间 |
| 主体圆角矩形（Squircle） | `824 × 824 px` | `206 × 206 px` | 圆角半径约 `185 px`（导出约 `46 px`，约占边长 22%） |
| 圆形主体等效直径 | `~900 px` | `~225 px` | 比同边长方形略大约 8%~10% 以平衡视觉面积 |
| 内层图形安全区 | `620 × 620 px` | `155 × 155 px` | 防止内部 logo 过于贴边或显得拥挤 |

### 6.3 风格统一检查项

- **统一视角**：整套图标统一使用正视（推荐）或统一等轴测角度，避免混用 45° 斜侧与正视。
- **统一轮廓**：推荐统一圆角矩形底座（Squircle）或统一纯剪影；若使用纯剪影，需按视觉重心微调各图标边距。
- **统一光影与投影**：保持同一光源方向（建议正上方或左上 15°）；如烘焙外阴影，务必确保阴影落在画布内不被裁切。
- **双主题对比度**：分别在**浅色毛玻璃**（`#f5f7fa`）与**深色毛玻璃**（`#14171d`）背景上预览，避免纯白图标在浅色背景隐身或纯黑图标在深色背景消失；建议为极深/极浅主体添加柔和底座或微妙高光描边。
- **回收站双态辨识度**：`recycle_bin_empty.png` 与 `recycle_bin_full.png` 需保持同构轮廓，仅在内容物/颜色上作清晰区分。

---

## 7. ZIP 打包与安全校验规则

通过「导入 .zip 图标包」导入时，Glide-Dock 会执行严格安全校验：

- **自动剥离单层根目录**：压缩包内允许直接平铺（`pack.json`、`apps/...`）或统一包裹在一个顶层目录内（`my-pack/pack.json`、`my-pack/apps/...`），两种结构均可正确识别。
- **禁止符号链接**：若 ZIP 条目包含 POSIX symlink 模式位（`0o120000`），整包直接拒绝导入。
- **禁止路径穿越**：包含 `..`、绝对路径或驱动器前缀的条目会被 `enclosed_name()` 拦截并直接拒绝导入。
- **自动过滤垃圾条目**：`__MACOSX/` 目录与任意 `.` 开头隐藏文件会被自动忽略，非支持扩展名的说明文件（如 `README.md`、`LICENSE`）不会报错但也不会被拷贝进安装目录。
- **原子提交**：解压先写入临时目录 `.import-<pid>-<seq>`，全部通过后才原子重命名至 `packs/<pack_id>`，中途失败自动清理，不会留下半成品。

---

## 8. 发布前自检清单

- [ ] `pack.json` 为合法 UTF-8 JSON，通过 `jq` / JSON 校验器检查，且无语法错误。
- [ ] `id` 仅含 `a-z`、`0-9`、`-`、`_`，长度 `1..=64`，与发布目录名一致。
- [ ] `version` 为 `1`，已填写 `name`、`author`、`description`、`pack_version`、`license`。
- [ ] 所有图片为 `1:1` 正方形 sRGB RGBA PNG（推荐 `256×256`），四周预留约 9%~10% 透明安全边距。
- [ ] 所有相对路径使用 `/` 分隔，深度 `≤ 4` 段（最多 3 层子目录），无 `..` 或绝对路径。
- [ ] 单图 `≤ 16 MiB`、宽高 `≤ 8192 px`，总文件数 `≤ 4096`，解压总大小 `≤ 256 MiB`。
- [ ] 宣传图命名为 `preview.png` / `banner.png` / `thumbnail.png`，确保不会误匹配应用。
- [ ] `mapping.executables` 的键均**不包含 `.exe`**，且映射值指向包内真实存在的文件。
- [ ] 建议至少覆盖：`start_menu`、`recycle_bin_empty`、`recycle_bin_full`、`folder_fallback`、`file_fallback` 及常用浏览器/终端/编辑器。
- [ ] 已在 Glide-Dock「图标与图标包管理器」中实际导入测试，核对：
  - `2×2` 预览缩略图显示正常；
  - 匹配率（`匹配 X/Y 项`）符合预期；
  - 深色与浅色 Dock 背景下均清晰协调、无白边或裁切；
  - 「从包挑图」搜索框可以准确检索到图标。
