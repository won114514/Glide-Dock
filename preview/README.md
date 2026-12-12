# Glide-Dock 预览图

除 `13`/`14`/`25`/`26`/`27` 实机/浏览器截图外：

- Dock 与动效预览图由 `glide-dock --render-preview` 驱动与实时 Dock 相同的 `DockGeometry::with_items`、`MotionEngine`、`DockScene`、`Renderer`、`DockPresenter`、`GlassBackdrop`（`Windows.UI.Composition` `HostBackdropBrush`）与 Windows DirectWrite 字体后端以 **2.0× HiDPI** 生成（在活动桌面会话中直接经实机 DWM 窗口栈捕获；无可用交互桌面截屏权限时自动退化为与 `glass.rs` 同参数的无边框、无阴影、无高光离屏毛玻璃合成），并叠加 Windows 11 Bloom 实景暗/亮双色壁纸。
- 设置中心预览图（`11`/`12`/`30`–`37`）由 `glide-settings --render-preview` 通过 Slint 内置 `MinimalSoftwareWindow` 以 **1.5× HiDPI** 实时渲染当前全部 6 个设置页面、开源许可子页、字体资源管理器及独立更新窗口。

- **桌面主展示图尺寸**：`1600×720`（2.0× HiDPI，启用毛玻璃时锁定固定尺寸 `dock_base`，仅放大图标自然探出顶边，无外扩方形 hover 框）
- **动效画廊尺寸**：`1600×460`（2.0× HiDPI，左上角附带极简毛玻璃预设徽章）
- **特写图**：按实际毛玻璃底座与气泡/菜单坐标精准裁切

重新生成 Dock 预览（默认 `--preview-icons auto`：优先读取本机任务栏/开始菜单快捷方式与商店应用图标，缺失或陈旧方块图标按槽位回退为现代自由轮廓矢量图标）：

```powershell
cargo run --locked -p glide-dock -- --render-preview preview
```

也可按需显式指定纯内置矢量展示图标或系统示例应用集合：

```powershell
cargo run --locked -p glide-dock -- --render-preview preview --preview-icons showcase
cargo run --locked -p glide-dock -- --render-preview preview --preview-icons system
```

重新生成设置中心、字体资源管理器与更新窗口预览图：

```powershell
cargo run --locked -p glide-settings -- --render-preview preview
```

或按需启动交互窗口手动排查：

```powershell
cargo run --release -p glide-dock -- --settings
```

