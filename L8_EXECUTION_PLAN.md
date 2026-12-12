# L8 执行计划（可交接给其他模型独立执行与验证）

> 本文件是自包含的执行交接单。执行者无需依赖 prior 对话即可按此实施并验证。
> 范围：Glide-Dock 代码审计遗留项 L8（架构/纵深防御/整洁）。L1（更新包签名）不在本计划内。
> L2–L7 已由前序工作完成并通过验证，本计划不重复改动它们。

---

## 0. 项目背景与硬约束（执行前必读）

- 项目：`D:\Project\Glide-Dock`，Windows 11 桌面 Dock。Rust workspace，edition 2024，`rust-version = "1.95"`，Windows-only。
- 工作区成员：`app`(glide-dock)、`settings-ui`(glide-settings)、`installer`(glide-setup)、`uninstaller`(glide-uninstall)、`crates/dock-core`、`crates/dock-render`、`crates/dock-storage`、`crates/dock-platform-windows`。
- 分层约束（见 `docs/CODING_STANDARDS.md`）：
  - `dock-core`：`#![forbid(unsafe_code)]`，仅依赖 serde，禁止 Win32/文件系统/图形库。
  - `dock-storage`、`dock-render`：零 `unsafe`，禁止 `windows` crate。
  - `dock-platform-windows`：Win32/COM 封装层，句柄一律 RAII。
  - 所有 crate `#![warn(missing_docs)]`，新增 pub 项必须配 rustdoc。
- 编码纪律：
  - 运行时代码与外部输入路径**禁止** `.unwrap()/.expect()/panic!()`（测试除外）。
  - 共享 Mutex 用 `dock_core::LockRecover::lock_recover()`。
  - 注释解释“为什么”，不解释“做什么”；默认不写注释。
  - 最小化改动，不破坏既有功能/接口协议/用户习惯；不随意删除功能或兼容性处理。
  - 不引入无理由的第三方依赖；不为通过编译而删测试或降低断言。
- **重要**：工作区存在用户未提交的图标缓存改动（`crates/dock-platform-windows/src/icons.rs`、`icon_cache.rs` 等）。执行者**不得**覆盖或重置这些改动；开始前后用 `git status`/`git diff` 确认。禁止 `git reset --hard`/`git checkout .`/`git clean`。
- 平台 shell 为 Git Bash（POSIX），非 cmd/PowerShell。

## 1. 验证门禁（每个任务完成后及最终都要跑）

```bash
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets --profile ci -- -D warnings
RUST_TEST_THREADS=1 cargo test --locked --workspace --all-features --profile ci
```

涉及渲染/动画/窗口改动时追加：

```bash
cargo run --locked -p glide-dock -- --selftest
GLIDE_DOCK_RENDERER=cpu cargo run --locked -p glide-dock -- --selftest
cargo run --locked -p glide-settings -- --selftest
cargo build --locked --workspace --release
```

- 任一命令失败必须修复后再继续，不得把未执行的检查描述为通过。
- `cargo audit` 若未安装则记录为未执行（CI 已含 audit job）。
- 基线参考：前序工作后全量测试为 **387 通过 / 0 失败 / 1 忽略**（dock-core 134、platform 84、render 35、storage 19、app 53、settings 6、installer 35、uninstall 21）。执行后测试数应 ≥ 387（新增测试只增不减）。

## 2. 任务清单（按推荐执行顺序）

每个任务独立可验证，建议逐个提交。行号为参考定位，执行时以实际代码为准（先 Read 再改）。

---

### 任务 L8-1：`StorageError` 携带 `#[source]`

**目标**：让 I/O 错误保留 `io::Error` 源，调用方可据 `ErrorKind` 区分重试，`error.source()` 可用。

**文件**：`crates/dock-storage/src/lib.rs`

**步骤**：
1. 将枚举变体
   ```rust
   Io { path: PathBuf, message: String }
   ```
   改为
   ```rust
   Io { path: PathBuf, #[source] source: std::io::Error }
   ```
   属性改为 `#[error("I/O error on {path}: {source}")]`。
2. 更新所有构造点（约 8 处：`load` 的 `fs::read`；`save` 的 `create_dir_all`/`File::create`/`write_all`/`sync_all`/rename 失败；`backup_corrupt` 的 `fs::copy`）。把 `message: error.to_string()` 替换为 `source: error`（注意 `error` 所有权移动，必要时调整闭包）。
3. 全工作区搜索 `StorageError::Io` 与 `.message` 的匹配/构造，确认无遗漏；调用方（如 `app/src/app/items.rs` 的 `save_now`）仅做 `%error` 日志，应无需改动。
4. （可选增强）`save` 的 rename 重试可据 `source.kind()` 仅对 `PermissionDenied`/`SharingViolation`（Windows 错误 5/32/33）退避；当前已固定重试 3 次，若无把握可不动。

**验收**：
- `cargo test -p dock-storage` 全过；全工作区编译通过。
- 新增/调整一个测试断言 `StorageError::Io` 的 `source()` 非 None 且 `kind()` 可读（例如对不存在路径 save 触发 Io，断言 `error.source().is_some()`）。

