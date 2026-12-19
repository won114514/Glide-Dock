//! Dock text backend adapter backed by Windows DirectWrite.
//!
//! Defaults to `DWRITE_FACTORY_TYPE_SHARED` (zero heap font retention) and can
//! optionally load paired Chinese / English catalog fonts on user request.

use std::path::{Path, PathBuf};

use dock_core::{Color as ThemeColor, DockFont, FontCatalogEntry};
use dock_platform_windows::{
    TextRenderer, TextWeight, centered_baseline, find_font_by_id, resolve_font_files,
    resolve_font_files_from,
};
use dock_render::{TextBackend, Weight};
use tiny_skia::{Pixmap, PremultipliedColorU8};

pub(crate) struct NativeText {
    inner: TextRenderer,
}

impl NativeText {
    #[cfg(any(debug_assertions, test, feature = "preview"))]
    pub(crate) fn system() -> Self {
        Self {
            inner: TextRenderer::system(),
        }
    }

    pub(crate) fn for_dock_fonts(
        zh: &DockFont,
        en: &DockFont,
        catalog: &[FontCatalogEntry],
    ) -> Self {
        Self::for_dock_fonts_with_root(zh, en, catalog, None)
    }

    fn for_dock_fonts_with_root(
        zh: &DockFont,
        en: &DockFont,
        catalog: &[FontCatalogEntry],
        fonts_root: Option<&Path>,
    ) -> Self {
        let resolve_entry = |font: &DockFont| -> Option<(Vec<PathBuf>, String)> {
            if font.is_system() || font.is_follow_zh() {
                return None;
            }
            let Some(entry) = find_font_by_id(catalog, font.as_id()) else {
                tracing::warn!(
                    font_id = font.as_id(),
                    "requested Dock font missing from catalog; using system fallback"
                );
                return None;
            };
            let paths = match fonts_root {
                Some(root) => resolve_font_files_from(root, entry),
                None => resolve_font_files(entry),
            };
            if paths.is_empty() {
                tracing::warn!(
                    font_id = font.as_id(),
                    "Dock font files not found on disk; using system fallback"
                );
                return None;
            }
            Some((paths, entry.family.clone()))
        };

        let zh_resolved = resolve_entry(zh);
        let follow_zh = en.is_follow_zh() && zh_resolved.is_some();
        let en_resolved = if follow_zh { None } else { resolve_entry(en) };
        let renderer = TextRenderer::from_paired_fonts(
            zh_resolved
                .as_ref()
                .map(|(paths, family)| (paths.as_slice(), family.as_str())),
            en_resolved
                .as_ref()
                .map(|(paths, family)| (paths.as_slice(), family.as_str())),
            follow_zh,
        );
        Self { inner: renderer }
    }

    #[cfg(test)]
    pub(crate) fn uses_custom_font(&self) -> bool {
        self.inner.is_custom()
    }
}

fn map_weight(weight: Weight) -> TextWeight {
    match weight {
        Weight::Regular => TextWeight::Regular,
        Weight::Semibold => TextWeight::Semibold,
    }
}

