# Dock 动效、帧调度与渲染管线

本文档说明 Glide-Dock 的五层动效引擎、`Glide Zoom` 连续放大场、高精度帧调度机制，以及 `DockFrame` 驱动的 CPU（`tiny-skia`）与可选 GPU（D3D11 + Direct2D + DirectComposition）双后端呈现与回退设计。

**核心实现位置**：

- 五层动效引擎：`crates/dock-core/src/motion/{mod,tuning,hover,press,launch,status,compose}.rs`
- 连续放大场：`crates/dock-core/src/magnification/{mod,anchors,controller,influence,settings,smoothing}.rs`
- 横向拉伸布局与分组重排：`crates/dock-core/src/layout.rs`、`crates/dock-core/src/animation.rs`
- 配置模型与 Schema v6：`crates/dock-core/src/models.rs`、`crates/dock-storage/src/lib.rs`
- 共享绘制命令、液态玻璃分片与缓存：`crates/dock-render/src/{frame,scene,painter,liquid_glass,material,shadow,cache,lib}.rs`
- 原生玻璃几何与窗口缓存：`crates/dock-platform-windows/src/glass.rs`、`crates/dock-platform-windows/src/glass/desktop_lens.rs`
- GPU/CPU 呈现、输入掩码与回退：`app/src/presenter/{mod,gpu,d2d,mask}.rs`
- 帧调度、输入合并与刷新率查询：`app/src/render_loop.rs`、`app/src/app/input/mouse.rs`、`crates/dock-platform-windows/src/monitor.rs`
- 帧统计、玻璃同步与设置接线：`app/src/app/{render,frame_stats,settings}.rs`、`app/src/app/render/{glass,display,visibility,submission}.rs`、`settings-ui/ui/pages/motion.slint`

---

## 1. 配置模型与默认参数

`config.json` 当前 Schema 版本为 `CONFIG_VERSION = 6`，与动效和渲染直接相关的配置项如下（数值经 `DockConfig::normalize()` 做 `is_finite()` + 区间截断）：

```json
{
  "version": 6,
  "appearance": {
    "icon_size": 48.0,
    "spacing": 18.0,
    "opacity": 0.78,
    "background_style": "frosted",
    "gpu_acceleration": false
  },
  "behavior": {
    "magnification": true,
    "auto_hide": false,
    "auto_hide_delay_ms": 450,
    "launch_animation": true,
    "show_tooltips": true,
    "show_running_indicator": true
  },
  "motion": {
    "enabled": true,
    "respect_reduced_motion": true,
    "hover_preset": "glide_zoom",
    "launch_preset": "glide_launch",
    "max_scale": 1.65,
    "range_slots": 2.5,
    "hover_ms": 180,
    "elasticity": 0.75
  }
}
```

### 参数范围与规则

| 字段 | 默认值 | 合法范围 | 说明 |
| --- | --- | --- | --- |
| `appearance.gpu_acceleration` | `false` | `bool` | **默认关闭（使用 CPU `tiny-skia`）**；开启后启用 D3D11 + Direct2D + DirectComposition |
| `appearance.background_style` | `"frosted"` | 6 档材质枚举 | `frosted`（毛玻璃）/ `liquid_glass`（液态玻璃）/ `crystal`（晶透玻璃）/ `clear_glass`（清透玻璃）/ `translucent`（极简半透）/ `transparent`（纯透明） |
| `appearance.opacity` | `0.78` | `[0.0, 1.0]` | 背景着色浓度（`transparent` 模式忽略此值并保持隐形热区） |
| `appearance.icon_size` | `48.0` DIP | `[24.0, 128.0]` | 基础图标边长 |
| `appearance.spacing` | `18.0` DIP | `[0.0, 48.0]` | 图标间距（默认中心间距 `48 + 18 = 66` DIP） |
| `motion.hover_preset` | `"glide_zoom"` | 6 套枚举 | `glide_zoom` / `bounce` / `wave` / `fluid_press` / `glow` / `perspective`；未知值回退默认 |
| `motion.launch_preset` | `"glide_launch"` | 4 套枚举 | `glide_launch` / `triple_bounce` / `ripple_launch` / `pulse_launch`；未知值回退默认 |
| `motion.max_scale` | `1.65` | `[1.05, 3.50]` | 最大放大倍率（新默认用于新配置及恢复默认，保留既有用户配置） |
| `motion.range_slots` | `2.5` | `[0.5, 8.0]` | 影响半径槽位数（默认 `2.5 × 66 = 165.0` DIP） |
| `motion.hover_ms` | `180` ms | `[80, 400]` | 以 `180 ms` 为基准等比例缩放全部悬停预设时间常数（含 `Glide Zoom` 的 `30/45/12 ms`） |
| `motion.elasticity` | `0.75` | `[0.0, 1.0]` | 决定弹簧阻尼比 `zeta = (1.0 - 0.4 * elasticity).clamp(0.35, 1.0)` |
| `motion.enabled` | `true` | `bool` | 设为 `false` 时全局禁用视觉动效 |
| `motion.respect_reduced_motion` | `true` | `bool` | 跟随 Windows「动画效果」辅助功能设置 |

