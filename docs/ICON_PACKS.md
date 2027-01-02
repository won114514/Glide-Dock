# 图标包

## 换一套图标

1. 打开 **设置 → 外观 → 图标与图标包 → 管理图标**。
2. 在「图标包」页选择「导入 ZIP」或「导入文件夹」。导入完成后，找到对应的包，查看匹配数量，点击「应用」。
3. 切到「应用图标」页，点「未匹配」查看仍使用原图标的项目。可以「从包挑图」，也可以用「更换图标」选择本地图片。

只想切换已安装的包，可以直接用「外观」里的「当前图标包」。选择「程序默认图标」会关闭自动匹配。手动指定的图片仍然生效，要取消它，请在「应用图标 → 自定义」中点击该项的「恢复」。

## 制作本地图标包

最简单的包只需要一个文件夹和几张图片。把两张 PNG 命名为 `vscode.png` 和 `edge.png`，导入文件夹后，Glide-Dock 就能按内置别名为 `Code.exe` 和 `msedge.exe` 匹配图标。

若要保留自己的文件名、区分回收站状态，或指定通用文件夹图标，可以在包根目录放一份 UTF-8 编码的 `pack.json`。下面的例子也保留了按文件名匹配的 `vscode.png`。

```text
paper/
  pack.json
  apps/
    vscode.png
    browser.png
    calc.png
  system/
    bin-empty.png
    bin-full.png
    folder.png
```

```json
{
  "version": 1,
  "id": "paper",
  "name": "纸面",
  "pack_version": "1.0",
  "mapping": {
    "executables": { "msedge": "apps/browser.png" },
    "packaged_apps": { "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App": "apps/calc.png" },
    "names": { "工作浏览器": "apps/browser.png" },
    "system": {
      "recycle_bin_empty": "system/bin-empty.png",
      "recycle_bin_full": "system/bin-full.png"
    },
    "folder_fallback": "system/folder.png"
  }
}
```

直接导入 `paper` 文件夹，或者把它打成 ZIP。ZIP 可以直接以 `pack.json` 和图片目录为根，也可以像示例一样多包一层共同的 `paper/`。清单中所有图片路径都从清单所在目录写起。

- **清单**　`version` 填数字 `1`，图标包自己的版本写在 `pack_version`。建议用小写英文字母、数字、连字符和下划线组成简短的 `id`。可补充 `author`、`description`、`license` 和字符串数组 `tags`。
- **图片**　支持 PNG、ICO、WebP、BMP、JPG 和 JPEG。带透明边缘的图标建议导出为 PNG。每张最大 16 MiB，每包最多 4096 张，图片合计不超过 256 MiB。ZIP 本身最大 256 MiB，清单最大 2 MiB。
- **路径**　用 `/` 分隔，最多三级子目录加文件名，相对路径不超过 260 个 UTF-8 字节。不要使用绝对路径、`..`、符号链接或以点开头的目录。

## 匹配顺序

对每个 Dock 项目，Glide-Dock 按下表从上到下查找。分隔线跳过匹配。

| 顺序 | 查找位置 | 规则 |
| --- | --- | --- |
| 1 | 手动指定 | 优先使用单独选择的本地图片或包内图片。 |
| 2 | 清单 `mapping` | 先查 `system`，再按启动类型查 `executables` 或 `packaged_apps`，最后查显示名 `names`。 |
| 3 | 图片文件名 | 依次尝试系统项名称、程序或应用标识、显示名及内置别名。对于 `launcher.exe` 等通用程序名，还会尝试上一级文件夹名。 |
| 4 | 类型通用图标 | 普通文件夹、文件和网址分别使用 `folder_fallback`、`file_fallback`、`url_fallback`，也可直接放置 `_folder.png`、`_file.png` 和 `_url.png`。 |
| 5 | 默认图标 | 没有命中时保留程序或系统图标。 |

`executables` 写目标文件去掉扩展名后的名称。对快捷方式，请核对 Dock 中保存的目标名称。商店应用的 `packaged_apps` 优先匹配完整应用标识，也会尝试 `!` 之前的包系列名和更短的名称。

`system` 支持 `start_menu`、`this_pc`、`control_panel`、`network`、`recycle_bin`、`recycle_bin_empty`、`recycle_bin_full`。回收站优先使用对应状态的图标，再查通用的 `recycle_bin`。

文件名匹配忽略 ASCII 大小写，先查完整文件名主体，再尝试忽略空白、连字符、下划线和点。同名图片按 PNG、ICO、WebP、BMP、JPG、JPEG 的顺序选择，同格式优先选目录较浅的文件。`preview`、`banner` 和 `thumbnail` 不参与文件名自动匹配。

## 常见问题

**改了源文件，Dock 为什么没变？** 导入时程序会复制图片。点击「打开图标目录」，在 `packs/<包 ID>/` 中修改已安装的副本，回到管理器点击「刷新」。如果当前图标仍未更新，切到「程序默认图标」再重新应用。重复导入同一 ID 会创建带编号的新包，例如 `paper-2`。

**包能导入，清单规则却没生效？** 检查清单是否位于根目录、JSON 是否有效、路径是否对应实际图片。清单缺失或解析失败时，程序可自动生成基础清单，继续按文件名匹配。

**只有某个图标一直不变？** 先看「应用图标」中的来源。若显示「本地文件」或「手动指定」，点击「恢复」让它重新参与自动匹配。若显示「未匹配」，核对目标与显示名，再补一条清单规则。

默认图标目录是 `%APPDATA%\Glide-Dock\icons`。其中 `packs` 存放已安装的图标包，`custom` 存放单独导入的图片。删除图标包会同时清除指向该包的手动选择。
