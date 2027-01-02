# 公告编写与验证

公告源文件是 `announcements/announcements.json`。桌面端从 CNB 和 GitHub 的 `main` 分支读取它。新公告无需给应用打版本标签。

## 先在本地预览

从仓库根目录运行以下命令。示例把草稿写入 `target`，不会改动正式公告。重复创建时换一个唯一的 ID。

```powershell
node scripts/announcements.mjs new --file target/notice-draft.json --id glass-help --title "调整实时折射" --summary "在外观中调整液态玻璃。" --body "打开设置，进入外观，选择液态玻璃。" --surfaces desktop --action-label "打开设置" --action-app open_settings
node scripts/announcements.mjs validate --file target/notice-draft.json
node scripts/announcements.mjs list --file target/notice-draft.json --active
```

确认内容后，从创建命令中去掉 `--file target/notice-draft.json`，即可写入正式文件。长正文可用 `--body-file` 指向 UTF-8 文本。对于纯中文标题，显式指定 `--id` 可以避免自动编号在同一小时内重复。

## 文件格式

```json
{
  "schema_version": 1,
  "updated_at": "2027-01-02T06:00:00Z",
  "announcements": [
    {
      "id": "glass-help",
      "title": "调整实时折射",
      "summary": "在外观中调整液态玻璃。",
      "body": "打开设置，进入外观，选择液态玻璃。",
      "level": "info",
      "category": "general",
      "pinned": false,
      "popup": false,
      "revoked": false,
      "published_at": "2027-01-02T06:00:00Z",
      "starts_at": null,
      "expires_at": null,
      "target": {
        "surfaces": ["desktop"],
        "channels": ["installer", "portable", "store"],
        "min_version": null,
        "max_version": null
      },
      "action": {
        "label": "打开设置",
        "app_action": "open_settings"
      }
    }
  ]
}
```

每个文件最多 100 条，桌面端接收上限为 256 KiB。命令行校验按紧凑 JSON 计算大小，接近上限时也检查格式化后文件的实际字节数。

| 字段 | 编写规则 |
| --- | --- |
| `id` | 全文件唯一，2 至 64 个字符。首位用小写字母或数字，其余可加 `_` 和 `-`。 |
| `title`、`summary`、`body` | 标题和摘要必填，上限分别为 120、240 个字符。正文允许空字符串，上限 8000 个字符。桌面端以纯文本显示，操作链接放到按钮中。 |
| `level`、`category` | 级别可选 `info`、`warning`、`critical`。分类可选 `general`、`release`、`maintenance`、`security`、`community`。 |
| `pinned`、`popup`、`revoked` | 分别控制置顶、弹窗资格和撤回。列表依次按置顶、严重程度、发布时间从新到旧排列。 |
| 时间 | 使用带时区的 RFC 3339。定时上线填 `starts_at`，到达 `expires_at` 时停止显示。起始时间必须早于结束时间。 |
| `target` | `surfaces` 可选 `desktop`、`web`。桌面端还可按 `installer`、`portable`、`store` 和版本范围筛选。版本上下限都包含边界。命令行多选值用逗号分隔。 |
| `action` | 无按钮填 `null`。有按钮时提供最多 40 个字符的 `label`，并至少指定下列一个目标。 |

- `app_action` 支持 `open_settings`、`open_update` 和 `open_fonts`。
- `web_path` 使用单个斜杠开头的站内路径，最多 256 个字符。
- `url` 可指向 GitHub 或 CNB 的 `won114514` 命名空间下的 HTTPS 页面，或脚本内指定的 Store 产品地址。Store 版会拦截直接下载安装程序的链接。

## 验证与发布

```powershell
node scripts/announcements.mjs list --active
pwsh -File scripts/test.ps1 -Stage Scripts
node scripts/announcements.mjs publish --dry-run
git diff -- announcements/announcements.json
git diff --cached --name-only
```

`list --active` 检查时间和撤回状态。若某台设备看不到公告，继续核对目标端、渠道、版本和本机时间。脚本测试包含正式文件校验、公告逻辑和发布工具的测试。

**正式发布会推送当前 HEAD。** 先检查待推送的提交和目标分支。运行 `node scripts/announcements.mjs publish` 时，工具拒绝暂存区中无关的文件，有公告改动时单独提交该文件，随后推送到 `origin/main`。即使没有新公告提交，也会执行推送。可通过 `--branch` 指定目标分支。附加 `--push-cnb` 会在推送 origin 后尝试推送 CNB，需提前配置 `CNB_TOKEN`。

普通下线使用 `node scripts/announcements.mjs expire glass-help`，紧急撤回使用 `node scripts/announcements.mjs revoke glass-help`。将示例 ID 换成正式 ID。这两个命令直接修改正式文件，之后仍需验证并发布。需要同步官网时，`node scripts/announcements.mjs sync-homepage` 会在相邻的 `Glide-dock-homepage` 仓库执行内容同步脚本，可用 `--homepage-dir` 指定目录。
