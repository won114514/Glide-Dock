# GitHub 与 CNB 双平台发布流程

Glide-Dock 以 GitHub（`won114514/Glide-Dock`）为主构建仓库，以 CNB（`https://cnb.cool/won114514/Glide-Dock`）为国内镜像加速源。GitHub Actions 执行一次 Windows 原生离线安装包构建（产出 `Glide-Dock-v<version>-Setup.exe` 及其 `.sha256`，共 2 个 Release 附件），随后并行发布 GitHub Release 与 CNB Release，确保两端分发**字节级一致**的安装包与校验文件。固定命名的在线引导安装器 `Glide-Dock-WebSetup.exe`（及其 `.sha256`）随官方网站仓库 `Glide-dock-homepage/public/` 作为静态文件直接分发，**不再包含在 Release 附件中**。可选字体资源已拆分为独立双平台仓库 `won114514/fonts` 单独维护与发布。

---

## 1. CI/CD 流水线架构

```mermaid
flowchart LR
    Trigger["触发: push (main / v*) / PR / workflow_dispatch"] --> TestScripts["1. test-scripts (ubuntu-latest · Node 24)\nnode --test 发布脚本单测 (26 项)"]
    Trigger --> RustCheck["2. rust-checks (windows-latest)\nfmt / clippy (含 store) / test (RUST_TEST_THREADS=1)"]
    Trigger --> MSRV["3. msrv (windows-latest · Rust 1.95)\ncargo check --locked --workspace --all-targets"]
    Trigger --> Audit["4. audit (ubuntu-latest)\ncargo audit"]
    Trigger --> Release["5. release (windows-latest · main / v* / dispatch)\n校验 Cargo.toml 版本 == tag\nbuild-installer.ps1\n离线包体积/SHA-256/完整性门禁 → glide-dock-installer"]

    RustCheck -->|"仅 refs/tags/v*"| PubGH["6. publish-github (ubuntu-latest)\nsoftprops/action-gh-release@v3\n正文: docs/releases/vX.Y.Z.md"]
    TestScripts -->|"仅 refs/tags/v*"| PubGH
    MSRV -->|"仅 refs/tags/v*"| PubGH
    Audit -->|"仅 refs/tags/v*"| PubGH
    Release -->|"仅 refs/tags/v*"| PubGH

    RustCheck -->|"仅 refs/tags/v*"| PubCNB["7. publish-cnb (ubuntu-latest)\nscripts/publish-cnb.mjs --publication release\n同步 main + tag → 创建草稿 → 校验上传 → 公开"]
    TestScripts -->|"仅 refs/tags/v*"| PubCNB
    MSRV -->|"仅 refs/tags/v*"| PubCNB
    Audit -->|"仅 refs/tags/v*"| PubCNB
    Release -->|"仅 refs/tags/v*"| PubCNB

    Manual["应急手动触发\n.github/workflows/publish-cnb.yml\n(Republish CNB version files)"] -.->|"不重编译 · 校验 GitHub Release 摘要"| Mirror["scripts/mirror-github-release.mjs\n--publication auto (Release 或提交附件)"]
```

- **全并行无前端阻塞**：已移除 `installer/ui` 与 `legacy` Tauri，`rust-checks`、`msrv`、`test-scripts`、`audit` 与 `release` 从触发起全部并行运行，无需构建 Node 前端或下载 Playwright 浏览器。
- **`.cnb.yml` 职责隔离**：CNB 侧仅在 `main` 普通 push 时使用 `node:24-bookworm` 运行 `publish-cnb.test.mjs` 与 `mirror-github-release.test.mjs` 测试，不再通过 `tag_push` 重复发版。

---

## 2. 一次性仓库配置

在 GitHub 仓库的 Actions 配置中设置以下凭证与变量：

| 类型 | 名称 | 说明 |
| --- | --- | --- |
| Secret | `CNB_TOKEN` | 具备目标仓库 `repo-code:rw` 与 `repo-release:rw` 权限的 CNB 访问令牌 |
| Variable | `CNB_REPOSITORY` | CNB 仓库路径，默认 `won114514/Glide-Dock` |