- 沿用 `CONFIG_VERSION = 6`，无需新增配置迁移；已保存用户的 `max_scale`、`range_slots` 和 `hover_ms` 原样保留。

- `behavior.magnification = false` 仅关闭悬停层；`behavior.launch_animation = false` 仅关闭启动时间轴。
- **v1 → v2 → v3 → v4 迁移**：`dock-storage` 在 `serde_json::Value` 层将旧版 `behavior.{magnification_factor, magnification_range, stiffness, damping}` 转换为 `motion.{max_scale, range_slots, hover_ms, elasticity}`（保留未知字段），v3 为 `items[]` 推断持久化 `launch_type`，v4 将旧版 `appearance.frosted_glass` 迁移为 `appearance.background_style`。

---

## 2. 五层动效引擎架构

`MotionEngine` 完全位于 `dock-core`（零 `unsafe`、无操作系统依赖），内部以平行连续切片（`item_ids` / `item_states` + `item_index`）维护状态，每帧仅推进一次并跳过静止弹簧与无启动时的邻位计算，产出统一的 `MotionSnapshot` 供布局（全 `1.0` 时走 `all_unit` 快路径）、绘制与休眠判定共享。

```mermaid
flowchart TD
    In1["鼠标指针 / 点击事件"] --> Engine
    In2["LauncherService 启动回调"] --> Engine
    In3["WindowTracker 窗口确认/关闭"] --> Engine

    subgraph Engine["MotionEngine (crates/dock-core/src/motion/)"]
        Hover["1. Hover 层\nGlideZoom / Bounce / Wave /\nFluidPress / Glow / Perspective"]
        Press["2. Press 层\n按压 0.94× / 释放 1.02×→1.00×\nBounceDouble / GlowWave 彩蛋"]
        Launch["3. Launch 层\n4 套启动时间轴 + 邻位推开\nWaiting(12s) / Settling(140ms)"]
        Status["4. Status 层\n等待呼吸点 / 运行圆点准入"]
        Compose["5. Compose 合成层\n独立通道合并 → 每图标 IconMotion"]

        Hover --> Compose
        Press --> Compose
        Launch --> Compose
        Status --> Compose
    end

    Compose -->|"MotionSnapshot (含 LayoutMode)"| Layout["FrameLayout (Stretch 横向拉伸 / FixedCapsule 静态底板)"]
    Layout --> Frame["DockScene → DockFrame (DrawCommand + HitShape)"]
    Frame --> Backend["DockPresenter (tiny-skia CPU 或 D3D11/D2D/DComp GPU)"]
```

### 合成通道规则（`motion/compose.rs`）

- **缩放**：`launch` 播放期间由启动层独占局部缩放，其余时刻取 `press.scale * launch.scale`，最终截断在 `[0.20, 3.0]`，再叠加布局层的 `layout_scale`（`[1.0, 3.5]`）。
- **位移**：`offset_y = clamp(hover_lift + press.offset_y + launch.offset_y, -16 DIP, +16 DIP)`；`offset_x = clamp(neighbour_nudge, -16 DIP, +16 DIP)`。
- **光晕与涟漪**：`glow = max(hover, press, launch)`（`[0, 1]`）；`ripple = launch.ripple.or(press.ripple)`（启动光环优先）。
- **状态点优先级**：Status 层最后叠加，任何缩放、位移、光晕或涟漪均不可覆盖等待点或运行点；按压/启动/等待期间自动隐藏运行圆点。
- **不中断语义**：启动时间轴一旦开始，鼠标离开、悬停切换或中途切换预设都不会取消或重定向正在运行的启动动效；重复点击重启同一启动时间轴，不叠加多个时间轴。

---

## 3. `Glide Zoom` 连续放大场与横向拉伸布局

`crates/dock-core/src/magnification/` 实现 Apple 风格的连续指针放大场，并通过 `MotionSnapshot.layout_mode` 区分两种布局模式：

- `LayoutMode::Stretch`（`Glide Zoom`）：保留静态槽位锚点与独立稳态坐标映射，计算整排图标新增总宽度，保持间距、内边距、高度、圆角和底边位置不变，将新增宽度均分至 Dock 两侧实时横向拉伸。
- `LayoutMode::FixedCapsule`（其余 5 套悬停预设）：保留原有静态底板宽度与按分隔线划分的 `reflow_group()` 分组防挤压逻辑。

