# 项目结构

## 一次点击经过哪里

鼠标消息先到 `app/src/wndproc.rs`。窗口过程把输入交给 `DockApp`，重入期间只安排允许延后的工作。`app/src/app/input/` 根据上一次成功提交的布局判断命中目标。点击已运行程序时，应用层会结合行为设置决定切换窗口、最小化或启动进程。

图标按下和启动反馈走同一套运动模型。主循环把输入、当前时间和运行状态交给 `MotionEngine`。返回的快照决定图标位置和效果，布局给出可交互区域。渲染器只生成这一帧需要画的内容。实际启动、配置保存和 Windows 窗口操作由应用层完成。

## 修改入口

| 要改的内容 | 入口 | 需要一起核对的地方 |
| --- | --- | --- |
| 设置字段、默认值 | `crates/dock-core/src/models.rs` | 配置反序列化、`settings_ipc.rs`、设置搜索和保存测试 |
| 图标位置与放大 | `crates/dock-core/src/layout.rs`、`motion/` | 菜单保持、命中测试、边缘裁剪 |
| 底板与图标绘制顺序 | `crates/dock-render/src/scene.rs`、`surface.rs` | `dock-engine` 中的绘图命令和两种呈现后端 |
| 材质与窗口合成 | `crates/dock-platform-windows/src/glass/` | `app/src/app/render/glass.rs` 中的宿主切换 |
| CPU 和 GPU 的选择 | `crates/dock-engine/src/scheduler.rs` | `app/src/app/render/submission.rs`、`app/src/presenter/` |
| 配置导入、修复和迁移 | `crates/dock-storage/src/lib.rs` | 老配置读入测试、缺省字段和本机偏好 |
| 设置中心页面 | `settings-ui/src/pages.rs` | `settings-ui/src/tests.rs`、`settings-ui/src/preview.rs` |
| 通用界面组件 | `crates/dock-ui/` | 设置、安装与卸载窗口的使用处 |
| 分发工具 | `bootstrapper/`、`installer/`、`uninstaller/` | [发布流程](RELEASING.md)、许可和隐私文件 |

## 设置如何生效

主进程持有配置。设置中心单独运行，通过 `dock-core` 的消息类型和主进程交换状态。`app/src/app/settings.rs` 比较本次提交与当前配置，区分修改布局、切换材质、更新滤镜和普通保存。举例来说，调整折射精度只修改滤镜，调整图标间距需要重新布局。

新增选项时，先用缺少该字段的旧配置测试读取，再验证保存和重启后的结果。涉及窗口或材质时，还应在设置窗口保持打开的情况下切换一次渲染模式。这样更容易发现把主窗口重建误当成刷新设置的代码。

## 主进程与辅助进程

`glide-dock.exe` 管理主窗口、托盘、热键和应用状态。带 `--guard` 的同名进程承担守护职责，不代表打开了第二个 Dock。`glide-settings.exe` 承载设置和通知窗口。排查图标显示与点击错位时，先看主进程提交结果。排查设置页的按钮、输入框和滚动时，先看 GPUI 的事件与绘制。

开发预览由 `app/src/preview.rs` 和 `settings-ui/src/preview.rs` 提供。正式桌面构建关闭默认特性，避免把预览导出作为运行时依赖。
