# Dock 动效、帧调度与渲染管线

本文档说明 Glide-Dock 的五层动效引擎、`Glide Zoom` 连续放大场、高精度帧调度机制，以及 `DockFrame` 驱动的 CPU（`tiny-skia`）与可选 GPU（D3D11 + Direct2D + DirectComposition）双后端呈现与回退设计。

**核心实现位置**：

- 五层动效引擎：`crates/dock-core/src/motion/{mod,tuning,hover,press,launch,status,compose}.rs`
- 连续放大场：`crates/dock-core/src/magnification/{mod,anchors,controller,influence,settings,smoothing}.rs`
- 布局与分隔线分组重排：`crates/dock-core/src/layout.rs`、`crates/dock-core/src/animation.rs`
- 配置模型与 Schema v4：`crates/dock-core/src/models.rs`、`crates/dock-storage/src/lib.rs`
- 共享绘制命令与命中几何：`crates/dock-render/src/{frame,scene,painter,shadow,cache}.rs`
- GPU/CPU 呈现、输入掩码与回退：`app/src/presenter/{mod,gpu,d2d,mask}.rs`
- 帧调度与刷新率查询：`app/src/render_loop.rs`、`crates/dock-platform-windows/src/monitor.rs`
- 帧统计与设置接线：`app/src/app/{render,frame_stats,settings}.rs`、`settings-ui/ui/pages/motion.slint`

---

## 1. 配置模型与默认参数

`config.json` 当前 Schema 版本为 `CONFIG_VERSION = 4`，与动效和渲染直接相关的配置项如下（数值经 `DockConfig::normalize()` 做 `is_finite()` + 区间截断）：

```json
{
  "version": 4,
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
    "max_scale": 1.35,
    "range_slots": 1.7,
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
| `motion.max_scale` | `1.35` | `[1.05, 3.50]` | 最大放大倍率 |
| `motion.range_slots` | `1.7` | `[0.5, 8.0]` | 影响半径槽位数（默认 `1.7 × 66 = 112.2` DIP） |
| `motion.hover_ms` | `180` ms | `[80, 400]` | 仅作用于非 `Glide Zoom` 悬停预设（`0` 归一化为 `180`）；`Glide Zoom` 使用固定 `35/50 ms` |
| `motion.elasticity` | `0.75` | `[0.0, 1.0]` | 决定弹簧阻尼比 `zeta = (1.0 - 0.4 * elasticity).clamp(0.35, 1.0)` |
| `motion.enabled` | `true` | `bool` | 设为 `false` 时全局禁用视觉动效 |
| `motion.respect_reduced_motion` | `true` | `bool` | 跟随 Windows「动画效果」辅助功能设置 |

- `behavior.magnification = false` 仅关闭悬停层；`behavior.launch_animation = false` 仅关闭启动时间轴。
- **v1 → v2 → v3 → v4 迁移**：`dock-storage` 在 `serde_json::Value` 层将旧版 `behavior.{magnification_factor, magnification_range, stiffness, damping}` 转换为 `motion.{max_scale, range_slots, hover_ms, elasticity}`（保留未知字段），v3 为 `items[]` 推断持久化 `launch_type`，v4 将旧版 `appearance.frosted_glass` 迁移为 `appearance.background_style`。

---

## 2. 五层动效引擎架构

`MotionEngine` 完全位于 `dock-core`（零 `unsafe`、无操作系统依赖），每帧仅推进一次，产出统一的 `MotionSnapshot` 供布局、绘制与休眠判定共享。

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

    Compose -->|"MotionSnapshot"| Layout["FrameLayout (分隔线分组防挤压重排)"]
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

## 3. `Glide Zoom` 连续放大场与分组重排

`crates/dock-core/src/magnification/` 实现苹果式连续指针场：所有图标共享单一鼠标横坐标与各自**固定静态锚点**，绝不使用放大后的视觉中心作为输入，彻底消除重排反馈抖动。

```mermaid
flowchart LR
    Cursor["最新鼠标 X\n(单帧统一采样)"] --> Weight["Smoothstep 影响权重\nu = clamp(1 - |x - a_i| / R, 0, 1)\nw = u²(3 - 2u)"]
    Anchors["固定锚点 a_i\nDockGeometry::slot_centers()"] --> Weight
    Weight --> Target["目标倍率\ntarget = 1 + (Smax - 1) · w"]
    Target --> Smooth["指数平滑 (无过冲)\nalpha = 1 - exp(-dt / τ)\n放大 τ = 35ms · 缩小 τ = 50ms"]
    Smooth --> Reflow["FrameLayout::compute()\n按固定分隔线划分槽位组\n双向保序 reflow_group()"]
