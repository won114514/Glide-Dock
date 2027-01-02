# GPUI 0.3.0 与 Rust 1.95

这里保留 crates.io 正式发布包中的编译源文件、资源、清单和 Apache-2.0 许可证。工作区根目录的 `[patch.crates-io]` 使设置程序和平台后端使用同一份 GPUI。未引入示例工程，移除了清单中的示例目标。

| 上游版本 | 发布包 SHA-256 | 本地改动 |
| --- | --- | --- |
| [gpui 0.3.0](https://crates.io/crates/gpui/0.3.0) | `92c8921628e3982138048a3f759d156040a440ca299c99977a8472e4c311035c` | 在 `src/app.rs` 中使用 `scopeguard` 实现 Rust 1.95 上尚未稳定的 `std::mem::DropGuard`。 |
| [gpui-macros 0.3.0](https://crates.io/crates/gpui-macros/0.3.0) | `162fc413a9240af4af03d54e03eb4d0f27854334243891dbcb53bf4a50662dfe` | 用 `strip_prefix` 和原字符串回退实现 `trim_prefix` 的单次前缀移除。 |
| [gpui_renderer_d3d11 0.3.0](https://crates.io/crates/gpui_renderer_d3d11/0.3.0) | `45d177a9bb51b2ce8ec40209b89bee463d9571e4cb6844546ee8455512e07447` | 新增 Windows 窗口内背景模糊。修改了 `build.rs`、`src/shaders.hlsl`、`src/directx_renderer.rs`，新增 `src/directx_renderer/backdrop.rs` 和 `src/directx_renderer/backdrop/pool.rs`，支持局部模糊、圆角曲面折射和有限容量的纹理缓存。 |

Glide-Dock 在 GPUI 的 `src/elements/div.rs` 中扩展了滚动区的绘制裁剪，保留原有命中区域。在 `src/window.rs`、`src/scene.rs` 中增加 Windows 模糊区域和绘制顺序。升级工具链时，Rust 兼容补丁可以单独评估。升级 GPUI 时需要同步迁移窗口和 D3D11 渲染器中的模糊实现。使用预编译着色器的构建需包含同版的 `backdrop_vs.cso` 和 `backdrop_ps.cso`。