**风险**：中（公共 API 变更，但 dock-storage 为工作区内部 crate，无外部消费者）。
**回滚**：还原枚举与构造点即可。

---

### 任务 L8-2：`copydata_payload` VirtualQuery 纵深防御

**目标**：解引用发送方指针前校验其为可读 committed 内存，防进程内误用/边缘情况（跨进程 WM_COPYDATA 已由内核 marshaling + 会话令牌保护，此项为纵深防御）。

**文件**：`crates/dock-platform-windows/src/window.rs`（`copydata_payload`，约 767 行）

**步骤**：
1. 新增私有辅助：
   ```rust
   fn readable_region(ptr: *const std::ffi::c_void, len: usize) -> bool
   ```
   用 `windows::Win32::System::Memory::VirtualQuery` 取 `MEMORY_BASIC_INFORMATION`，要求 `State == MEM_COMMIT`、`Protect` 含读位（`PAGE_READONLY`/`PAGE_READWRITE`/`PAGE_WRITECOPY`/`PAGE_EXECUTE_READ`/`PAGE_EXECUTE_READWRITE`/`PAGE_EXECUTE_WRITECOPY`）、且 `RegionSize` 覆盖从 ptr 起的 len 字节（注意 ptr 相对 `BaseAddress` 的偏移）。失败/不可读返回 false。
2. 在 `copydata_payload` 中：解引用 `COPYDATASTRUCT` 前校验 `ptr` 覆盖 `size_of::<COPYDATASTRUCT>()`；构造 slice 前校验 `data.lpData` 覆盖 `len`。任一不可读返回 `None`。
3. 更新 `# Safety` 文档说明纵深防御意图。
4. 确认 `Win32_System_Memory` feature 已在 workspace `windows` 依赖中启用（已启用）。

**验收**：
- 现有 IPC 相关测试通过；全工作区 clippy/test 通过。
- 新增进程内单测：构造非法/不可读 lparam（如 null 已覆盖；可构造指向未提交页的指针）断言返回 `None`，不崩溃。

**风险**：低。
**备注**：边际价值低（令牌是主防线），可作为可选项。

---

### 任务 L8-3：`glass.rs` WinRT 初始化配对/日志

**目标**：`RoInitialize` 不再静默忽略结果，避免重复创建背板泄漏线程 WinRT 引用。

**文件**：`crates/dock-platform-windows/src/glass.rs`（约 386 行 `let _ = RoInitialize(RO_INIT_SINGLETHREADED)`）

**步骤**：
1. 先调查 `GlassBackdrop` 的创建线程模型（是否始终在同一 UI 线程创建/销毁），阅读 `glass.rs` 全文与调用方 `app/src/app/render.rs`/`presenter`。
2. 推荐方案 A（线程级一次性初始化）：
   - 用 `thread_local! { static WINRT_INIT: Cell<bool> }` 标记本线程是否已成功初始化。
   - 首次调用 `RoInitialize(RO_INIT_SINGLETHREADED)`：成功置标记；`RPC_E_CHANGED_MODE` 视为已初始化（置标记，不报错）；其它失败 `tracing::warn!` 并走降级（毛玻璃不可用回退主题渐变，已有降级路径）。
   - 已初始化则跳过。
3. 备选方案 B（RAII `WinRtGuard` 配对 `RoInitialize`/`RoUninitialize`）：需正确处理 `RPC_E_CHANGED_MODE` 与嵌套计数；若线程模型复杂则优先方案 A。
4. 不静默吞掉失败 HRESULT。

**验收**：
- 毛玻璃渲染自检通过（`cargo run -p glide-dock -- --selftest`，默认材质 frosted）。
- 手动/自动多次切换背景材质（frosted/liquid_glass/crystal/...）观察无异常、无泄漏迹象。
- 全工作区 clippy/test 通过。

**风险**：中（WinRT 初始化语义需谨慎，错误配对可能影响 Composition 背板）。务必先理解线程模型再改。
**回滚**：还原初始化调用。

---

### 任务 L8-4：死代码 / 重复基础设施 / 省电

**目标**：消除同名异义/双维护常量/死状态，非 Wave 预设不再被 wave 计时器拖住帧循环。

**文件**：`crates/dock-core/src/geometry.rs`、`motion/tuning.rs`、`animation.rs`、`motion/mod.rs`、`motion/launch.rs`

**步骤**（逐项，先追踪调用关系再删）：
1. **`lerp` 同名异义**：`geometry.rs:242`（不 clamp t）vs `motion/tuning.rs:156`（clamp t）。保留两种语义但消除歧义：重命名为 `lerp_unclamped` / `lerp_clamped`（或单一来源 + 明确文档），更新所有调用方。先 grep 两处 `lerp` 的全部调用确认语义需求。
2. **`MAX_DT` / `MAX_FRAME_DT`**（`animation.rs:12` / `tuning.rs:27`，同为 0.034）：保留单一常量，另一处 re-export 或引用，避免双维护。
3. **motion 死状态**：
   - `anchor_changed` / `anchor_changed_at`（`motion/mod.rs:142-143`）：确认只写不读后删除（含写入点 195/208-209 与自清除）。
   - `tuning::scaled()`（`tuning.rs:122`）：全 workspace 无调用则删除。
   - `LaunchFrame.waiting_opacity/active`（`motion/launch.rs`）：确认 compose 只读 status 通道、这些字段无消费者后删除或接线。删除前 grep 确认。