| 文件 | 说明 |
| --- | --- |
| `01-dock-dark.png` | 深色主题 · Win11 Dark Bloom 壁纸 + 无边框/无阴影实机同款毛玻璃 + 固定底座悬停放大 |
| `02-dock-light.png` | 浅色主题 · Win11 Light Bloom 壁纸 + 瓷白亚克力毛玻璃 + 固定底座悬停放大 |
| `03-dock-empty.png` | 首次启动的空 Dock 引导提示（深色毛玻璃） |
| `04-dock-tooltip.png` | 悬停名称气泡（2.0× DirectWrite），完整桌面构图 |
| `05-dock-menu.png` | 图标右键菜单打开，精确锚定在放大图标与玻璃顶边上方 |
| `06-menu-closeup.png` | 图标右键菜单 + 毛玻璃 Dock 2.0× 高清特写（主要评审图） |
| `07-dock-drag.png` | 拖动排序：浮动图标 + 强调色插入指示条 + 原槽淡出 |
| `08-tooltip-closeup.png` | 悬停放大 + 提示气泡 2.0× 高清特写 |
| `09-error-dark.png` | 启动失败：失效条目占位角标 + 错误气泡，完整桌面构图 |
| `10-error-closeup.png` | 失效条目 + 错误气泡 2.0× 高清特写 |
| `11-settings-light.png` | Slint 设置中心 · 浅色 · 常规页（主题、Dock 与设置双语字体、字体库与开机自启） |
| `12-settings-dark.png` | Slint 设置中心 · 深色 · 外观页（强调色、六档背景效果、0%–100% 透明度、GPU 加速与尺寸位置） |
| `13-native-dark.png` | 实机截图：Windows.UI.Composition 实时毛玻璃（深色） |
| `14-native-light.png` | 实机截图：Windows.UI.Composition 实时毛玻璃（浅色） |
| `15-motion-glide-zoom.png` | 悬停预设 Glide Zoom 峰值（2.0× 聚焦画幅） |
| `16-motion-bounce.png` | 悬停预设 Bounce 跳跃（2.0× 聚焦画幅） |
| `17-motion-wave.png` | 悬停预设 Wave 波浪联动（2.0× 聚焦画幅） |
| `18-motion-fluid-press.png` | 悬停预设 Fluid Press 按压峰值（2.0× 聚焦画幅） |
| `19-motion-glow.png` | 悬停预设 Glow 光晕（2.0× 聚焦画幅） |
| `20-motion-perspective.png` | 悬停预设 Perspective 3D 倾斜（2.0× 聚焦画幅） |
| `21-launch-glide.png` | 启动预设 Glide Launch 100ms 帧（2.0× 聚焦画幅） |
| `22-launch-triple-bounce.png` | 启动预设 Triple Bounce 100ms 帧（2.0× 聚焦画幅） |
| `23-launch-ripple.png` | 启动预设 Ripple Launch 105ms 帧（2.0× 聚焦画幅） |
| `24-launch-pulse.png` | 启动预设 Pulse Launch 130ms 帧（2.0× 聚焦画幅） |
| `25-installer-fluent-light.png` | Fluent UI 安装器 · 浅色 · 个性化设置 |
| `26-installer-fluent-dark.png` | Fluent UI 安装器 · 深色 · 个性化设置 |
| `27-installer-native-management.png` | 最终安装包实机管理页 · 普通权限 · Windows 缩放 125% |
| `28-dock-bg-menu.png` | Dock 空白区右键菜单（设置、添加开始菜单、添加分隔线、添加商店应用、退出） |
| `29-dock-fallback-dark.png` | 极简半透（`background_style = translucent`）时的无边框半透明玻璃对比图（同步 `13-native-dark`） |
| `30-settings-behavior-light.png` | Slint 设置中心 · 浅色 · 行为页（悬停放大、启动动画、提示气泡与运行指示点） |
| `31-settings-motion-dark.png` | Slint 设置中心 · 深色 · 动画页（6 套悬停预设、4 套启动预设与弹性/范围参数） |
| `32-settings-diagnostics-dark.png` | Slint 设置中心 · 深色 · 诊断与维护页（实时进程内存、完整性、UAC/字体与路径状态） |
| `33-settings-about-light.png` | Slint 设置中心 · 浅色 · 关于页（CNB/GitHub 双源更新智能路由与检查偏好） |
| `34-font-manager-light.png` | Slint 字体资源管理器 · 浅色（云端目录筛选、批量管理与本地字体导入） |
| `35-settings-open-source-light.png` | Slint 设置中心 · 浅色 · 开源许可与声明子页（Rust / 前端 / SIL OFL 1.1 字体分类清单） |
| `36-update-available-light.png` | Slint 独立更新窗口 · 浅色 · 发现新版本（更新说明展示与按需下载确认） |
| `37-update-ready-dark.png` | Slint 独立更新窗口 · 深色 · 新版本已就绪（SHA-256 校验完成并可一键安装） |
| `38-dock-crystal-dark.png` | 晶透玻璃（`background_style = crystal`）轻模糊高通透材质展示图 |
| `39-dock-clear-glass-dark.png` | 清透玻璃（`background_style = clear_glass`）无模糊低浓度透明玻璃展示图 |
| `40-dock-transparent-dark.png` | 纯透明（`background_style = transparent`）无背景桌面悬浮展示图 |
| `41-dock-liquid-glass-dark.png` | 深色液态玻璃（`background_style = liquid_glass`）真实边缘折射 + 法线驱动角度镜面高光展示图 |
| `42-dock-liquid-glass-light.png` | 浅色液态玻璃（`background_style = liquid_glass`）Win11 Light Bloom 壁纸真实边缘折射高光展示图 |

评审重点：

- 悬停放大时毛玻璃底座是否严格保持定高定宽、仅图标自然探出顶边，且无突兀的方形 hover 底框；
- 亚克力毛玻璃胶囊是否与真机 `GlassBackdrop` 一致（无外描边、无外投影、无顶部高光）；
- 本机真实常用应用图标与现代自由轮廓矢量回退图标的融合一致性；
- 2.0× DirectWrite 中英文混排、右键菜单、运行圆点、失效角标、错误提示与动效预设的可读性。
- 液态玻璃（41/42）：壁纸高频细节在胶囊边缘应被**弯折/压缩**（真折射），平坦内部保持模糊但不变形；
  高光应成**光源侧亮弧**（左上亮、右下暗），而非整圈均匀或上亮下暗的竖直渐变；圆角边缘无亮/暗毛边。
  这两张图由合成壁纸喂入与真机同一份 `dock_render::glass` 折射生成，离线即可复核光学。

> 默认 `--preview-icons auto` 优先提取本机现代应用与快捷方式图标，仅在缺失或检测到纯直角旧式方块图标时回退内置现代矢量图标；`--preview-icons showcase` 仅使用内置矢量图标，`--preview-icons system` 则读取旧版 `demo_config()` 示例集合。
