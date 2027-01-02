# 测试与预览

在 Windows x64 上从仓库根目录运行 PowerShell 7。使用 MSVC 工具链、Windows SDK、Rust 1.95 或更新版本。完整检查还需要 rustfmt、Clippy 和 Node.js 24。首次运行要先让 Cargo 取得锁定依赖，缓存齐全后可以追加 `-Offline`。

## 选择检查范围

| 命令 | 执行内容 |
| --- | --- |
| `pwsh -File scripts/test.ps1` | 工作区 Rust 测试，使用锁文件和 `ci` 配置，每个测试进程单线程运行 |
| `pwsh -File scripts/test.ps1 -Stage Scripts` | 校验公告，运行 `scripts/tests/*.test.mjs` |
| `pwsh -File scripts/test.ps1 -Stage Rust` | 格式检查、默认与 Store 特性的 Clippy、工作区测试 |
| `pwsh -File scripts/test.ps1 -Stage CI` | 依次执行 Scripts 与 Rust，适合提交前使用 |
| `pwsh -File scripts/test.ps1 -Stage Render` | 在本机交互桌面逐项调用真实合成器和 GPU 故障测试 |

GitHub Actions 在 Linux 和 Windows 分别运行 Scripts 和 Rust。最低工具链与依赖审计另有任务。桌面测试需要交互会话，常规 CI 不会运行这些用例。调试某一条测试时，可以直接指定 Rust 包和名称，例如 `cargo test --locked --profile ci -p glide-dock refraction_is_independent_of_window_placement`。

## 验证真实玻璃

使用支持 GPU 合成的 Windows 11 桌面。保留至少 1600 × 720 的可用工作区，关闭会挡住测试区域的浮窗。脚本会依次打开短暂的测试窗口。测试过程中请避免切换桌面或拖入其他窗口。

```powershell
pwsh -File scripts/test.ps1 -Stage Render -Offline
```

每次调用都必须精确匹配一个成功的测试。测试名变动造成的零匹配会让脚本失败。七次运行覆盖以下内容。

1. **滤镜连续性**。检查柔化、普通折射和精确折射，改变尺寸和 DPI 后核对遮罩与画刷。
2. **窗口移动和重绘**。在固定坐标读取测试色块，分别移动背景窗口和只更新窗口内容。移回时比较颜色，另查图标、圆角、显示与裁剪。
3. **宿主切换**。切换 CPU、GPU 与材质，检查窗口数量、上下顺序及废弃资源。
4. **画面对照**。用同一测试背景生成普通折射与精确折射，再遮住右半边、移除遮罩。两种滤镜应有可测差异，遮挡应集中在右侧，移除后颜色应恢复。
5. **初始化失败**。以 `init` 注入 GPU 创建失败。
6. **提交失败**。以 `present` 注入呈现失败。
7. **持续忙碌**。以 `busy_all` 验证设备一直繁忙时的兼容路径。

后三项分别启动独立测试进程。脚本会恢复进入时的环境变量。默认输出是 `target/render-tests`，可用 `GLIDE_GLASS_OUTPUT` 指定其他目录。

| 文件 | 查看重点 |
| --- | --- |
| `standard.png` 和 `precise.png` | 图标位置相同，观察轮廓附近的颜色变化 |
| `covered.png` | 右侧灰色遮挡生效，左侧远离分界的区域稳定 |
| `restored.png` | 对照 `precise.png`，观察移除遮挡后是否残留色块 |

看到 `test surface obscured` 时，先检查测试窗口是否被覆盖。看到 `background failed to update` 时，检查背景是否仍由系统合成器提供。请保留失败输出和当前缩放比例，不要通过删除断言让测试通过。

## 生成预览

```powershell
pwsh -File scripts/render.ps1 -Offline
pwsh -File scripts/render.ps1 -Scene Dock -Offline
pwsh -File scripts/render.ps1 -Scene Settings -Offline
```

默认生成到 `target/render-gallery`。脚本先写入新的工作目录，确认关键文件存在及 PNG 文件头正确后，再把本轮输出移入目标目录。`-Output preview` 可更新仓库内同名 PNG。`-SkipBuild` 只适用于已构建当前版本的 `target/ci` 可执行文件。

Dock 图标来自内置示例。预览使用合成的背景窗口并读回显示结果，不使用个人壁纸文件。设置页预览使用独立示例会话。预览生成不更新安装器图片或历史 GIF。

## 测量静置开销

先从托盘退出正在运行的 Dock，并准备 `target/release/glide-dock.exe`。以下命令使用独立目录和示例文件夹运行一分钟。若发现现有 Dock，脚本会停止。

```powershell
pwsh -File scripts/measure-dock-idle.ps1 -Mode auto -Material liquid_glass -Refraction precise -KeepVisible -DurationSeconds 60 -SampleSeconds 5
```

结果放在 `target/idle-measurements` 的本次运行目录。对比 `soft`、`standard` 和 `precise` 时，请保持刷新率、缩放、背景和可见性一致。先从日志确认实际呈现后端，再比较 CSV。