### 令牌与传输安全约束

- CNB Git HTTPS 用户名为 `cnb`；`CNB_TOKEN` 与 `GITHUB_TOKEN` 仅通过环境变量传递，严禁出现在 Git 远端 URL、源码或命令行参数中。
- 对象存储上传使用预签名 PUT URL，脚本严格确保**不向预签名或公开下载域名透传任何 Bearer 令牌**，并在确认上传前校验确认 URL 的 origin 与路径。
- 常规发版任务 `publish-cnb` 显式传入 `--publication release`：权限不足或上传失败直接报错并保留草稿，绝不静默降级为提交附件。

官方参考：[CNB Git 访问](https://docs.cnb.cool/zh/guide/git-access.html)、[CNB 访问令牌](https://docs.cnb.cool/zh/guide/access-token.html)、[CNB OpenAPI](https://docs.cnb.cool/zh/develops/openapi.html)（接口依据 `https://api.cnb.cool/swagger.json`）。

---

## 3. 发布新版本操作步骤

1. **同步版本号**：
   - 更新工作区根目录 `Cargo.toml` 中 `[workspace.package].version`（当前 `0.6.8`）；
   - 确认 `Cargo.lock` 与工作区版本一致。
2. **编写发布说明**：
   - 新增 `docs/releases/v<version>.md`（例如 `docs/releases/v0.6.8.md`），作为 GitHub Release 与 CNB Release 的正式发布正文。
3. **本地提测检查**：执行 [代码开发规范 §8.2](CODING_STANDARDS.md#82-提交与合并前必过清单) 的全部检查命令。
4. **提交并原子推送分支与附注标签**：

   ```powershell
   git tag -a v0.6.8 -m "Release v0.6.8"
   git push --atomic origin main v0.6.8
   ```

5. **核对 CI 流水线结果**：
   - `release` 任务会校验 `v<Cargo.toml version> == GITHUB_REF_NAME`；
   - `publish-github` 与 `publish-cnb` 在 `rust-checks`、`test-scripts`、`release`、`msrv`、`audit` 全部通过后并行发布，上传同一组 2 个离线安装包文件：`Glide-Dock-v<version>-Setup.exe` 与 `Glide-Dock-v<version>-Setup.exe.sha256`（`Glide-Dock-WebSetup.exe` 随官网静态文件单独分发）。

---

## 4. 构建产物、完整性标签与独立字体仓库

### 4.1 原生离线安装包、校验门禁与官网引导器

CI 的 `release` 任务调用 `scripts/build-installer.ps1`，依次完成：

1. 编译 Release 版主程序 `glide-dock`（因 `app/` 存在 `catch_unwind` 边界而保留 `[profile.release]`，不切换至 `panic = "abort"`）；
2. 在专用 `[profile.installer]`（`inherits = "release"`、`opt-level = "z"`、`lto = "thin"`、`codegen-units = 4`、`panic = "abort"`）下**合并一次**编译 `glide-settings` 与 `glide-uninstall`，减少重复图解析与链接耗时；
3. 调用 `scripts/package.ps1 -SkipBuild -SettingsExe <target\installer\glide-settings.exe>` 组装载荷包 `Glide-Dock-v<version>-payload.zip`（仅打包运行必需的 `assets\brand\03-Windows-ICO\Glide-Dock-FullColor.ico`，不包含可选云端字体目录）；
4. 将 `glide-uninstall.exe` 预压缩为单条目 `glide-uninstall-embedded.zip`，传入 `GLIDE_DOCK_PAYLOAD_ZIP` 与 `GLIDE_DOCK_UNINSTALL_EXE` 编译嵌入 `pub static` 载荷与卸载器的原生 `glide-setup`，输出 `Glide-Dock-v<version>-Setup.exe`；
5. 使用 `icacls` 设置并通过 Win32 `GetNamedSecurityInfoW` 验证产物具备 **Medium 完整性标签（`S-1-16-8192`）**，随后生成对应 `.sha256` 并清理临时载荷副本；
6. CI **Verify Gate** 确认 `dist/installer` 中不包含 `Glide-Dock-WebSetup.exe`（及其 `.sha256`），复核 `Glide-Dock-v<version>-Setup.exe` 与 `.sha256` 存在且非空、SHA-256 摘要一致、ACL 不含低完整性级别，并强制执行体积上限门禁：`<= 35 MiB`。

**官网在线引导安装器（不随 Release 分发）**：仅在更新 `bootstrapper/` 时在本地执行 `scripts/build-bootstrap.ps1 -OutputDirectory dist\bootstrap`（自动校验 `S-1-16-8192` 完整性标签并生成 `.sha256`），再将 `Glide-Dock-WebSetup.exe` 与 `Glide-Dock-WebSetup.exe.sha256` 复制到 `Glide-dock-homepage/public/` 随官网静态文件发布（官网 `verify:dist` 会自动校验存在性、`<= 2 MiB` 体积与 SHA-256 一致性）。

> **ThinLTO 构建耗时与体积参考（本机实测 `v0.6.8`）**：`glide-settings.exe` 从 Fat LTO `1m 47s` / `10.13 MiB` 降至 `43.18s` / `11.10 MiB`；`glide-uninstall.exe` 从 `2m 22s` / `9.58 MiB` 降至 `1m 24s` / `10.53 MiB`；`glide-bootstrap.exe` 从 `510 KiB`（`0.50 MiB`）变为 `551 KiB`（`0.54 MiB`）。`v0.6.7`（Fat LTO）完整离线包为 `22.23 MiB`，`v0.6.8`（ThinLTO）预期约 `23–24 MiB`。

### 4.2 独立开源字体仓库（`won114514/fonts`）

- 19 款 SIL OFL 1.1 开源字体包与 `catalog.json`（v2，含 `archive`、`archive_bytes`、`sha256`）现托管在独立仓库 `won114514/fonts`（同步镜像 `https://cnb.cool/won114514/fonts`），与主应用版本解耦。
- 字体仓库每次推送 `main` 或手动触发均不启用字体缓存，直接从上游拉取并全量重打后覆盖更新唯一滚动 Release（`latest`），同时自动清理过期附件与旧版本发布记录。
- 客户端（`glide-dock` 设置中心及 `glide-setup` 安装向导）直接通过 CNB OpenAPI（`api.cnb.cool`）与 GitHub Releases API 拉取 `latest` 发布的字体目录和压缩包，并在本地缓存目录清单与断点。

---

## 5. 重试发布与应急恢复

### 5.1 安全幂等重试

`scripts/publish-cnb.mjs` 在上传前核验本地 `HEAD == refs/tags/<tag>^{commit}`、工作区干净、附件大小与 SHA-256，并在独立只读 Git worktree 中读取对应标签的 `docs/releases/<tag>.md`（不会改动当前 `main`）：

- 先创建 CNB 草稿 Release，全部附件上传确认并核验大小与 SHA-256 后再 PATCH 公开；失败则保留草稿；
- `publish-cnb.mjs` 与 `mirror-github-release.mjs` 仅处理 `Glide-Dock-v<version>-Setup.exe` 及其 `.sha256` 两个离线安装包文件（`Glide-Dock-WebSetup.exe` 不进入 Release）；
- 若重新运行失败的 `publish-cnb` 任务，脚本会自动复用大小与 SHA-256 均匹配的已有附件，不覆盖已发布的不同文件；
- 同步代码时不使用 `--force`、`--mirror` 或删除远端引用。

本地手动发布（在已安全配置具备 `repo-release:rw` 的 `CNB_TOKEN` 环境变量后）：

```powershell
$env:CNB_REPOSITORY = 'won114514/Glide-Dock'
node scripts/publish-cnb.mjs --tag v0.6.8 --assets dist/installer --publication release
```

### 5.2 从 GitHub 已发布版本恢复 CNB 镜像

在 GitHub Actions 手动运行 **Republish CNB version files → Run workflow**（`.github/workflows/publish-cnb.yml`）并填入目标 `tag`：

- 先运行全部发布脚本单测，随后通过 `GITHUB_TOKEN` 轮询正式 GitHub Release（默认最多 40 次 × 30 秒），校验 GitHub 与 CNB 标签提交一致、附件 `size`、`digest` 与本地流式 SHA-256 全部匹配，且不重新编译、不移动标签。
- 该应急工作流默认采用 `--publication auto`：`CNB_TOKEN` 拥有 `repo-release:rw` 时发布正式 Release；仅有代码写权限时降级为该标签提交的永久附件（`/-/git/commit-assets/<sha>`）；其他网络或权限错误不会静默降级。

本地应急镜像命令：

```powershell
$env:CNB_REPOSITORY = 'won114514/Glide-Dock'
node scripts/mirror-github-release.mjs --tag v0.6.8
```

### 5.3 发布脚本离线测试

以下测试（共 26 项）使用全内存模拟 HTTP API，覆盖发布、镜像与校验逻辑，不会触发任何真实网络请求或发版操作：

```powershell
node --test scripts/tests/publish-cnb.test.mjs scripts/tests/mirror-github-release.test.mjs
```

---

## 6. Microsoft Store（MSIX）渠道

Microsoft Store 是与 GitHub/CNB 并行的**付费**分发渠道：应用以 MSIX 包（`runFullTrust` 全信任桌面应用）提交 Partner Center，认证通过后由商店用微软证书重签名并托管更新。免费安装器渠道完全不受影响。

### 6.1 一次性配置：Partner Center 产品身份

1. 在 [Partner Center](https://partner.microsoft.com/dashboard)「应用和游戏」保留应用名（`Glide-Dock`）。
2. 进入「产品管理 → 产品身份」，将三个值**逐字符**抄入 `scripts/store-identity.json`（公开信息，提交进仓库）：
   - `IdentityName`：包身份 Name（形如 `12345ABCDEF.Glide-Dock`）；
   - `Publisher`：形如 `CN=<GUID>`，必须与清单 Publisher 完全一致；
   - `PublisherDisplayName`：发布者显示名。
3. `DisplayName` 必须等于已保留的应用名。身份未配置（占位值）时 `build-msix.ps1` 直接报错。

### 6.2 商店构建开关（`store` feature）

`cargo build --features glide-dock/store` 编译商店专用二进制，行为差异：

| 行为 | GitHub/CNB 安装版 | 商店版（store feature） |
| --- | --- | --- |
| 应用更新 | 内置更新器（CNB/GitHub 双源） | 外部安装器更新编译期禁用；关于页提供**商店 API 检查/触发**（Windows.Services.Store），交付仍由商店完成 |
| 开机自启 | 计划任务 / Run 键 | 包 `desktop:StartupTask`（任务管理器「启动应用」管理） |
| 字体安装目录 | `<安装目录>\assets\fonts`（可能 UAC） | `%LOCALAPPDATA%\Glide-Dock\fonts`（免 UAC） |
| 配置/日志 | `%APPDATA%` / `%LOCALAPPDATA%\Glide-Dock` | 逻辑路径相同，被包虚拟化重定向到 `Packages\<PFN>\LocalCache\...`；**卸载即清除**，跨渠道用导出/导入迁移 |
| 设置「关于」页 | 更新检查/发布页按钮 | 「Microsoft Store 版」徽章，隐藏更新偏好与 GitHub/CNB 发布页按钮；**保留赞助页**（纯捐赠，政策 10.8.2 允许） |
| 单实例 | 同机两渠道共享互斥体，不能同时运行 | 同左 |

### 6.3 本地打包与测试

```powershell
# 完整打包（构建 store 二进制 → 复用 package.ps1 便携目录 → 清单/图标/makepri → makeappx）
.\scripts\build-msix.ps1 -OutputDirectory dist\msix

# 本地侧载测试：自签名证书 Subject 必须与 store-identity.json 的 Publisher 逐字符一致
$cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject "CN=<Partner Center GUID>" `
    -KeyUsage DigitalSignature -CertStoreLocation Cert:\CurrentUser\My `
    -FriendlyName "Glide-Dock MSIX Test" -NotAfter (Get-Date).AddYears(1)
Export-Certificate -Cert $cert -FilePath test.cer
Import-Certificate -FilePath test.cer -CertStoreLocation Cert:\CurrentUser\TrustedPeople
.\scripts\build-msix.ps1 -SignThumbprint $cert.Thumbprint
Add-AppxPackage .\dist\msix\Glide-Dock-v<version>-x64.msix
```

- 需要 Windows SDK（`makeappx.exe`/`makepri.exe`/`signtool.exe`，脚本自动发现，可用 `MAKEAPPX_PATH` 覆盖；`build-msix.ps1` 自动调用 `makepri.exe` 生成 `resources.pri` 以支持无底板任务栏图标与多 DPI 缩放）。
- 迭代期可开启开发者模式后免打包注册：`Add-AppxPackage -Register <layout>\AppxManifest.xml`（layout 位于 `%LOCALAPPDATA%\Glide-Dock\msix-layout-v<version>`）。
- 商店路径自检构建用 `--features glide-dock/store,preview`（`--selftest` 仅在 debug 或 preview 下编译）；**提交商店的正式包只开 `store`**。
- 版本号规则：MSIX 版本 = Cargo 三段版本 + `.0`（如 `0.6.8` → `0.6.8.0`），第四位必须为 0（留给商店）。

### 6.4 打包与提交

- **MSIX 仅在本地打包**：CI 不构建 MSIX（`rust-checks` 仍包含 store feature 的 clippy 检查，保证商店代码路径零警告）。本地运行 `.\scripts\build-msix.ps1 -OutputDirectory dist\msix` 产出 `.msix`。
- **不做商店自动提交**：本地打包后人工上传 Partner Center（商店会重签名，提交包无需签名；本地侧载测试才用 `-SignThumbprint`）。
- **赞助定位（sponsorware）**：商店付费购买定位为对开源项目的赞助，功能与免费开源版完全一致，购买不解锁额外功能。商店一览描述与认证备注中明确：软件开源（MIT OR Apache-2.0），商店收入用于支持开发。应用内赞助页（微信/支付宝）在商店版**保留**：纯捐赠不换取数字商品，符合 Store 政策 10.8.2 的第三方捐赠条款；提交时在 Partner Center 注明使用第三方支付/捐赠渠道。一览与描述**不得引导外部免费下载**（付费应用政策风险）。
- **更新仅经商店**：MSIX 商店包由商店服务机制更新（后台差量、免 UAC）；下载执行外部安装器的自更新违反政策 10.2.2（动态引入代码）且会在商店版旁装出第二份副本，禁止恢复。关于页「检查更新 / 下载并安装」走 Windows.Services.Store（查询可用更新并触发商店下载安装），是合规的应用内更新入口；仅商店安装版可用，侧载或未上架时返回错误提示文案。
- 提交要点：隐私政策 URL `https://dock.xiaowon.cn/privacy`（Win32 应用必需）；受限功能说明 `runFullTrust`（上传包时会出现受限功能批准提示警告，属于正常现象，在提交表单中填写 Win32/COM shell 集成用途，无注入/钩子/驱动即可）；清单禁止使用 `AppListEntry="none"`（否则触发 `HeadlessAppBypass` 拦截），辅助进程 `glide-settings.exe` 通过启动时绑定主应用 AUMID（`<FamilyName>!GlideDock`）复用无底板任务栏图标；商店一览与描述**不得包含 GitHub/CNB 下载链接或外部支付引导**；认证通常需数天。
- 后续商店更新：递增 Cargo 版本 → 本地重新打包 → Partner Center 新建提交（版本如 `0.6.9.0`）。
