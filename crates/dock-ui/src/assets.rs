//! Window-independent, embedded brand assets and small monochrome UI glyphs.
use gpui::*;
use std::{borrow::Cow, sync::Arc};

pub struct Assets;
impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        let d = match path {
            // Settings navigation uses the same 24-unit outline grid as
            // search, the title bar, menus and inline actions.
            "general" => {
                "M3 7h3m5 0h10M3 17h10m5 0h3M11 7a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0M18 17a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0"
            }
            "appearance" => {
                "M5 4h14a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2ZM12 17v3m-4 0h8"
            }
            "behavior" => "M4 3.5 20.5 11l-7 2.5L11 20.5Z",
            "motion" => "M4 7h3m-5 5h4m-2 5h3M22 12a6 6 0 1 1-12 0 6 6 0 1 1 12 0Z",
            "diagnostics" => "M2 12h5l3-8 4 16 3-8h5",
            "about" => "M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0ZM12 11v5m0-9v.2",
            "announcements" => "M6 10a6 6 0 1 1 12 0v3l2 4H4l2-4ZM10 20q2 2 4 0",
            "support" => "M12 20 4.5 12.5a5 5 0 0 1 7.5-6.6 5 5 0 0 1 7.5 6.6Z",
            "licenses" => "M5 3h9l5 5v13H5ZM14 3v5h5M9 12h6m-6 4h4",
            "search" => "M17.5 10.5a7 7 0 1 1-14 0 7 7 0 1 1 14 0ZM16 16l5 5",
            "down" => "m6 9 6 6 6-6",
            "right" => "m9 6 6 6-6 6",
            "arrow-left" => "M20 12H4m7-7-7 7 7 7",
            "external" => "M6 18 18 6M7 6h11v11",
            "store" => "M4 8h16l1 12H3L4 8Zm4 2V7a4 4 0 0 1 8 0v3",
            "feedback" => {
                "M6 18H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2h-8l-5 4v-4ZM8 9h8M8 13h5"
            }
            "back" => "m15 5-7 7 7 7",
            "tick" => "m4 12 5 5L20 6",
            "min" => "M5 12h14",
            "max" => "M5 5h14v14H5z",
            "restore" => "M5 8h11v11H5zM8 8V5h11v11h-3",
            "close" => "M5 5l14 14M5 19 19 5",
            "menu" => "M4 6h16M4 12h16M4 18h16",
            "update" => "M12 3v12m-5-5 5 5 5-5M4 16v4h16v-4",
            "fonts" => "M4 19 10 4l6 15M6.5 13h7M16 9h6m-3 0v10",
            "icons" => "M4 4h6v6H4zM14 4h6v6h-6zM4 14h6v6H4zM14 14h6v6h-6z",
            "account" => "M16 7a4 4 0 1 1-8 0 4 4 0 0 1 8 0ZM4 21a8 7 0 0 1 16 0",
            "computer" => "M4 4h16q2 0 2 2v10H2V6q0-2 2-2Zm8 12v4m-5 0h10",
            "folder" => "M3 5h6l2 2h10v12H3zM3 10h18",
            "up" => "m6 15 6-6 6 6",
            "warning" => "M12 3 2 20h20L12 3Zm0 6v4m0 3v.2",
            _ => return Ok(None),
        };
        Ok(Some(Cow::Owned(format!(r#"<svg width="24" height="24" viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg"><path d="{d}" fill="none" stroke="black" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"#).into_bytes())))
    }
    fn list(&self, _: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(vec![])
    }
}

pub fn glyph(name: &'static str, sz: f32, color: Hsla) -> Svg {
    svg()
        .path(name)
        .size(px(sz))
        .flex_shrink_0()
        .text_color(color)
}

/// RenderImage expects premultiplied BGRA pixels.
pub fn bitmap(width: u32, height: u32, mut rgba: Vec<u8>) -> Option<Arc<RenderImage>> {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2)
    }
    let img = image::RgbaImage::from_raw(width, height, rgba)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(img)])))
}
pub fn png(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let mut img = image::load_from_memory(bytes).ok()?.into_rgba8();
    for pixel in img.pixels_mut() {
        let a = u16::from(pixel.0[3]);
        for value in &mut pixel.0[..3] {
            *value = ((u16::from(*value) * a + 127) / 255) as u8;
        }
    }
    bitmap(img.width(), img.height(), img.into_raw())
}
pub const MARK: &[u8] =
    include_bytes!("../../../assets/brand/02-App-Icons/FullColor/Glide-Dock-FullColor-96x96.png");