```mermaid
flowchart LR
    Cursor["最新鼠标 X\n(单帧统一采样)"] --> Map["稳态边缘补偿映射\nCoordinateMapCache\nO(log n) partition_point"]
    Map --> Focus["共享焦点 & 整体进度\nfocus τ = 12ms · 进入 τ = 30ms · 退出 τ = 45ms\n(按 hover_ms / 180ms 等比缩放)"]
    Focus --> Weight["Smoothstep 权重\nu = clamp(1 - |fx - a_i| / R, 0, 1)\nw = u²(3 - 2u)"]
    Weight --> Target["目标倍率\ntarget = 1 + (Smax - 1) · progress · w"]
    Target --> Stretch["FrameLayout::compute_reusing_with_mode\nO(n) 两遍前缀累加\n底板居中向两端拉伸 · 分隔线随队列移动"]
```

- **默认参数与理论值**（7 图标、`48 DIP` 图标、`18 DIP` 间距、`14 DIP` 内边距、`1.65×`、`2.5` 槽）：静止底板 `472 × 76 DIP`；悬停中央图标时中心 `79.2`、第一邻位 `68.2`、第二邻位 `51.2`、底板宽约 `550.12 DIP`（两侧各延伸约 `39.06 DIP`），高度 `76 DIP`、间距 `18 DIP`、内边距 `14 DIP` 保持恒定。
- **分隔线连续性**：分隔线保持自身尺寸，参与 `O(n)` 前缀累加随队列横向移动；鼠标经过分隔线时不再抑制 `Glide Zoom`，保持相邻图标的连续放大。
- **稳态边缘坐标补偿**：`CoordinateMapCache` 按静态几何构造视觉中心→锚点中心映射（含首尾外扩补偿节点），绝不使用上一帧移动后的图标中心反复求解。窗口空间不足时（例如 `3.5×` 极限放大）按统一 `stretch_fraction` 等比例限制新增宽度，保证不重叠、不裁切、不越界。
- **离开、续接与拖拽退让**：指针离开横向/纵向感应带后保留 `focus_x`，整体 `progress` 按 `exit_tau = 45 ms × time_scale` 平滑归零并在收敛后清空 `focus_x`；拖拽启动后设置 `drag_active`，放大场平滑退让交由拖拽重排弹簧控制。
- **减少动态效果**：当 `motion.enabled = false` 或系统关闭动画且 `respect_reduced_motion = true` 时，放大控制器立即归 `1.0` 且 `layout_mode` 回到静止 `dock_base`。

---

## 4. 悬停与启动预设规格

### 4.1 6 套悬停预设

全部悬停预设的时长按 `time_scale = hover_s / 0.180`（不再被 `0.5..=2.5` 截断，覆盖 `80..=400 ms`）等比缩放；弹簧刚度按 `omega = 3.912 / (zeta * duration)` 动态推导并限制在 `[80.0, 6000.0]`。

| 预设 | 枚举值 | 核心表现与数学公式 | 默认时间 |
| --- | --- | --- | --- |
| **Glide Zoom**（默认） | `glide_zoom` | 全 Dock 连续横向拉伸：共享焦点 + 稳态边缘补偿 + smoothstep 权重 + `O(n)` 前缀累加 | 进入 `30 ms` / 退出 `45 ms` / 焦点 `12 ms`（按 `hover_ms / 180` 缩放） |
| **Bounce** | `bounce` | 悬停图标向上跃起 `10 × (max_scale - 1)` DIP（弹簧回弹）；点击附带 520 ms `BounceDouble` 双跳彩蛋 | 跃起 `300 ms` 弹簧 / 退出 `hover_s × 0.78` |
| **Wave** | `wave` | 从悬停槽位向两侧阶梯传播；延迟 `min(40ms, 260ms / (n - 1))`；权重按 `smoothstep` 衰减 | 传播 `260 ms` / 上升 `120 ms` / 衰减 `220 ms` |
| **Fluid Press** | `fluid_press` | 悬停轻鼓 `1 + 0.04 × (max_scale - 1)`（1.35× 下约 `1.014×`）；重点在按压：`75 ms` 压至 `0.94×`，释放 `220 ms` 经 `1.02×` 回落 `1.00×` | 按下 `75 ms` / 释放 `220 ms` |
| **Glow** | `glow` | 边缘柔光进入，悬停期按 `0.93 + 0.07 × cos(2πt / 2.4)`（`0.86..=1.00`）呼吸；点击附带 `420 ms` `GlowWave` 光环 | 进入 `180 ms` / 呼吸周期 `2.4 s` / 点击光环 `420 ms` |
| **Perspective** | `perspective` | 依据指针相对图标中心偏移计算 `±5°` 仿射倾斜并按距离权重衰减；离开平滑回正 | 倾斜弹簧 `200 ms` |

- `Bounce` 搭配 `Triple Bounce` 或 `Glow` 搭配 `Ripple Launch` 时，Press 层彩蛋自动退让，避免与启动时间轴叠加重复特效。

### 4.2 4 套启动预设与状态机