```

- **分隔线隔离与防溢出**：分隔线固定宽度 `12 DIP` 且保持 `layout_scale = 1.0`；其两侧图标按组独立执行左右双向平均 `reflow_group`，空间不足时对组内 `(width - base)` 同比例收缩，保持底部基准线与窗口尺寸稳定。
- **离开与续接**：指针离开感应带或移至分隔线时目标置为 `1.0`，按 `τ = 50 ms` 平滑衰减；恢复途中重新进入直接从当前值无缝续接。
- **减少动态效果**：当 `motion.enabled = false` 或系统关闭动画且 `respect_reduced_motion = true` 时，放大控制器立即归 `1.0`。

---

## 4. 悬停与启动预设规格

### 4.1 6 套悬停预设

非 `Glide Zoom` 预设的时长按 `time_scale = (hover_ms / 180.0).clamp(0.5, 2.5)` 等比缩放；弹簧刚度按 `omega = 3.912 / (zeta * duration)` 动态推导并限制在 `[80.0, 6000.0]`。

| 预设 | 枚举值 | 核心表现与数学公式 | 默认时间 |
| --- | --- | --- | --- |
| **Glide Zoom**（默认） | `glide_zoom` | 全 Dock 连续鼠标场：固定锚点 + smoothstep 权重 + 指数平滑，半径 `range_slots × (icon + spacing)`，无过冲 | 进入 `35 ms` / 退出 `50 ms`（固定） |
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

- **等待呼吸点**：图标下方直径 `4 DIP`，周期 `1.0 s` 余弦呼吸（透明度 `0.55..=1.00`）；减少动态效果时固定 `0.75`，仍保留 12 s 超时清理。
- **运行状态唯一来源**：`LauncherService` 成功仅表示进程投递成功，不会结束 `Waiting` 或点亮运行点；必须由 `WindowTracker` 检测到匹配顶层窗口后点亮。

---

## 5. 刷新率检测、帧调度与两阶段空闲回收

- **刷新率获取顺序**（`crates/dock-platform-windows/src/monitor.rs`）：
  1. `EnumDisplaySettingsW(ENUM_CURRENT_SETTINGS).dmDisplayFrequency`（`> 1`）；
  2. `DwmGetCompositionTimingInfo(None).rateCompose`（`>= 20 Hz`）；
  3. 兜底 `60 Hz`。
- **帧调度器**（`app/src/render_loop.rs`）：
  - 主路径通过 `CreateWaitableTimerExW(..., CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, ...)` 接入主循环 `MsgWaitForMultipleObjectsEx`，首帧从空闲唤醒时立即触发（零延迟），后续按 `Instant` 单调时钟对齐刷新周期并跳过过期时隙。
  - 若创建、设置或等待高精度定时器失败，自动回退至 `SetTimer(hwnd, TIMER_FRAME=1, ...)`。
  - 单帧步长上限 `34 ms`；DPI 或显示器变化由 `wndproc` 标记后在消息循环间隙统一重排，保留原 HWND 与 Z 序。
- **两阶段空闲回收**（`app/src/app/render.rs`）：
  - 动效收敛并提交最终静止帧后立即停止 `FrameScheduler`；
  - 连续空闲 **5 秒**（`TIMER_CACHE_TRIM`）：调用 `Renderer::trim_auxiliary_caches()`（保留主画布）与 `DockPresenter::trim()`（释放 D2D 临时阴影源、超大 staging 缓冲、过期纹理弱引用及 `IDXGIDevice3::Trim()`）；
  - 连续空闲 **15 秒**（`TIMER_IDLE_TRIM`）：调用 `Renderer::trim_caches()`（连同主画布一并释放）、`DockPresenter::trim()` 与 `EmptyWorkingSet()`。
  - 后台运行点刷新（`animate_background()`）不打断空闲回收倒计时。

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
    Present -->|"DXGI_ERROR_WAS_STILL_DRAWING"| Busy["返回 Submission::Busy\n下一帧时隙重试 (含最终静止帧)"]
    Present -->|"成功"| InputMask["InputMask 行扫描差分\n→ UpdateLayeredWindowIndirect 脏区更新\n+ DirectComposition Commit"]
    Present -->|"设备丢失 / 错误"| Fallback
    Fallback --> CpuPath
```

关键实现细节：

