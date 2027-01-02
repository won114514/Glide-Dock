//! Tokens are expressed in logical pixels. Only this module owns palette values.
use dock_core::theme::AccentColor;
use gpui::{Hsla, rgb};
use std::time::Duration;

// Primitive scale in DIP. Component sizes and window geometry refer to it by name.
pub mod space {
    pub const INLINE: f32 = 1.;
    pub const XXS: f32 = 2.;
    pub const XS: f32 = 4.;
    pub const TIGHT: f32 = 6.;
    pub const SM: f32 = 8.;
    pub const MD: f32 = 12.;
    pub const LG: f32 = 16.;
    pub const INSET: f32 = 20.;
    pub const XL: f32 = 24.;
    pub const XXL: f32 = 32.;
    pub const PAGE: f32 = 40.;

    // Flex margins exclude the leading above and below each line of type.
    pub const AFTER_TITLE: f32 = LG;
    pub const AFTER_SECTION: f32 = TIGHT;
    pub const BETWEEN_GROUPS: f32 = LG + XXS;
    pub const ROW_PAD: f32 = SM + XXS;
    pub const TOOLBAR: f32 = MD;
    pub const ACTIONS: f32 = XL;
}
pub const TITLE: f32 = 24.;
pub const COMPACT_TITLE: f32 = 20.;
pub const DIALOG_TITLE: f32 = 18.;
pub const SUBTITLE: f32 = 16.;
pub const SECTION: f32 = 13.;
pub const BODY: f32 = 14.;
pub const BODY_LINE: f32 = 21.;
pub const CONTROL_LINE: f32 = 20.;
pub const CONTROL_TEXT: f32 = 13.;
pub const DETAIL: f32 = 12.5;
pub const SHORTCUT_HINT: f32 = 10.5;
pub const CONTROL: f32 = 34.;
pub const SETUP_ACTION: f32 = 44.;
pub const CAPTION_BUTTON_WIDTH: f32 = 46.;
pub const CAPTION_BUTTON_HEIGHT: f32 = 36.;
// Windows caption buttons use white on red in both color schemes.
pub const CAPTION_CLOSE_HOVER: u32 = 0xc42b1c;
pub const ROW: f32 = 56.;
pub const RADIUS: f32 = space::SM;
pub const PILL_RADIUS: f32 = 99.;
pub const ROW_RADIUS: f32 = space::MD;
pub const CARD_RADIUS: f32 = 18.;
pub const MODAL_RADIUS: f32 = 25.;
pub const RAIL: f32 = 192.;
pub const RAIL_PAD: f32 = space::MD;
pub const COMPACT_RAIL: f32 = 60.;
pub const CONTENT: f32 = 820.;
// Keep text at its final position and nearly opaque throughout a transition.
pub const HOVER: Duration = Duration::from_millis(90);
pub const SELECT: Duration = Duration::from_millis(130);
pub const PAGE: Duration = Duration::from_millis(120);
pub const PAGE_OPACITY: f32 = 0.90;
pub const EXPAND: Duration = Duration::from_millis(180);
pub const POPUP: Duration = Duration::from_millis(110);
pub const POPUP_OPACITY: f32 = 0.85;

const LIGHT: [u32; 9] = [
    0xfafafb, 0xf2f3f5, 0xffffff, 0xebedf0, 0x181a20, 0x686d78, 0xe7e8eb, 0xba233a, 0x167456,
];
const DARK: [u32; 9] = [
    0x141518, 0x191a1e, 0x222328, 0x292b31, 0xf1f2f4, 0xa1a5af, 0x2b2d33, 0xff8a95, 0x6cdbaf,
];
pub const ACCENTS: [(AccentColor, &str); 5] = [
    (AccentColor::Blue, "蓝色"),
    (AccentColor::Teal, "青绿"),
    (AccentColor::Violet, "紫罗兰"),
    (AccentColor::Orange, "暖橙"),
    (AccentColor::Pink, "玫瑰"),
];