fn build_gamma_lut(gamma: f32) -> [u8; 256] {
    let mut lut = [0u8; 256];
    let mut value = 0usize;
    while value < 256 {
        lut[value] = if value == 0 || value == 255 {
            value as u8
        } else {
            ((value as f32 / 255.0).powf(gamma) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        value += 1;
    }
    lut
}

/// Applies DirectWrite perceptual gamma adjustment so dark text on light surfaces
/// keeps crisp Windows 11 stem thickness when composited into sRGB pixmaps.
fn adjust_coverage(cov: u8, color: ThemeColor) -> u8 {
    static DARK_LUT: std::sync::LazyLock<[u8; 256]> =
        std::sync::LazyLock::new(|| build_gamma_lut(0.72));
    static LIGHT_LUT: std::sync::LazyLock<[u8; 256]> =
        std::sync::LazyLock::new(|| build_gamma_lut(0.88));
    let luma = (u16::from(color.r) * 77 + u16::from(color.g) * 150 + u16::from(color.b) * 29) >> 8;
    if luma < 128 {
        DARK_LUT[usize::from(cov)]
    } else {
        LIGHT_LUT[usize::from(cov)]
    }
}

impl TextBackend for NativeText {
    fn is_available(&self) -> bool {
        true
    }

    fn measure(&self, text: &str, size: f32, weight: Weight) -> f32 {
        self.inner.measure(text, size, map_weight(weight))
    }

    fn centered_baseline(&self, center_y: f32, size: f32) -> f32 {
        centered_baseline(center_y, size)
    }

    fn draw(
        &self,
        pixmap: &mut Pixmap,
        text: &str,
        x: f32,
        baseline: f32,
        size: f32,
        color: ThemeColor,
        weight: Weight,
    ) {
        if text.is_empty() || color.a == 0 {
            return;
        }
        let Some(bitmap) = self.inner.rasterize(text, size, map_weight(weight)) else {
            return;
        };
        let dst_x0 = x.round() as i32 - bitmap.origin_x;
        let dst_y0 = baseline.round() as i32 - bitmap.baseline_y;
        let pm_w = pixmap.width() as i32;
        let pm_h = pixmap.height() as i32;
        let bmp_w = bitmap.width as usize;
        let pixels = pixmap.pixels_mut();

        for sy in 0..bitmap.height as i32 {
            let dy = dst_y0 + sy;
            if dy < 0 || dy >= pm_h {
                continue;
            }
            let row_offset = (sy as usize) * bmp_w;
            let dst_row = (dy as usize) * (pm_w as usize);
            for sx in 0..bitmap.width as i32 {
                let dx = dst_x0 + sx;
                if dx < 0 || dx >= pm_w {
                    continue;
                }
                let raw_cov = bitmap.alpha[row_offset + (sx as usize)];
                if raw_cov == 0 {
                    continue;
                }
                let cov = adjust_coverage(raw_cov, color);
                let src_a = ((u16::from(color.a) * u16::from(cov) + 127) / 255) as u8;
                if src_a == 0 {
                    continue;
                }
                let src_r = ((u16::from(color.r) * u16::from(src_a) + 127) / 255) as u8;
                let src_g = ((u16::from(color.g) * u16::from(src_a) + 127) / 255) as u8;
                let src_b = ((u16::from(color.b) * u16::from(src_a) + 127) / 255) as u8;

                let inv = u16::from(255 - src_a);
                let idx = dst_row + (dx as usize);
                let dst = pixels[idx];
                let out_a =
                    src_a.saturating_add(((u16::from(dst.alpha()) * inv + 127) / 255) as u8);
                let out_r = src_r
                    .saturating_add(((u16::from(dst.red()) * inv + 127) / 255) as u8)
                    .min(out_a);
                let out_g = src_g
                    .saturating_add(((u16::from(dst.green()) * inv + 127) / 255) as u8)
                    .min(out_a);
                let out_b = src_b
                    .saturating_add(((u16::from(dst.blue()) * inv + 127) / 255) as u8)
                    .min(out_a);
                if let Some(mixed) = PremultipliedColorU8::from_rgba(out_r, out_g, out_b, out_a) {
                    pixels[idx] = mixed;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use dock_core::state::{MenuAction, MenuEntry, MenuIcon};
    use dock_core::theme::Palette;
    use dock_render::{MenuScene, Renderer};

    use super::*;

    #[test]
    fn renders_light_menu_with_directwrite_text() {
        use dock_core::FontLanguage;
        use std::time::{SystemTime, UNIX_EPOCH};

        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let windir = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let source_font = ["segoeui.ttf", "msyh.ttc", "arial.ttf"]
            .into_iter()
            .map(|name| windir.join("Fonts").join(name))
            .find(|path| path.is_file())
            .expect("Windows system font fixture exists");

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temp_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("workspace root exists")
            .join("target")
            .join("test-data")
            .join(format!("app-text-test-{}-{nanos}", std::process::id()));
        let font_dir = temp_root.join("TestFont");
        std::fs::create_dir_all(&font_dir).expect("create temp font test dir");
        let _cleanup = Cleanup(temp_root.clone());
        std::fs::copy(&source_font, font_dir.join("TestFont-Regular.ttf"))
            .expect("copy system font fixture");

        let catalog = vec![FontCatalogEntry {
            id: "test-custom".into(),
            name: "Segoe UI".into(),
            family: "Segoe UI".into(),
            language: FontLanguage::Both,
            dir: "TestFont".into(),
            files: vec!["TestFont-Regular.ttf".into()],
            license: "Test".into(),
            bundled: true,
            archive: String::new(),
            archive_bytes: 0,
            sha256: String::new(),
            total_bytes: 0,
            installed: true,
            local: false,
        }];

        let system = NativeText::system();
        assert!(!system.uses_custom_font());
        let custom = NativeText::for_dock_fonts_with_root(
            &DockFont::from_id("test-custom"),
            &DockFont::system(),
            &catalog,
            Some(&temp_root),
        );
        assert!(custom.uses_custom_font());

        let mut renderer = Renderer::with_text_backend(Arc::new(custom));
        renderer.trim_caches();
        let entries = vec![
            MenuEntry::action("设置...", MenuAction::OpenSettings, MenuIcon::Settings),
            MenuEntry::action("添加开始菜单", MenuAction::AddStartWidget, MenuIcon::Start),
            MenuEntry::action("添加分隔线", MenuAction::AddSeparator, MenuIcon::Separator),
            MenuEntry::action(
                "添加商店应用...",
                MenuAction::AddStoreApp,
                MenuIcon::StoreApp,
            ),
            MenuEntry::Separator,
            MenuEntry::danger("退出 Glide-Dock", MenuAction::Quit, MenuIcon::Power),
        ];
        let layout = renderer.menu_layout(&entries, 1.25);
        let frame = renderer
            .render_menu(&MenuScene {
                entries: &entries,
                layout: &layout,
                hovered: Some(2),
                pressed: None,
                palette: Palette::light(),
            })
            .expect("light menu should render");
        assert!(frame.pixmap.width() > 200);
        assert!(frame.pixmap.pixels().iter().any(|p| p.alpha() > 240));
        if let Ok(out) = std::env::var("GLIDE_LIGHT_MENU_PREVIEW") {
            frame.pixmap.save_png(out).expect("save light menu preview");
        }
    }
}
