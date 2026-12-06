# GitHub 与 CNB 双平台发布流程

Glide-Dock 以 GitHub（`won114514/Glide-Dock`）为主构建仓库，以 CNB（`https://cnb.cool/won114514/Glide-Dock`）为国内镜像加速源。GitHub Actions 执行一次 Windows 发布构建，随后并行发布 GitHub Release 与 CNB Release，确保两端分发**字节级一致**的安装包、`.sha256` 校验文件与可选字体包清单。

---

## 1. CI/CD 流水线架构

```mermaid
flowchart LR
    Trigger["触发: push (main / v*) / PR / workflow_dispatch"] --> FE["1. frontend (ubuntu-latest · Node 24)\nnpm ci && npm run build\n产出 artifact: installer-ui-dist"]
    Trigger --> TestUI["2. test-ui (ubuntu-latest · Node 24)\nPlaywright Chromium 离线 UI 测试\n+ node --test 发布脚本单测"]

    FE --> RustCheck["3. rust-checks (windows-latest)\ncargo fmt --check\ncargo clippy --profile ci -D warnings\ncargo test --profile ci (RUST_TEST_THREADS=1)"]
    FE --> Release["4. release (windows-latest · main / v* / dispatch)\n校验 Cargo.toml 版本 == tag\nbuild-installer.ps1 (Medium 完整性验证)\npackage-fonts.ps1 (智能字体缓存)\n上传 artifact: glide-dock-installer"]

    RustCheck -->|"仅 refs/tags/v*"| PubGH["5. publish-github (ubuntu-latest)\nsoftprops/action-gh-release@v3\n正文: docs/releases/vX.Y.Z.md"]
    TestUI -->|"仅 refs/tags/v*"| PubGH
    Release -->|"仅 refs/tags/v*"| PubGH
    RustCheck -->|"仅 refs/tags/v*"| PubCNB["6. publish-cnb (ubuntu-latest)\nscripts/publish-cnb.mjs --publication release\n同步 main + tag → 创建草稿 → 校验上传 → 公开"]
    TestUI -->|"仅 refs/tags/v*"| PubCNB
    Release -->|"仅 refs/tags/v*"| PubCNB

    Manual["应急手动触发\n.github/workflows/publish-cnb.yml\n(Republish CNB version files)"] -.->|"不重编译 · 校验 GitHub Release 摘要"| Mirror["scripts/mirror-github-release.mjs\n--publication auto (Release 或提交附件)"]
```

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
   - 更新工作区根目录 `Cargo.toml` 中 `[workspace.package].version`（当前 `0.5.0`）；
   - 同步更新 `installer/ui/package.json` 与 `installer/ui/package-lock.json` 中的项目版本；
   - 确认 `Cargo.lock` 与工作区版本一致。
2. **编写发布说明**：
   - 新增 `docs/releases/v<version>.md`（例如 `docs/releases/v0.5.0.md`），作为 GitHub Release 与 CNB Release 的正式发布正文。