4. **wave 计时器省电**（`motion/mod.rs:211` 触发、`532` 计入 active）：仅当 `hover_preset == HoverPreset::Wave` 时 `wave.trigger(...)` 并将 `wave.is_active(...)` 计入 `active`；其它预设不触发。注意保持 Wave 预设行为不变。

**验收**：
- `cargo test -p dock-core` 全过（含 60/120/144fps 帧率无关性、弹簧稳定性测试）。
- 渲染自检通过；非 Wave 预设指针离开后帧循环及时停止（可借 frame_stats 或 selftest 的 idle 不变量验证）。
- 全工作区 clippy/test 通过，无 dead_code 警告。

**风险**：低-中（wave 时序改动影响动画收敛，需测试保护）。
**回滚**：逐项还原。

---

### 任务 L8-5：`DockApp` god-object 渐进拆分（仅阶段 A）

**目标**：提升设置命令处理的可测性，不做大面积重构。

**文件**：`app/src/app/settings.rs`（`handle_settings_command`，约 509 行）、`app/src/app/mod.rs`

**步骤（阶段 A，最小切片）**：
1. 阅读 `handle_settings_command` 全部分支，区分“纯配置变更”（对 `DockConfig`/`Appearance`/`Behavior`/`MotionConfig` 的修改 + normalize）与“平台副作用”（启动进程、IPC 推送、落盘、热键、字体服务调用）。
2. 抽取纯配置变更逻辑为独立纯函数，签名形如：
   ```rust
   fn apply_settings_command(config: &mut DockConfig, command: &SettingsCommand) -> SettingsEffect
   ```
   返回一个描述副作用的枚举/结构（如 `SettingsEffect { relayout, save, sync_hotkeys, open_update, ... }`），不直接调用平台 API。
3. `DockApp::handle_settings_command` 变为薄壳：调用纯函数得到 effect，再按 effect 执行平台副作用。
4. 为纯函数补单测：覆盖 Apply/Reset/SetStartup/SetUpdateConfig 等分支的配置变更与 effect 输出（无需 HWND/COM）。
5. **不要**在本阶段引入平台服务 trait（阶段 B）或拆分 DockApp 字段组（阶段 C）——那些是后续独立工作，风险高。

**验收**：
- 新增设置命令纯函数单测通过；既有 app 53 测试不回归。
- 三路径渲染自检 + 手动设置交互冒烟（改外观/行为/动画/启动项）确认行为不变。
- 全工作区 clippy/test/release 通过。

**风险**：中-高（消息流重构，回归面广）。务必小步、保持副作用语义等价。
**回滚**：还原薄壳与纯函数。
**后续（不在本计划执行）**：阶段 B 平台服务 trait 缝隙；阶段 C 字段组拆分。需独立评估。

---

## 3. 推荐执行组合与顺序

| 顺序 | 任务 | 风险 | 说明 |
|---|---|---|---|
| 1 | L8-1 StorageError #[source] | 中 | 错误可追踪，改动局部 |
| 2 | L8-2 copydata VirtualQuery | 低 | 纵深防御，可选 |
| 3 | L8-4 死代码/重复/wave 省电 | 低-中 | 整洁 + 省电，测试保护充分 |
| 4 | L8-3 glass WinRT 配对 | 中 | 需先理解线程模型 |
| 5 | L8-5 阶段 A 设置命令纯函数 | 中-高 | 可测性，建议独立提交 |

- 每个任务完成后跑 §1 门禁；涉及渲染/动画/窗口追加自检与 release 构建。
- 建议每任务一个 commit（遵循仓库提交风格，见 `git log`），便于回滚。
- 全部完成后跑一次完整 §1 门禁 + `cargo build --workspace --release`，确认测试数 ≥ 387 且零失败。

## 4. 交付要求

执行者完成后应输出：
- 改动文件清单与每任务的 before/after 摘要。
- 实际执行的验证命令及结果（fmt/clippy/test/selftest/release），失败与修复过程如实记录。
- 新增测试清单。
- 未执行/无法验证项及原因（如 cargo audit 未安装、某自检受环境限制）。
- 确认未触碰用户未提交的图标缓存改动（`git diff` 佐证）。

## 5. 禁止事项

- 禁止覆盖/重置用户未提交改动；禁止 `git reset --hard`、`git checkout .`、`git clean -f`。
- 禁止用大量 `allow`/忽略警告掩盖问题；禁止删测试或降低断言以通过编译。
- 禁止把原有功能改成空实现/占位实现。
- 禁止无理由引入第三方依赖或升级依赖。
- 禁止在 `dock-core`/`dock-storage`/`dock-render` 引入 `unsafe` 或 `windows` crate。
- 禁止把未执行的检查描述为已通过。