以鼠标释放为 `T = 0`，第一段从当前按压倍率平滑插值至首个关键帧（消除 `0.94 → 1.00` 跳变）。

| 预设 | 枚举值 | 关键帧（倍率相对布局基底） | 总时长 | 邻位推开（第一 / 第二邻位） |
| --- | --- | --- | --- | --- |
| **Glide Launch**（默认） | `glide_launch` | `0ms` 按压值 → `100ms (1.16×, -8 DIP)` → `210ms (1.04×, -2 DIP)` → `340ms (1.00×, 0)` | `340 ms` | `0.025D` / `0.010D`（`100ms` 峰，`340ms` 归零） |
| **Triple Bounce** | `triple_bounce` | `0ms` 按压值 → `100ms 1.15×` → `230ms 0.97×` → `350ms 1.04×` → `520ms 1.00×` | `520 ms` | `0.018D` / `0.007D`（`300ms` 归零） |
| **Ripple Launch** | `ripple_launch` | `0ms 1.00×` → `120ms 1.06×` → `420ms 1.00×`；蓝紫光环半径 `0.5D → 1.8D`、线宽 `2.5 → 0.5 DIP`、透明度 `0.55 → 0` | `420 ms` | 无 |
| **Pulse Launch** | `pulse_launch` | `0ms (1.00×, glow 0)` → `120ms (1.10×, 0.90)` → `240ms (1.03×, 0.45)` → `400ms (1.00×, 0)` | `400 ms` | 无 |

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Running: begin_launch(animate=true)
    Idle --> Waiting: begin_launch(animate=false 且未确认窗口)
    Running --> Idle: 时间轴结束 且 WindowTracker 已确认窗口
    Running --> Waiting: 时间轴结束 且尚未检测到窗口
    Running --> Settling: 启动失败（捕获当前 scale/offset_y，140ms 平滑回中）
    Settling --> Idle: 140ms 回落结束
    Waiting --> Idle: WindowTracker 确认窗口 / 启动失败 / 12s 超时
```

- **等待呼吸点**位于图标下方，直径为 `4 DIP`，以 `1.0 s` 周期在 `0.55..=1.00` 之间改变透明度。关闭全局动画或启用减少动态效果后，透明度固定为 `0.75`。隐藏运行指示点时跳过绘制。没有其他连续动效时，静态或隐藏的等待点只在最近的等待截止时间唤醒一次，最长等待 12 秒。
- **运行状态唯一来源**：`LauncherService` 成功仅表示进程投递成功，不会结束 `Waiting` 或点亮运行点；必须由 `WindowTracker` 检测到匹配顶层窗口后点亮。

---

## 5. 刷新率检测、帧调度与分阶段空闲回收

- **刷新率获取顺序**（`crates/dock-platform-windows/src/monitor.rs`）：
  1. `EnumDisplaySettingsW(ENUM_CURRENT_SETTINGS).dmDisplayFrequency`（`> 1`）；
  2. `DwmGetCompositionTimingInfo(None).rateCompose`（`>= 20 Hz`）；
  3. 兜底 `60 Hz`。
- **帧调度器**（`app/src/render_loop.rs`）：
  - 主路径通过 `CreateWaitableTimerExW(..., CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, ...)` 接入主循环 `MsgWaitForMultipleObjectsEx`，首帧从空闲唤醒时立即触发（零延迟），后续按 `Instant` 单调时钟对齐刷新周期并跳过过期时隙。
  - 若创建、设置或等待高精度定时器失败，自动回退至 `SetTimer(hwnd, TIMER_FRAME=1, ...)`。
  - 单帧步长上限 `34 ms`；DPI 或显示器变化由 `wndproc` 标记后在消息循环间隙统一重排，保留原 HWND 与 Z 序。
- **分阶段空闲回收**由 `app/src/app/render.rs` 调度。动效收敛并提交最终静止帧后停止 `FrameScheduler`，后台运行点刷新不会重置倒计时。
  - 空闲 **5 秒**后清理辅助缓存，保留画布，释放 D2D 临时资源和过期纹理弱引用。
  - 空闲 **15 秒**后释放画布并调用 `DockPresenter::trim_idle()`。
  - 持续隐藏 **60 秒**且仍空闲时清空图标缓存。再次显示时请求当前可见范围和相邻图标。
  - 后两次回收仅在窗口隐藏、不可见或系统内存负载达到 80% 时尝试 `EmptyWorkingSet()`，两次尝试至少间隔 60 秒。

---

## 6. CPU / GPU 混合呈现、输入掩码与单向回退

```mermaid
flowchart TD
    Frame["DockFrame (commands + hit_shapes + interactive_dock_backdrop)"] --> Decide{"gpu_acceleration == true\n且 !gpu_blocked\n且 GLIDE_DOCK_RENDERER != cpu ?"}
    Decide -->|"否 (默认 CPU)"| CpuPath["tiny-skia 渲染至复用 Pixmap\n→ LayeredSurface::present()"]
    Decide -->|"是 (可选 GPU)"| GpuInit{"GpuSurface 已初始化?"}
    GpuInit -->|"否"| CreateGpu["创建 D3D11 硬件设备 (无 WARP)\n+ DXGI Flip-Sequential 2 缓冲\n+ Direct2D Context + DirectComposition Visual"]
    GpuInit -->|"是"| DrawGpu["D2dPainter 执行 8 类 DrawCommand\n(懒加载高斯模糊效果 + Weak 代数纹理缓存)"]
    CreateGpu -->|"成功"| DrawGpu
    CreateGpu -->|"失败"| Fallback["置 gpu_blocked = true\n卸载 DirectComposition 视觉对象"]
    DrawGpu --> Present["Present(0, DXGI_PRESENT_DO_NOT_WAIT)"]
    Present -->|"DXGI_ERROR_WAS_STILL_DRAWING"| Busy["返回 Submission::Busy\n渐进退避有限重试（超预算回退 CPU）"]
    Present -->|"成功"| InputMask["InputMask 行扫描差分\n→ UpdateLayeredWindowIndirect 脏区更新\n+ DirectComposition Commit"]
    Present -->|"设备丢失 / 错误"| Fallback
    Fallback --> CpuPath