/// Semantic colors shared by the root and all auxiliary windows.
#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub canvas: Hsla,
    pub rail: Hsla,
    pub surface: Hsla,
    pub hover: Hsla,
    pub fg: Hsla,
    pub muted: Hsla,
    pub line: Hsla,
    pub danger: Hsla,
    pub good: Hsla,
    pub accent: Hsla,
    pub solid_accent: Hsla,
    pub on_accent: Hsla,
    pub selected: Hsla,
    pub track: Hsla,
    pub knob: Hsla,
    pub scrim: Hsla,
}

#[derive(Clone, Copy, PartialEq)]
pub enum ButtonStyle {
    Plain,
    Primary,
    Danger,
    Quiet,
    Selected,
}

/// All color roles of a button, including both resting and hover states.
pub struct ButtonTokens {
    pub surface: Hsla,
    pub hover: Hsla,
    pub pressed: Hsla,
    pub text: Hsla,
    pub border: Option<Hsla>,
}
pub fn mix(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let a = gpui::Rgba::from(a);
    let b = gpui::Rgba::from(b);
    let lerp = |x, y| x + (y - x) * t;
    gpui::Rgba {
        r: lerp(a.r, b.r),
        g: lerp(a.g, b.g),
        b: lerp(a.b, b.b),
        a: lerp(a.a, b.a),
    }
    .into()
}
impl Theme {
    pub fn control_edge(self) -> Hsla {
        self.fg.opacity(if self.dark { 0.20 } else { 0.16 })
    }

    pub fn destructive(self) -> Self {
        Self {
            accent: self.danger,
            solid_accent: rgb(LIGHT[7]).into(),
            hover: mix(self.canvas, self.danger, 0.07),
            ..self
        }
    }

    pub fn button(self, style: ButtonStyle) -> ButtonTokens {
        use ButtonStyle::*;
        let (surface, hover, text, border) = match style {
            Primary => (
                self.solid_accent,
                mix(self.solid_accent, gpui::black(), 0.10),
                gpui::white(),
                None,
            ),
            Selected => (
                self.selected,
                mix(self.selected, self.accent, 0.07),
                self.accent,
                Some(self.accent.opacity(0.46)),
            ),
            Plain | Danger => {
                let ink = if style == Danger {
                    self.danger
                } else {
                    self.fg
                };
                (
                    mix(self.surface, self.fg, if self.dark { 0.04 } else { 0.025 }),
                    mix(self.hover, ink, 0.055),
                    ink,
                    Some(self.control_edge()),
                )
            }
            Quiet => (self.hover.opacity(0.), self.hover, self.muted, None),
        };
        ButtonTokens {
            surface,
            hover,
            pressed: mix(
                hover,
                if style == Primary {
                    gpui::black()
                } else {
                    self.fg
                },
                0.10,
            ),
            text,
            border,
        }
    }
    pub fn swatch(dark: bool, idx: usize) -> Hsla {
        rgb(if dark {
            [0x78a9ff, 0x44cfba, 0xb29bff, 0xffae70, 0xff91bf]
        } else {
            [0x2563eb, 0x007c71, 0x7544d9, 0xb65311, 0xc33170]
        }[idx])
        .into()
    }
    pub fn new(dark: bool, color: AccentColor) -> Self {
        let [canvas, rail, surface, hover, fg, muted, line, danger, good] =
            (if dark { DARK } else { LIGHT }).map(|c| Hsla::from(rgb(c)));
        let index = ACCENTS
            .iter()
            .position(|(c, _)| *c == color)
            .unwrap_or_default();
        let accent = Self::swatch(dark, index);
        let knob = gpui::white();
        Self {
            dark,
            canvas,
            rail,
            surface,
            hover,
            fg,
            muted,
            line,
            danger,
            good,
            accent,
            // The deeper swatch of the same hue keeps white button text legible.
            solid_accent: Self::swatch(false, index),
            on_accent: if dark { canvas } else { knob },
            selected: mix(rail, accent, if dark { 0.16 } else { 0.1 }),
            track: mix(line, muted, 0.35),
            knob,
            scrim: gpui::black().opacity(if dark { 0.56 } else { 0.26 }),
        }
    }
}