3. **本地提测检查**：执行 [代码开发规范 §8.2](CODING_STANDARDS.md#82-提交与合并前必过清单) 的全部检查命令。
4. **提交并原子推送分支与附注标签**：

   ```powershell
   git tag -a v0.5.0 -m "Release v0.5.0"
   git push --atomic origin main v0.5.0
   ```

5. **核对 CI 流水线结果**：
   - `release` 任务会校验 `v<Cargo.toml version> == GITHUB_REF_NAME`；
   - `publish-github` 与 `publish-cnb` 在 `rust-checks`、`test-ui`、`release` 全部通过后并行发布，上传同一份 `Glide-Dock-v<version>-Setup.exe`、`Glide-Dock-v<version>-Setup.exe.sha256`、`Glide-Dock-fonts-manifest.json` 及 19 个 `Glide-Dock-font-<id>.zip` 字体包。

---

## 4. 构建产物、完整性标签与字体包缓存

### 4.1 安装包与 Medium 完整性校验

`scripts/build-installer.ps1` 依次完成：

1. 构建 `installer/ui` 至 `target/installer-ui`（含 `THIRD-PARTY-NOTICES.txt`）；
2. 编译 Release 版 `glide-dock`、`glide-settings`、`glide-uninstall`；
3. 调用 `scripts/package.ps1 -SkipBuild` 组装载荷包 `Glide-Dock-v<version>-payload.zip`；
4. 传入 `GLIDE_DOCK_PAYLOAD_ZIP` 与 `GLIDE_DOCK_UNINSTALL_EXE` 编译嵌入载荷的 `glide-setup`，输出 `Glide-Dock-v<version>-Setup.exe`；
5. 使用 `icacls` 设置并通过 Win32 `GetNamedSecurityInfoW` 验证产物具备 **Medium 完整性标签（`S-1-16-8192`）**，校验失败立即中止，不生成 `.sha256`；
6. 生成 `Glide-Dock-v<version>-Setup.exe.sha256` 并清理临时载荷副本。

### 4.2 可选开源字体包打包机制

- `scripts/fetch-fonts.ps1`：按 `assets/fonts/catalog.json` 下载并解压 19 款 SIL OFL 1.1 开源字体及 `LICENSE.txt`，以 `assets/fonts/fetch-state.json` 记录来源指纹避免重复拉取。
- `scripts/package-fonts.ps1`：使用并行 PowerShell Runspace 池（最多 `min(8, CPU)`）打包 `Glide-Dock-font-<id>.zip`（支持 `7z -mx=9` 或 .NET `ZipFile`），写出 `Glide-Dock-fonts-manifest.json`（`version: 1`，含文件名、字节数与 SHA-256）。
- **CI 智能缓存复用**：`release` 任务优先恢复 `dist/font-cache` 并执行 `-VerifyCacheOnly`，若全部 19 个字体包命中且元数据一致则直接跳过上游字体下载，仅在缺失或目录变化时触发 `fetch-fonts.ps1`。

---

## 5. 重试发布与应急恢复

### 5.1 安全幂等重试

`scripts/publish-cnb.mjs` 在上传前核验本地 `HEAD == refs/tags/<tag>^{commit}`、工作区干净、附件大小与 SHA-256，并在独立只读 Git worktree 中读取对应标签的 `docs/releases/<tag>.md`（不会改动当前 `main`）：

- 先创建 CNB 草稿 Release，全部附件上传确认并核验大小与 SHA-256 后再 PATCH 公开；失败则保留草稿；
- 若重新运行失败的 `publish-cnb` 任务，脚本会自动复用大小与 SHA-256 均匹配的已有附件，不覆盖已发布的不同文件；
- 同步代码时不使用 `--force`、`--mirror` 或删除远端引用。

本地手动发布（在已安全配置具备 `repo-release:rw` 的 `CNB_TOKEN` 环境变量后）：

```powershell
$env:CNB_REPOSITORY = 'won114514/Glide-Dock'
node scripts/publish-cnb.mjs --tag v0.5.0 --assets dist/installer --publication release
```

### 5.2 从 GitHub 已发布版本恢复 CNB 镜像

在 GitHub Actions 手动运行 **Republish CNB version files → Run workflow**（`.github/workflows/publish-cnb.yml`）并填入目标 `tag`：

- 先运行全部发布脚本单测，随后通过 `GITHUB_TOKEN` 轮询正式 GitHub Release（默认最多 40 次 × 30 秒），校验 GitHub 与 CNB 标签提交一致、附件 `size`、`digest` 与本地流式 SHA-256 全部匹配，且不重新编译、不移动标签。
- 该应急工作流默认采用 `--publication auto`：`CNB_TOKEN` 拥有 `repo-release:rw` 时发布正式 Release；仅有代码写权限时降级为该标签提交的永久附件（`/-/git/commit-assets/<sha>`）；其他网络或权限错误不会静默降级。

本地应急镜像命令：

```powershell
$env:CNB_REPOSITORY = 'won114514/Glide-Dock'
node scripts/mirror-github-release.mjs --tag v0.5.0
```

### 5.3 发布脚本离线测试

以下测试使用全内存模拟 HTTP API，不会触发任何真实网络请求或发版操作：

```powershell
node --test scripts/tests/publish-cnb.test.mjs scripts/tests/mirror-github-release.test.mjs
```
