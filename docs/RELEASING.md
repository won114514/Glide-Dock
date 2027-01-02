# 构建与发布 Glide-Dock

在 Windows x64 上，从仓库根目录打开 PowerShell 7。准备 Rust 1.95 或更新版本的 MSVC 工具链、Visual Studio C++ 构建工具、Windows SDK 和 Node.js 24。发布前确认当前提交、工作区版本和目标渠道。

## 本地构建

```powershell
cargo build --locked --release --no-default-features -p glide-dock -p glide-settings
```

同一目录下的 `target/release/glide-dock.exe` 和 `glide-settings.exe` 分别负责 Dock 和设置中心。运行前先从托盘退出其他实例，以免请求被转发给旧进程。

### 便携包

```powershell
pwsh -File scripts/package.ps1 -SkipBuild -OutputRoot ./dist/portable
```

上面的命令复用刚编出的两个程序。需要重新构建时去掉 `-SkipBuild`。使用 `-IncludePreview` 可一并打包预览。默认输出根目录为 `%LOCALAPPDATA%\Glide-Dock`，可用 `-OutputRoot` 选其他磁盘。

脚本生成可运行目录 `Glide-Dock-v<版本>` 和同名的 `-payload.zip`。再次打包会重建同名目录和压缩包。并排比较两版时，给其中一版加上 `-StageSuffix review`。

### 离线安装包和在线引导程序

```powershell
pwsh -File scripts/build-installer.ps1 -OutputDirectory ./dist/installer
```

检查 `dist/installer` 中的 `Glide-Dock-v<版本>-Setup.exe` 和 `.exe.sha256`。默认流程会自行构建并嵌入应用和卸载工具。设置了 `GLIDE_DOCK_PAYLOAD_ZIP` 时，脚本会直接采用指定的应用压缩包。正式构建前确认这个变量没有指向旧版本。

官网所用的在线引导程序通过 `pwsh -File scripts/build-bootstrap.ps1` 单独生成，默认输出到 `dist/bootstrap`。它与离线安装包分开发放，CI 会拒绝包含 `Glide-Dock-WebSetup.exe` 的发布目录。

## 从提交到 GitHub 和 CNB

1. 核对根 `Cargo.toml` 的 `[workspace.package].version` 与 `Cargo.lock`。新增非空的 `docs/releases/v<版本>.md`，写明用户可见变化、升级注意事项和已知限制。
2. 运行 `pwsh -File scripts/test.ps1 -Stage CI`。若修改了渲染，在支持 GPU 合成的 Windows 11 交互桌面单独运行 `pwsh -File scripts/test.ps1 -Stage Render`，让测试窗口保持无遮挡。
3. 用实际安装包检查安装、升级、启动、设置保存和卸载。核对版本、文件名和 SHA-256，再将代码、锁文件和发布说明一并提交。
4. 确认发布提交后，在该提交创建并推送与版本严格相等的标签。以工作区版本 `0.7.0` 为例，对应标签为 `v0.7.0`。新版本使用新标签。

`.github/workflows/ci.yml` 在推送到 `main` 时构建并检查安装包。只有符合 `v*` 的标签引用会进入发布任务。安装程序必须大于零且不超过 35 MiB，校验文件中的文件名和摘要必须匹配，程序不能带低完整性标记。

Rust 和 Node 检查、最低 Rust 版本检查、依赖审计与安装包验证全部成功后，GitHub 和 CNB 两个任务并行使用同一份安装包。GitHub 使用标签对应的 Markdown 和自动生成的版本说明。CNB 通过 `scripts/publish-cnb.mjs` 比较当前提交和标签，原子推送 `main` 与标签，再上传安装包与校验文件。为 GitHub Actions 配置机密 `CNB_TOKEN`，仓库变量 `CNB_REPOSITORY` 默认值为 `won114514/Glide-Dock`。

如果 GitHub 已发布且 CNB 已有指向同一提交的标签，可在 Actions 手动选择 **Republish CNB version files**，填写原标签。该工作流下载并核对 GitHub 资产，复用已发布的文件，保留 CNB 当前分支位置。两端标签指向不同提交时会停止。

## Microsoft Store

```powershell
pwsh -File scripts/build-msix.ps1 -OutputDirectory ./dist/msix
```

先核对 `scripts/store-identity.json` 中的包名、发布者和显示名称，也可通过 `-IdentityFile` 传入独立身份文件。脚本使用 `glide-dock/store` 功能构建，生成四段版本号的清单和 `Glide-Dock-v<版本>-x64.msix`。工作区版本应为三个数字段，清单会在末尾补 `.0`。

脚本需要同一套 SDK 的 `makeappx.exe` 和 `makepri.exe`，可用 `MAKEAPPX_PATH` 指向前者。本地签名测试可传 `-SignThumbprint` 并提供 `signtool.exe`。Store 提交独立于 GitHub 标签发布。切换回便携版前重新构建，避免用 `-SkipBuild` 带入 Store 版本的可执行文件。

安装包和 MSIX 的 `-OutputDirectory` 指定成品目录，部分中间文件仍写入 `%LOCALAPPDATA%\Glide-Dock`。构建前检查该磁盘和 Cargo 目标目录的可用空间。
