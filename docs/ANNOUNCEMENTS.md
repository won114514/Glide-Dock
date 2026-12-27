# Glide-Dock 官方公告系统运维指南

Glide-Dock 采用**零后端、零遥测、双端共享**的纯静态公告系统：

- **唯一数据源**：`announcements/announcements.json`（Schema v1，硬上限 `256 KiB` / `100` 条）
- **桌面端分发**：`glide-dock.exe` 通过 WinHTTP 白名单双源竞速只读拉取（`cnb.cool/.../-/git/raw/main/announcements/announcements.json` 与 `raw.githubusercontent.com/.../main/announcements/announcements.json`），本地状态与已读记录保存于 `%LOCALAPPDATA%\Glide-Dock\announcements-state.json`
- **官网分发**：`Glide-dock-homepage/scripts/sync-content.mjs` 将主仓库公告同步为构建期 `src/content/generated/announcements.json` 与静态文件 `public/announcements.json`（部署至 `/announcements.json`）

## CLI 常用命令

```powershell
# 校验公告格式、时间区间、SemVer 区间、URL 白名单与体积上限
node scripts/announcements.mjs validate

# 查看公告列表（默认全部，可加 --active 仅看当前生效）
node scripts/announcements.mjs list
node scripts/announcements.mjs list --active

# 交互式向导创建公告
node scripts/announcements.mjs new

# 非交互参数创建定向弹窗公告
node scripts/announcements.mjs new `
  --id 2026-12-update-notice `
  --title "新版本重要修复提醒" `
  --summary "修复部分设备缩放异常，建议及时更新。" `
  --body "本次更新包含：\n- 优化缩放布局计算\n- 修复已知兼容性问题" `
  --level warning `
  --category release `
  --pinned `
  --popup `
  --starts-at 2026-12-27T08:00:00Z `
  --expires-at 2027-01-31T16:00:00Z `
  --min-version 0.6.0 `
  --max-version 0.6.9 `
  --surfaces desktop,web `
  --channels installer,portable `
  --action-label "检查更新" `
  --action-app open_update `
  --action-web-path /download `
  --action-url https://github.com/won114514/Glide-Dock/releases

# 软下线（设为当前时间过期，官网归档仍可查）
node scripts/announcements.mjs expire <id>

# 紧急撤回（双端立即隐藏）
node scripts/announcements.mjs revoke <id>

# 同步到官网仓库并验证
node scripts/announcements.mjs sync-homepage

# 发布（仅提交并推送 announcements/announcements.json，保护工作区其他改动）
node scripts/announcements.mjs publish --dry-run
node scripts/announcements.mjs publish --push-cnb --sync-homepage --message "chore(announcements): publish <id>"
```

## 安全与合规边界

- `action.url` 仅允许 `https://github.com/won114514/...`、`https://cnb.cool/won114514/...` 以及官方 Microsoft Store PDP URI。
- `microsoft store` 渠道在桌面端自动过滤 direct `.exe` / `/releases/download/` 链接，避免违反商店分发约定。
- `publish` 拒绝在存在无关已暂存文件时提交，且绝不向终端日志输出 `CNB_TOKEN`。
- 推送 `main` 后，若仅替换官网静态部署的 `dist/announcements.json`，官网访问者会在下一次静默刷新时即时看到最新公告。
