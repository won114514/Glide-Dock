# Glide-Dock

Glide-Dock 是 Windows 10 和 11 上的桌面启动栏。把常用程序、文件夹和快捷方式拖到屏幕底部，用鼠标或键盘启动它们。主程序以 Rust 和 Win32 实现，设置中心按需启动。

![液态玻璃在同一块明暗背景上的实时合成效果](preview/50-dock-liquid-live.png)

图中使用内置示例图标和测试背景。实际颜色取决于 Dock 后方的内容、系统合成效果和透明度设置。[查看其他材质、菜单和动效](preview/README.md)。

## 开始使用

从 [发行页](https://github.com/won114514/Glide-Dock/releases) 下载安装程序。使用便携包时，先完整解压到普通用户目录，再运行 `glide-dock.exe`。请让 `glide-settings.exe` 和它放在一起。

1. 从资源管理器拖入应用或文件夹。拖动已有图标可以重新排序。若无法拖入，先检查 Dock 是否以管理员身份运行。
2. 右键点击空白处进入设置。想快速找到某一项，可以直接搜索“自动隐藏”“图标大小”或“精确折射”。
3. 若希望 Dock 在窗口前面显示，选择置顶层级。若希望窗口经过时让出空间，试试自动隐藏。键盘唤出后，用左右方向键选择，Enter 启动，Esc 退出。
4. 换机前导出配置。完整导出会保留条目路径，单独导出设置适合分享布局和外观。

## 调出图中的玻璃

在**外观**中选择**液态玻璃**，开启**实时折射**和**精确折射**。上图的背景透明度参数为 `0.20`，圆角为 `32 DIP`。新配置默认使用毛玻璃。

| 想看到的效果 | 设置 |
| --- | --- |
| 背景随窗口变化，表面均匀柔化 | 关闭实时折射 |
| 圆角边缘折射背景颜色 | 开启实时折射 |
| 让外沿的亮暗变化更集中 | 再开启精确折射 |

三种状态都使用 Windows 合成器。贴靠预览覆盖背景时，覆盖区域会自然变色。正常运行无需截图，也不读取壁纸文件。系统无法提供原生效果时，Dock 仍可使用绘制的底板。

## 从源码构建

准备 Windows x64、Visual Studio C++ 构建工具、Windows SDK、Rust 1.95 或更新的 MSVC 工具链和 PowerShell 7。在仓库根目录执行以下命令。

```powershell
cargo build --locked --release --no-default-features -p glide-dock -p glide-settings
.\target\release\glide-dock.exe --settings
```

构建会使用仓库中的 GPUI 补丁。保留 `vendor` 和 `Cargo.lock`。要运行常规测试、生成新预览或验证真实合成器，可按需选择下列命令。

```powershell
pwsh -File scripts/test.ps1
pwsh -File scripts/render.ps1
pwsh -File scripts/test.ps1 -Stage Render
```

后两项会短暂显示测试窗口，需要可交互且无遮挡的桌面。详见[测试指南](docs/TESTING.md)。

## 文档

[使用手册](docs/README.md) · [渲染原理](docs/RENDERING.md) · [动画](docs/ANIMATION.md) · [图标包](docs/ICON_PACKS.md) · [构建与发布](docs/RELEASING.md)

[问题反馈](https://github.com/won114514/Glide-Dock/issues) · [隐私政策](docs/PRIVACY_POLICY.md) · [用户协议](docs/USER_AGREEMENT.md)

项目采用 [MIT](LICENSE-MIT) 或 [Apache-2.0](LICENSE-APACHE) 许可。第三方组件和字体遵循各自的许可证。