```

关键实现细节：

- **默认 CPU，按需切换 GPU**：`appearance.gpu_acceleration` 默认 `false`；在设置中心“外观”页切换时实时生效，无需重启。由 GPU 切回 CPU 时先完成一帧 CPU `UpdateLayeredWindow` 提交后再释放 `GpuSurface`，避免闪白/闪烁。
- **D2D 懒初始化与缓存**（`app/src/presenter/d2d.rs`）：阴影离屏上下文与高斯模糊效果（`shadow_context`、`shadow`）均为延迟按需创建；探测并优先使用 `DXGI_FORMAT_R8G8B8A8_UNORM` 直传以省略像素重排（不支持时自动回退 BGRA 字交换）；位图纹理缓存使用 `Arc` 指针 + `Weak<Pixmap>` 双重校验并每 64 帧巡检清理；临时上传缓冲保留上限为 `256 KiB`；缩放/倾斜图标采用 `HIGH_QUALITY_CUBIC` 插值。
- **输入掩码透明穿透**（`app/src/presenter/mask.rs`）：GPU 模式下 `InputMask` 按行合并 `hit_shapes` 扫描区间并与上一帧差分，仅对变更边界矩形调用 `UpdateLayeredWindowIndirect`，命中区写 `alpha = 1`、阴影/透明区写 `alpha = 0` 实现跨进程点击穿透；几何未变化帧完全跳过扫描。
- **统一几何与提交后同步**：`FrameLayout.dock` 输出当前帧真实动画底板矩形，`DockGeometry.dock_base` 保留静态参考（供自动隐藏/边缘唤醒区域使用）。CPU、GPU、原生玻璃、液态玻璃、纯透明模式与 Snap 边框共享 `snapped_dock_bounds(layout.dock)`；仅在 `Submission::Presented` 成功后更新 `hit_shapes`、`presented_dock_bounds`、`GlassBackdrop`（纯横向拉伸走 `sync_native_glass_bounds_for` 而不移动主 Dock 窗口）与 `self.layout`，`Busy` / `Failed` 帧保持上一帧状态不变。
- **输入合并与无效帧跳过**：帧循环活跃时，高频 `WM_MOUSEMOVE` 合并至 `pending_mouse_move`，每帧开头及点击/滚轮前仅消费最新坐标；分离 `snapshot.active` 与 `snapshot.changed`（叠加 `layout.dock`/`layout.icons` 差异），静止或无视觉变化帧记为 `FrameOutcome::Skipped` 并跳过重复提交。
- **CPU 常态图标栅格缓存**：`Renderer::render_frame_into` 维护有界 `IconRasterCache`（最多 128 项 / 6 MiB，`Weak<Pixmap>` + `Arc::ptr_eq`，随 `RenderCaches::trim()` 释放），仅缓存非倾斜常态/缩小图标并通过零分配预乘 `blit_pixmap_region` 直接贴图；放大与倾斜图标保持 `FilterQuality::Bilinear`，GPU `D2dPainter` 继续保留单份全分辨率纹理与 `HIGH_QUALITY_CUBIC`。
- **原生玻璃与液态玻璃拉伸优化**：
  - `GlassBackdrop` 缓存 `last_corner` 与 `lens_scan_bounds`（覆盖 `dock_max_stretch_screen_rect()`），`sync_live_lens` 按最大拉伸范围枚举一次背景窗口，`update_animated_bounds` 与仅变更边界的更新直接复用 `cached_lens_sources`，避免拉伸期间逐帧 `EnumWindows`。
  - 液态玻璃壁纸预取覆盖 `max_stretched_dock` 范围（宽度变化期间不重新采集壁纸）；`LiquidOverlaySlices` 与 `GlintCache` 键去除宽度并采用 3 分片（左端帽 / 跳过透明行的可拉伸中段 / 右端帽）；`LiquidRefractedBand` 预模糊并预折射直边中段，配合 `DrawCommand::Bitmap.src_rect` / `bitmap_region` 与单条目 `LiquidCapsCache` 仅按需重算两端小圆角（实测 DPI `1.0..=2.0` 与整张 `refract_backdrop` 逐像素最大通道差 `<= 1`）。
- **六档背景材质**：`frosted`、`crystal` 与 `liquid_glass`（回退或实时窗口折射时）使用 `GlassBackdrop` 位于主 Dock 下方；无原生毛玻璃时分别降级为 `translucent` / `clear_glass`；`clear_glass` 与 `translucent` 绘制无边框无投影着色；`transparent` 通过 `interactive_dock_backdrop` 与 `InputMask` 保留隐形热区。
- **静止期设备丢失恢复**：收到 `WM_PAINT` 时 `recover_on_paint()` 检查 D3D 设备与 DirectComposition 状态，失效则触发单向回退并安排 CPU 重绘。

---

## 7. 验证与性能对照方法

### 7.1 自动化测试与离线预览

```powershell
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets --profile ci -- -D warnings
cargo test --locked --workspace --profile ci
cargo run --locked -p glide-dock -- --selftest
cargo run --locked -p glide-dock -- --render-preview preview
```

- 离线预览图 `preview/15-motion-*.png` 至 `preview/24-launch-*.png` 直接采样实时 `MotionEngine`，覆盖 6 套悬停峰值与 4 套启动关键帧。

### 7.2 环境变量诊断与故障注入

| 环境变量 | 生效范围 | 用途 |
| --- | --- | --- |
| `RUST_LOG=info` / `debug` | 全构建 | 输出渲染后端切换、回退原因与空闲回收日志 |
| `GLIDE_DOCK_RENDERER=cpu` | 全构建 | 优先于 `config.json`，强制走 `tiny-skia` CPU 渲染 |
| `GLIDE_DOCK_GPU_TEST_FAULT` | 仅 Debug | 支持 `init`（初始化失败）、`present`（首帧后提交失败）、`busy`（首次提交返回队列繁忙）、`busy_all`（持续繁忙触发退避与 CPU 回退） |
| `GLIDE_DOCK_FRAME_STATS=1` | 全构建 | 动效收敛时输出直方图统计（10,001 桶、0.1 ms 精度）：`wakes`、`submitted`、`busy`、`fps`、`p95_ms` 与 `cpu_ms_per_frame` |
| `GLIDE_DOCK_FRAME_STATS=posted` | 仅 Debug | 开启统计并禁用 `TrackMouseEvent`，供固定轨迹投递 `WM_MOUSEMOVE` / `WM_MOUSELEAVE` 压测 |

#### 帧统计口径

- `p95_ms`、`p99_ms` 和 `longest_interval_ms` 统计相邻成功提交之间的时间。直方图以 0.1 ms 为一档，最长间隔保留实际测量值。
- `longest_frame_ms` 和 `over_budget_ratio` 统计帧回调耗时及超过当前刷新周期的回调比例。连续失败峰值 `peak_failures` 在成功提交后重新计数，队列繁忙单列为 `busy`。
- `glass_rebuild_ms` 累计本轮原生玻璃准备时间。`texture_requests`、`texture_hit_rate` 和 `texture_upload_bytes` 记录 Direct2D 位图缓存的访问量、命中率和上传字节数。
- 每轮对照使用同一硬件、配置、窗口位置和 Release 构建参数。先记录 60、120、144、165、180、240 Hz 下的实际刷新率和 100% 至 200% 缩放，再分开测量 CPU、GPU 和故障恢复。未实测的组合单独标记。

同机运行以下离屏基准时，`perf_baseline_microbench` 保留历史画布，`perf_viewport_microbench` 使用 3840 像素工作区、125% 缩放和 20、50、100、200 个图标。超出容量后每五帧滚动三项。`perf_glint_reuse` 在五档缩放下各采样 500 次，比较强制重新生成直线区域高光与复用纹理的开销。该测试不含桌面合成和 GPU 提交。

```powershell
cargo test --locked -p dock-render --release --lib -- --ignored --test-threads=1 --nocapture perf_
```

### 7.3 性能验收门槛与实机基线

验收标准（同机 20 图标、2× 放大、连续扫动 30 秒）：GPU 成功提交率 `>= 90%`、P95 提交间隔 `<= 1.5` 个刷新周期、每成功帧进程 CPU 耗时较 CPU 渲染降低 `>= 25%`、最终静止帧后无动画唤醒。

#### 2026-11-21 实机记录

测试环境：Windows 11 x64（build 26300）、RTX 4060 Ti、单台 2560×1440 显示器、125% 缩放；Debug 构建、20 图标、2× 放大、关闭毛玻璃、固定轨迹投递 `WM_MOUSEMOVE` 30 秒：

| 显示器刷新率 | GPU 成功提交（帧/秒） | GPU 提交间隔 P95（ms） | 每成功帧进程 CPU 耗时（CPU → GPU，ms） |
| ---: | ---: | ---: | ---: |
| 60 Hz | 60.00 | 17.0 | 28.40 → 0.95 |
| 120 Hz | 120.00 | 8.8 | 29.23 → 1.47 |
| 144 Hz | 144.00 | 7.2 | 29.01 → 0.13 |

- 三档均达成目标，静止后 2 秒观察期零动画唤醒；Release 构建在三种层级 × 毛玻璃开关 6 种组合下通过 `125% → 150% → 125%` DPI 切换与独立进程点击穿透验收。
- Windows 10 1809+ 实机兼容验收持续跟进中。

#### 2026-12-19 CPU 离屏渲染与动效复测

基线取自加入同一微基准的 `20acba0`，对照为 `4e79359` 加本轮修复。在 Windows 11 x64（build 26300）上交替运行两份 Release 构建各 3 轮。每轮每档 500 帧，缩放 125%。表中每轮数字为单帧动效、场景准备和 CPU 渲染的合计平均耗时（毫秒），降幅按两组中位数计算。

```powershell
cargo test --locked -p dock-render --release -- --ignored --nocapture perf_baseline_microbench
```

| 图标数量 | 基线三轮 | 修复后三轮 | 中位数变化（ms） | 降幅 |
| ---: | --- | --- | ---: | ---: |
| 10 | 1.258 / 1.199 / 1.185 | 1.166 / 1.142 / 1.127 | 1.199 → 1.142 | 4.8% |
| 30 | 3.336 / 3.395 / 3.299 | 3.234 / 3.185 / 3.136 | 3.336 → 3.185 | 4.5% |
| 60 | 6.714 / 6.786 / 6.657 | 6.415 / 6.332 / 6.328 | 6.714 → 6.332 | 5.7% |
| 100 | 11.223 / 11.156 / 11.112 | 10.864 / 10.984 / 10.846 | 11.156 → 10.864 | 2.6% |

本次复测未复现此前报告的约 50% 降幅。离屏测试使用合成图标和固定轨迹，耗时受系统负载影响，不能据此推算桌面帧率、GPU 提交延迟、内存或功耗。

另用单个等待中的应用模拟 180 Hz 下的 12 秒。全局动画开启、启动动画与运行指示点均关闭时，`MotionSnapshot.active` 为真的次数从修复前的 2160 次降为 0 次，并返回 12 秒截止时间。重新开启运行指示点后，可见的呼吸动画仍能正常调度。

#### 2026-12-19 Windows 桌面短测

Windows 11 x64 build 26300，RTX 4060 Ti，单屏 2560×1440，125% 缩放。按本节固定轨迹方法运行 Debug 构建。每档先后运行 GPU 与 CPU 各 30 秒，使用 20 个应用、2× 放大和极简半透背景。每档 GPU 提交成功率均为 100%，收敛后 2 秒内两种渲染路径均未记录额外动画唤醒。

| 实际刷新率 | GPU 提交帧率 | GPU 提交间隔 P95（ms） | 每成功帧进程 CPU 耗时（软件渲染 → GPU，ms） |
| ---: | ---: | ---: | ---: |
| 60 Hz | 60.00 | 17.3 | 73.07 → 1.29 |
| 120 Hz | 120.00 | 9.0 | 75.22 → 1.22 |
| 144 Hz | 144.00 | 7.6 | 75.12 → 1.08 |
| 180 Hz | 180.00 | 6.2 | 75.97 → 1.35 |

Debug 软件渲染约 12 帧/秒。另用 Release 在 180 Hz 下交替测 v0.6.6 与当前工作区，每轮扫动 6 秒。前两轮完整配对均达到约 180 帧/秒。第三轮新版因实际光标离开而被分为单帧记录，排除该轮配对。提交间隔不代表显示器实际呈现时间。

在相同的独立冷缓存、晶透玻璃、GPU、始终置顶条件下，各运行一个 Release 进程，保持鼠标在 Dock 外，显示后采样至 16.6 秒。对比基线为已安装的 v0.6.6 的副本。500 条目时，旧版窗口宽 10,905 像素，新版通过可滚动视口将宽度限制在 2,478 像素。

| 进程内存指标（MiB） | v0.6.6 | v0.6.7 工作区 |
| --- | ---: | ---: |
| 20 条目，10 秒私有工作集 | 18.62 | 18.78 |
| 20 条目，16.6 秒私有提交量 | 64.02 | 64.60 |
| 500 条目，峰值总工作集 | 165.77 | 76.67 |
| 500 条目，16.6 秒私有提交量 | 125.11 | 66.59 |

500 条目的峰值总工作集下降 53.8%。20 条目时未观察到常驻私有内存降低 15% 的目标。旧版在 15 秒附近整理工作集，20 条目时私有工作集瞬间降至 0.08 MiB，而私有提交量仍为 64.02 MiB，因此单列整理前和整理后的不同指标。

另用 20 个目录、智能隐藏和晶透玻璃测量新版可见空闲状态。5、15、60 秒的私有工作集依次为 18.53、17.82、17.55 MiB。第 15 到 60 秒的进程 CPU 时间增加 0.078125 秒，按 16 个逻辑处理器折算的整机占比为 0.011%。短测无法判断长期趋势或实际能耗。

在无其他 Dock 实例时，可从仓库根目录运行以下命令。默认测量 24 小时，使用隔离配置并占用单实例名额。加 `-Cpu` 可测软件渲染。CSV 与日志保存在 `target/idle-measurements` 下，分析时应核对窗口可见性、交互记录和系统睡眠时间。

```powershell
cargo build --locked --release -p glide-dock
pwsh -File scripts/measure-dock-idle.ps1 -DurationSeconds 86400
```

#### 2026-12-27 Apple 风格横向拉伸重构实测（Release）

测试环境：Windows 11 x64（build 26300）、180 Hz 显示器；`perf_continuous_sweep_microbench` 在 DPI `1.25`、`48 DIP` 图标、`18 DIP` 间距、`1.65× / 2.5` 槽参数下执行 500 帧正弦连续往返扫动（`180 Hz` 步长），每组运行 3 轮取单帧总耗时中位数（ms）。

| 材质 | 图标数 | P0 基线中位数 | P1 后（P3 前）中位数 | P3 优化后三轮 | P3 后中位数 | 较 P3 前降幅 | 较 P0 降幅 |
| --- | ---: | ---: | ---: | --- | ---: | ---: | ---: |
| `translucent` | 10 | 0.776 | 0.794 | 0.528 / 0.571 / 0.548 | 0.548 | -31.0% | -29.4% |
| `translucent` | 30 | 2.023 | 2.049 | 0.979 / 1.066 / 1.023 | 1.023 | -50.1% | -49.4% |
| `translucent` | 60 | 3.902 | 3.955 | 1.670 / 1.858 / 1.679 | 1.679 | -57.5% | -57.0% |
| `translucent` | 100 | 6.560 | 6.626 | 2.696 / 2.720 / 2.641 | 2.696 | -59.3% | -58.9% |
| `liquid_glass` | 10 | 1.432 | 7.407 | 0.895 / 0.835 / 0.837 | 0.837 | -88.7% | -41.5% |
| `liquid_glass` | 30 | 3.973 | 13.004 | 1.537 / 1.496 / 1.507 | 1.507 | -88.4% | -62.1% |
| `liquid_glass` | 60 | 7.874 | 17.761 | 2.534 / 2.574 / 2.572 | 2.572 | -85.5% | -67.3% |
| `liquid_glass` | 100 | 13.089 | 18.291 | 3.989 / 4.029 / 4.067 | 4.029 | -78.0% | -69.2% |

- 30 与 60 图标档均明显超过 15% 的 CPU 离屏降幅目标；`perf_baseline_microbench`（1 轮 Release，DPI `1.25`）亦从 `0.678 / 1.928 / 3.758 / 6.460 ms` 降至 `0.577 / 0.999 / 1.687 / 2.621 ms`（10 / 30 / 60 / 100 图标）。
- 隐藏窗口提交基准 `perf_hidden_dock_submissions`（Release、20 图标、2× 放大、液态玻璃、各 30 秒、`hz=180`、`dpi=1`）：
  - CPU（`gpu=false`）：`submitted=5401`、`busy=0`、`failed=0`、`submit_rate=1.0000`、`p95_ms=6.654`、`p99_ms=7.242`。
  - GPU（`gpu=true`）：`submitted=4443`、`busy=958`、`failed=0`、`submit_rate=0.8226`、`p95_ms=16.599`、`p99_ms=17.306`、`texture_hits=16348/17774`、`upload_bytes=68134928`。
- 上述隐藏窗口测试不含可见窗口 DWM 实际扫描输出；实机桌面可见窗口下 60 / 120 / 144 / 180 Hz 及 100%～250% DPI 的交互手感与 GPU `busy` 占比仍需在目标显示设备上另行复测（本次已通过单元/几何测试覆盖 100%～250% DPI 与 3.5× 极限放大）。
- 另注：当前工作区中未触及的 `crates/dock-platform-windows/src/snap_backdrop.rs:165` 存在一条 `clippy::chunks_exact_to_as_chunks`（Rust 1.99）诊断，已保持原样未改动该未跟踪文件。
