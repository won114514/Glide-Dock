//! Dock body and edge treatments shared by the CPU and GPU presenters.
//! A compositor-backed surface contributes only its hit mask and highlights
//! to the foreground. No frame contains a copy of the desktop.

use crate::{
    DockFrame, DockScene,
    glint::{self, GlintCache},
};
use dock_core::{BackgroundStyle, Rect, theme::Palette};
use dock_engine::surfaces::Surface;

pub(crate) fn draw(
    frame: &mut DockFrame,
    scene: &DockScene<'_>,
    reflection: &mut Option<GlintCache>,
) {
    let appearance = &scene.config.appearance;
    let style = appearance.background_style;
    let (x, y, width, height) = dock_core::snapped_dock_bounds(scene.layout.dock);
    let surface = Surface {
        rect: Rect::new(x as f32, y as f32, width as f32, height as f32),
        radius: scene.geometry.radius,
        scale: scene.metrics.scale,
        theme: scene.palette.theme,
        accent: scene.palette.accent,
        opacity: appearance.opacity.clamp(0., 1.),
    };
    paint(
        frame,
        surface,
        &scene.palette,
        style,
        scene.native_glass,
        appearance.liquid_window_refraction,
    );

    if style != BackgroundStyle::LiquidGlass {
        *reflection = None;
    } else if let Some((x, strength)) = scene.liquid_glint {
        glint::draw(frame, reflection, surface, x, strength);
    }
}

fn paint(
    frame: &mut DockFrame,
    surface: Surface,
    palette: &Palette,
    style: BackgroundStyle,
    native: bool,
    curved: bool,
) {
    use BackgroundStyle::*;
    let region = (surface.rect, surface.radius);
    match style {
        Frosted | Crystal | LiquidGlass if native => {
            frame.interactive_dock_backdrop = Some(region);
        }
        LiquidGlass | LiquidLite | ModernGlass | Aurora => surface.paint(frame, style),
        Frosted | Crystal | ClearGlass | Translucent | Transparent => {
            let color =
                palette.dock_background(style.fallback_without_native_backdrop(), surface.opacity);
            if color.a == 0 {
                frame.interactive_dock_backdrop = Some(region);
            } else {
                frame.fill_rounded(surface.rect, surface.radius, color);
            }
            return;
        }
    }
    surface.finish(frame, style, curved);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DrawCommand;

    #[test]
    fn native_glass_leaves_the_body_clear_across_tint_and_effect_changes() {
        for palette in [Palette::light(), Palette::dark()] {
            for style in [
                BackgroundStyle::Frosted,
                BackgroundStyle::Crystal,
                BackgroundStyle::LiquidGlass,
            ] {
                for opacity in [0., 0.2, 1.] {
                    for curved in [false, true] {
                        let mut frame = DockFrame::new(480, 96);
                        let surface = Surface {
                            rect: Rect::new(8., 8., 464., 80.),
                            radius: 32.,
                            scale: 1.25,
                            theme: palette.theme,
                            opacity,
                            accent: palette.accent,
                        };
                        paint(&mut frame, surface, &palette, style, true, curved);
                        assert_eq!(
                            frame.interactive_dock_backdrop,
                            Some((surface.rect, surface.radius))
                        );
                        assert!(frame.commands.iter().all(|command| {
                            matches!(command, DrawCommand::Gradient {width, ..} if *width > 0.)
                        }));
                    }
                }
            }
        }
    }

    #[test]
    fn losing_the_compositor_only_adds_a_local_tint_until_recovery() {
        let mut renderer = crate::Renderer::with_text_backend(std::sync::Arc::new(crate::NoText));
        let palette = Palette::dark();
        let surface = Surface {
            rect: Rect::new(8., 8., 300., 64.),
            radius: 24.,
            scale: 1.,
            theme: palette.theme,
            opacity: 0.2,
            accent: palette.accent,
        };
        for native in [true, false, true] {
            let mut frame = DockFrame::new(316, 80);
            paint(
                &mut frame,
                surface,
                &palette,
                BackgroundStyle::LiquidGlass,
                native,
                true,
            );
            assert_eq!(frame.interactive_dock_backdrop.is_some(), native);
            // Reuse the same CPU canvas so a stale tint would cover the live
            // body on recovery. Only the one-unit input mask should remain.
            let pixels = renderer.render_frame_reusing(&frame).unwrap();
            let alpha = pixels.pixel(158, 40).unwrap().alpha();
            if native {
                assert_eq!(alpha, 1);
            } else {
                assert!(alpha > 180);
            }
            assert!(
                !frame
                    .commands
                    .iter()
                    .any(|command| matches!(command, DrawCommand::Bitmap { .. }))
            );
        }
    }
}