- **默认 CPU，按需切换 GPU**：`appearance.gpu_acceleration` 默认 `false`；在设置中心“外观”页切换时实时生效，无需重启。由 GPU 切回 CPU 时先完成一帧 CPU `UpdateLayeredWindow` 提交后再释放 `GpuSurface`，避免闪白/闪烁。
- **D2D 懒初始化与缓存**（`app/src/presenter/d2d.rs`）：阴影离屏上下文与高斯模糊效果（`shadow_context`、`shadow`）均为延迟按需创建；位图纹理缓存使用 `Arc` 指针 + `Weak<Pixmap>` 双重校验防止地址复用误命；缩放/倾斜图标采用 `HIGH_QUALITY_CUBIC` 插值。
- **输入掩码透明穿透**（`app/src/presenter/mask.rs`）：GPU 模式下 `InputMask` 按行合并 `hit_shapes` 扫描区间并与上一帧差分，仅对变更边界矩形调用 `UpdateLayeredWindowIndirect`，命中区写 `alpha = 1`、阴影/透明区写 `alpha = 0` 实现跨进程点击穿透；几何未变化帧完全跳过扫描。
- **六档背景材质**：`frosted`、`liquid_glass` 与 `crystal` 通过 `GlassBackdrop`（独立 `WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT` 窗口）将 `HostBackdropBrush` 接入 Direct2D `GaussianBlur`（`18×DPI` / `4×DPI` / `6×DPI`）+ `Saturation` 效果链位于主 Dock 下方，其中 `liquid_glass` 在前层胶囊内叠加顶亮底柔的内部曲面高光与镜面折射渐变描边，无原生毛玻璃时保留该高光/折射描边并在低浓度通透底色上绘制，`frosted` / `crystal` 分别降级为 `translucent` / `clear_glass`；`clear_glass` 与 `translucent` 直接绘制无边框无投影半透明着色；`transparent` 不绘制任何底框，并通过 `interactive_dock_backdrop`（CPU `alpha = 1`）与 `InputMask` 保留图标间隙的隐形交互热区。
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
| `GLIDE_DOCK_GPU_TEST_FAULT` | 仅 Debug | 支持 `init`（初始化失败）、`present`（首帧后提交失败）、`busy`（首次提交返回队列繁忙） |
| `GLIDE_DOCK_FRAME_STATS=1` | 全构建 | 动效收敛时输出直方图统计（10,001 桶、0.1 ms 精度）：`wakes`、`submitted`、`busy`、`fps`、`p95_ms` 与 `cpu_ms_per_frame` |
| `GLIDE_DOCK_FRAME_STATS=posted` | 仅 Debug | 开启统计并禁用 `TrackMouseEvent`，供固定轨迹投递 `WM_MOUSEMOVE` / `WM_MOUSELEAVE` 压测 |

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

### 7.4 液态玻璃（折射）对空闲门槛的例外

`liquid_glass` 自捕获屏幕做实时折射，**背景延迟不可接受**，因此启用且 Dock 可见时帧循环持续运行、逐帧捕获。
这使 §7.3 的「最终静止帧后无动画唤醒」**不适用于该材质**：静止时 `wakes` 必然非零，这是设计而非回归。
隐藏 Dock、自动隐藏收起或切换材质会立即停止捕获与帧循环，恢复零空闲开销。
其余材质（`frosted` / `crystal` / `clear_glass` / `translucent` / `transparent`）门槛不变。

测量协议：`GLIDE_DOCK_FRAME_STATS=1` 的直方图只在停帧收敛时输出，而折射材质不会自行停帧，
因此用 `behavior.auto_hide = true` 让自动隐藏触发收敛，读取可见期间的累计统计。

#### 2026-12-12 实机记录（Windows 11 build 26300、180 Hz、125% 缩放、8 图标、Debug、自动隐藏 3 s）

| 材质 | 渲染 | wakes | submitted | fps | p95_ms | cpu_ms_per_frame |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `liquid_glass` | CPU | 284 | 283 | 87.9 | 11.5 | 5.47 |
| `liquid_glass` | GPU | 408 | 407 | 126.4 | 11.5 | 2.69 |
| `frosted`（静止后） | CPU | 1 | 1 | — | — | — |
| `frosted`（悬停突发） | CPU | 39 | 38 | 180.2 | 6.0 | 1.23 |

结论与未达标项（如实记录，不静默放宽）：

- 折射在 `dock-render` 内以纯 Rust 执行，CPU 与 GPU 后端共用同一份实现，故 GPU 加速只降低图标/文字光栅化成本，
  不消除折射本身的 CPU 成本（5.47 → 2.69 ms/帧）。
- 60 Hz 屏（刷新周期 16.7 ms、门槛 25 ms）上 p95 11.5 ms 达标；**180 Hz 屏（门槛 8.3 ms）上 p95 与满帧均不达标**。
   remedy 是把折射搬到 Direct2D `CLSID_D2D1DisplacementMap`（API 已确认可用），而不是降低捕获频率——延迟不可接受。
- 持续捕获的常驻 CPU 约为单核 48%（CPU 路径）/ 34%（GPU 路径，按 fps×cpu_ms 估算），
  低配设备可能不流畅；设置页与托盘标签已就此提示用户。
