//! Color palette for the dark and light themes.
//!
//! Colors are stored as straight (non-premultiplied) 8-bit RGBA so the theme can
//! be unit tested without pulling in a rasterizer.

use serde::{Deserialize, Deserializer, Serialize};

use crate::models::BackgroundStyle;

/// User facing theme selection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    /// Follow the Windows "app mode" setting.
    #[default]
    System,
    /// Always use the light palette.
    Light,
    /// Always use the dark palette.
    Dark,
}

impl ThemeMode {
    fn from_id(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "system" => Self::System,
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => return None,
        })
    }
}

impl<'de> Deserialize<'de> for ThemeMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::models::deserialize_str_or_default(deserializer, Self::from_id)
    }
}

impl ThemeMode {
    /// Resolves [`ThemeMode::System`] against the given system preference.
    #[must_use]
    pub fn resolve(self, system_prefers_light: bool) -> ResolvedTheme {
        match self {
            Self::Light => ResolvedTheme::Light,
            Self::Dark => ResolvedTheme::Dark,
            Self::System => {
                if system_prefers_light {
                    ResolvedTheme::Light
                } else {
                    ResolvedTheme::Dark
                }
            }
        }
    }
}

/// The effective palette after resolving [`ThemeMode::System`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedTheme {
    /// Dark glass.
    Dark,
    /// Light glass.
    Light,
}

impl ResolvedTheme {
    /// Base tint color for [`BackgroundStyle::Frosted`] and [`BackgroundStyle::Translucent`].
    #[must_use]
    pub const fn glass_tint_base(self) -> Color {
        match self {
            Self::Dark => Color::rgba(30, 36, 60, 112),
            Self::Light => Color::rgba(244, 245, 250, 123),
        }
    }

    /// Base tint color for the given [`BackgroundStyle`].
    #[must_use]
    pub const fn background_tint_base(self, style: BackgroundStyle) -> Color {
        match style {
            BackgroundStyle::Frosted | BackgroundStyle::Translucent => self.glass_tint_base(),
            BackgroundStyle::LiquidGlass => match self {
                Self::Dark => Color::rgba(24, 22, 33, 119),
                Self::Light => Color::rgba(240, 239, 246, 117),
            },
            BackgroundStyle::Crystal => match self {
                Self::Dark => Color::rgba(26, 32, 54, 48),
                Self::Light => Color::rgba(248, 250, 255, 54),
            },
            BackgroundStyle::ClearGlass => match self {
                Self::Dark => Color::rgba(22, 28, 48, 44),
                Self::Light => Color::rgba(250, 252, 255, 50),
            },
            BackgroundStyle::LiquidLite => match self {
                Self::Dark => Color::rgba(22, 34, 55, 136),
                Self::Light => Color::rgba(239, 249, 255, 158),
            },
            BackgroundStyle::ModernGlass => match self {
                Self::Dark => Color::rgba(24, 28, 36, 201),
                Self::Light => Color::rgba(245, 246, 249, 215),
            },
            BackgroundStyle::Aurora => match self {
                Self::Dark => Color::rgba(36, 35, 81, 218),
                Self::Light => Color::rgba(221, 214, 251, 230),
            },
            BackgroundStyle::Transparent => Color::TRANSPARENT,
        }
    }

    /// Glass tint color with alpha scaled by configured dock opacity (`0.0..=1.0`).
    #[must_use]
    pub fn glass_tint(self, opacity: f32) -> Color {
        self.background_tint(BackgroundStyle::Frosted, opacity)
    }

    /// Background tint color for `style` with alpha scaled by `opacity` (`0.0..=1.0`).
    #[must_use]
    pub fn background_tint(self, style: BackgroundStyle, opacity: f32) -> Color {
        let base = self.background_tint_base(style);
        if base.a == 0 {
            return Color::TRANSPARENT;
        }
        // Let the lens carry background colors at low opacity while keeping
        // the upper end of the slider available for stronger contrast.
        if style == BackgroundStyle::LiquidGlass {
            let t = opacity.clamp(0., 1.);
            let alpha = f32::from(base.a) * t * (0.35 + 0.65 * t);
            return base.with_alpha(alpha.round() as u8);
        }
        let alpha = (f32::from(base.a) * opacity.clamp(0.0, 1.0))
            .round()
            .clamp(0.0, 235.0) as u8;
        base.with_alpha(alpha)
    }
}

/// Straight RGBA color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    /// Red channel.
    pub r: u8,
    /// Green channel.
    pub g: u8,
    /// Blue channel.
    pub b: u8,
    /// Alpha channel.
    pub a: u8,
}

impl Color {
    /// Fully transparent.
    pub const TRANSPARENT: Self = Self::rgba(0, 0, 0, 0);

    /// Creates a color.
    #[must_use]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Creates an opaque color.
    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// Returns the color with a different alpha.
    #[must_use]
    pub const fn with_alpha(self, a: u8) -> Self {
        Self { a, ..self }
    }

    /// Scales the alpha channel.
    #[must_use]
    pub fn scale_alpha(self, factor: f32) -> Self {
        let a = (f32::from(self.a) * factor.clamp(0.0, 1.0)).round();
        self.with_alpha(a.clamp(0.0, 255.0) as u8)
    }

    /// Linear interpolation between two straight colors.
    #[must_use]
    pub fn mix(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let channel =
            |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
        Self::rgba(
            channel(self.r, other.r),
            channel(self.g, other.g),
            channel(self.b, other.b),
            channel(self.a, other.a),
        )
    }
}

/// User facing accent color.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccentColor {
    /// Windows blue.
    #[default]
    Blue,
    /// Teal.
    Teal,
    /// Violet.
    Violet,
    /// Warm orange.
    Orange,
    /// Rose pink.
    Pink,
}

impl AccentColor {
    fn from_id(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "blue" => Self::Blue,
            "teal" => Self::Teal,
            "violet" => Self::Violet,
            "orange" => Self::Orange,
            "pink" => Self::Pink,
            _ => return None,
        })
    }
}

impl<'de> Deserialize<'de> for AccentColor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::models::deserialize_str_or_default(deserializer, Self::from_id)
    }
}

impl AccentColor {
    /// All selectable accents, in menu order.
    pub const ALL: [Self; 5] = [
        Self::Blue,
        Self::Teal,
        Self::Violet,
        Self::Orange,
        Self::Pink,
    ];

    /// Bright accent used on the dark theme.
    #[must_use]
    pub fn dark(self) -> Color {
        match self {
            Self::Blue => Color::rgb(96, 205, 255),
            Self::Teal => Color::rgb(45, 212, 191),
            Self::Violet => Color::rgb(182, 156, 255),
            Self::Orange => Color::rgb(255, 164, 92),
            Self::Pink => Color::rgb(255, 143, 199),
        }
    }

    /// Deep accent used on the light theme.
    #[must_use]
    pub fn light(self) -> Color {
        match self {
            Self::Blue => Color::rgb(0, 103, 192),
            Self::Teal => Color::rgb(15, 118, 110),
            Self::Violet => Color::rgb(109, 40, 217),
            Self::Orange => Color::rgb(194, 65, 12),
            Self::Pink => Color::rgb(190, 24, 93),
        }
    }

    /// Resolves the accent for a theme.
    #[must_use]
    pub fn resolve(self, theme: ResolvedTheme) -> Color {
        match theme {
            ResolvedTheme::Dark => self.dark(),
            ResolvedTheme::Light => self.light(),
        }
    }

    /// Stable identifier used by the settings UI.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Blue => "blue",
            Self::Teal => "teal",
            Self::Violet => "violet",
            Self::Orange => "orange",
            Self::Pink => "pink",
        }
    }
}

/// A complete palette for one resolved theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// Which theme this palette belongs to.
    pub theme: ResolvedTheme,
    /// Visual separator color inside the dock.
    pub dock_separator: Color,
    /// Outer drop shadow.
    pub shadow: Color,
    /// Primary text.
    pub text: Color,
    /// Tertiary text / hints.
    pub text_faint: Color,
    /// Hover overlay for menu entries.
    pub menu_hover: Color,
    /// Accent color (indicators, sliders, selection).
    pub accent: Color,
    /// Blue-violet accent used by glow, ripple and launch light effects.
    pub motion_accent: Color,
    /// Tooltip background.
    pub tooltip_bg: Color,
    /// Tooltip border.
    pub tooltip_border: Color,
    /// Tooltip text.
    pub tooltip_text: Color,
    /// Context menu background (top gradient stop).
    pub menu_bg: Color,
    /// Context menu background (bottom gradient stop).
    pub menu_bg_bottom: Color,
    /// Context menu border.
    pub menu_border: Color,
    /// Context menu inner top highlight.
    pub menu_highlight: Color,
    /// Context menu hovered row border.
    pub menu_hover_border: Color,
    /// Context menu pressed row fill.
    pub menu_pressed: Color,
    /// Context menu icon color.
    pub menu_icon: Color,
    /// Context menu text.
    pub menu_text: Color,
    /// Danger action text.
    pub danger: Color,
    /// Danger action hover background.
    pub danger_hover_bg: Color,
    /// Separator line inside menus.
    pub separator: Color,
    /// Empty state dashed border.
    pub empty_border: Color,
    /// Error toast background.
    pub error_bg: Color,
    /// Error toast text.
    pub error_text: Color,
}

impl Palette {
    /// Returns the palette for a resolved theme.
    #[must_use]
    pub fn for_theme(theme: ResolvedTheme) -> Self {
        match theme {
            ResolvedTheme::Dark => Self::dark(),
            ResolvedTheme::Light => Self::light(),
        }
    }

    /// The default dark palette: graphite glass with a cool tint.
    #[must_use]
    pub fn dark() -> Self {
        Self {
            theme: ResolvedTheme::Dark,
            dock_separator: Color::rgba(255, 255, 255, 110),
            shadow: Color::rgba(0, 0, 0, 150),
            text: Color::rgba(245, 245, 248, 242),
            text_faint: Color::rgba(138, 138, 150, 190),
            menu_hover: Color::rgba(255, 255, 255, 22),
            accent: Color::rgb(96, 205, 255),
            motion_accent: Color::rgb(96, 205, 255).mix(Color::rgb(167, 139, 250), 0.45),
            tooltip_bg: Color::rgba(26, 26, 32, 250),
            tooltip_border: Color::rgba(255, 255, 255, 30),
            tooltip_text: Color::rgba(250, 250, 252, 248),
            menu_bg: Color::rgba(42, 43, 52, 238),
            menu_bg_bottom: Color::rgba(26, 27, 34, 244),
            menu_border: Color::rgba(255, 255, 255, 32),
            menu_highlight: Color::rgba(255, 255, 255, 22),
            menu_hover_border: Color::rgba(255, 255, 255, 18),
            menu_pressed: Color::rgba(255, 255, 255, 34),
            menu_icon: Color::rgba(216, 218, 228, 235),
            menu_text: Color::rgba(244, 245, 248, 248),
            danger: Color::rgba(255, 126, 126, 252),
            danger_hover_bg: Color::rgba(232, 68, 68, 46),
            separator: Color::rgba(255, 255, 255, 22),
            empty_border: Color::rgba(255, 255, 255, 34),
            error_bg: Color::rgba(58, 28, 32, 252),
            error_text: Color::rgba(255, 214, 214, 250),
        }
    }

    /// The light palette: frosted porcelain glass.
    #[must_use]
    pub fn light() -> Self {
        Self {
            theme: ResolvedTheme::Light,
            dock_separator: Color::rgba(0, 0, 0, 110),
            shadow: Color::rgba(0, 0, 0, 64),
            text: Color::rgba(26, 26, 30, 246),
            text_faint: Color::rgba(128, 128, 138, 210),
            menu_hover: Color::rgba(0, 0, 0, 12),
            accent: Color::rgb(0, 103, 192),
            motion_accent: Color::rgb(0, 103, 192).mix(Color::rgb(124, 58, 237), 0.40),
            tooltip_bg: Color::rgba(252, 252, 255, 252),
            tooltip_border: Color::rgba(0, 0, 0, 22),
            tooltip_text: Color::rgba(24, 24, 28, 250),
            menu_bg: Color::rgba(255, 255, 255, 242),
            menu_bg_bottom: Color::rgba(242, 244, 249, 244),
            menu_border: Color::rgba(0, 0, 0, 26),
            menu_highlight: Color::rgba(255, 255, 255, 235),
            menu_hover_border: Color::rgba(0, 0, 0, 14),
            menu_pressed: Color::rgba(0, 0, 0, 20),
            menu_icon: Color::rgba(62, 65, 76, 238),
            menu_text: Color::rgba(24, 25, 30, 248),
            danger: Color::rgba(196, 43, 28, 252),
            danger_hover_bg: Color::rgba(214, 42, 42, 24),
            separator: Color::rgba(0, 0, 0, 20),
            empty_border: Color::rgba(0, 0, 0, 40),
            error_bg: Color::rgba(255, 235, 235, 252),
            error_text: Color::rgba(160, 30, 30, 250),
        }
    }

    /// Translucent glass tint with the configured opacity applied.
    #[must_use]
    pub fn dock_glass(&self, opacity: f32) -> Color {
        self.theme.glass_tint(opacity)
    }

    /// Dock background tint for the requested [`BackgroundStyle`] and opacity.
    #[must_use]
    pub fn dock_background(&self, style: BackgroundStyle, opacity: f32) -> Color {
        self.theme.background_tint(style, opacity)
    }

    /// Derive the menu from the Dock material. Text surfaces keep a minimum
    /// opacity even for the transparent Dock. Tooltips deliberately stay unchanged.
    #[must_use]
    pub fn with_material(mut self, style: BackgroundStyle) -> Self {
        use BackgroundStyle::*;
        let dark = self.theme == ResolvedTheme::Dark;
        let (tint, opacity, edge) = match style {
            Frosted => (0.035, 246, 44),
            Crystal => (0.075, 229, 76),
            LiquidGlass => (0.115, 223, 114),
            LiquidLite => (0.085, 231, 96),
            ModernGlass => (0.018, 248, 38),
            Aurora => (0.205, 241, 82),
            ClearGlass => (0.050, 226, 64),
            Translucent => (0.025, 239, 34),
            Transparent => (0.0, 250, 28),
        };
        let accent = self.accent;
        let secondary = if style == Aurora {
            Color::rgb(149, 100, 251)
        } else {
            accent
        };
        self.menu_bg = self.menu_bg.mix(accent, tint).with_alpha(opacity);
        self.menu_bg_bottom = self
            .menu_bg_bottom
            .mix(secondary, tint * 0.62)
            .with_alpha(opacity + 5);
        self.menu_highlight =
            self.menu_highlight
                .with_alpha(if dark { edge / 2 } else { edge + 105 });
        self.menu_border = self
            .menu_border
            .with_alpha(if dark { edge } else { edge / 3 + 14 });
        self.menu_hover = accent.with_alpha(if dark { 36 } else { 24 });
        self.menu_pressed = accent.with_alpha(if dark { 60 } else { 43 });
        self.menu_hover_border = accent.with_alpha(if dark { 40 } else { 28 });
        self
    }

    /// Returns the palette with a user selected accent color.
    #[must_use]
    pub fn with_accent(mut self, accent: AccentColor) -> Self {
        self.accent = accent.resolve(self.theme);
        self.motion_accent = match self.theme {
            ResolvedTheme::Dark => self.accent.mix(Color::rgb(167, 139, 250), 0.45),
            ResolvedTheme::Light => self.accent.mix(Color::rgb(124, 58, 237), 0.40),
        };
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_theme_follows_preference() {
        assert_eq!(ThemeMode::System.resolve(true), ResolvedTheme::Light);
        assert_eq!(ThemeMode::System.resolve(false), ResolvedTheme::Dark);
        assert_eq!(ThemeMode::Dark.resolve(true), ResolvedTheme::Dark);
        assert_eq!(ThemeMode::Light.resolve(false), ResolvedTheme::Light);
    }

    #[test]
    fn material_selection_is_local_to_the_dock_and_menus() {
        for original in [Palette::dark(), Palette::light()] {
            let mut popups = Vec::new();
            for style in BackgroundStyle::ALL {
                let p = original.with_material(style);
                assert_eq!(p.tooltip_bg, original.tooltip_bg);
                assert_eq!(p.tooltip_border, original.tooltip_border);
                assert_eq!(p.tooltip_text, original.tooltip_text);
                assert_eq!(p.error_bg, original.error_bg);
                assert!(p.menu_bg.a >= 220 && p.menu_bg_bottom.a >= 220);
                let colors = (p.menu_bg, p.menu_bg_bottom, p.menu_border);
                assert!(!popups.contains(&colors));
                popups.push(colors);
            }
        }
    }

    #[test]
    fn glass_tint_scales_base_alpha_with_opacity() {
        assert_eq!(
            ResolvedTheme::Dark.glass_tint(0.0),
            Color::rgba(30, 36, 60, 0)
        );
        assert_eq!(
            ResolvedTheme::Dark.glass_tint(0.5),
            Color::rgba(30, 36, 60, 56)
        );
        assert_eq!(
            ResolvedTheme::Dark.glass_tint(0.78),
            Color::rgba(30, 36, 60, 87)
        );
        assert_eq!(
            ResolvedTheme::Dark.glass_tint(1.0),
            Color::rgba(30, 36, 60, 112)
        );

        assert_eq!(
            ResolvedTheme::Light.glass_tint(0.0),
            Color::rgba(244, 245, 250, 0)
        );
        assert_eq!(
            ResolvedTheme::Light.glass_tint(0.5),
            Color::rgba(244, 245, 250, 62)
        );
        assert_eq!(
            ResolvedTheme::Light.glass_tint(0.78),
            Color::rgba(244, 245, 250, 96)
        );
        assert_eq!(
            ResolvedTheme::Light.glass_tint(1.0),
            Color::rgba(244, 245, 250, 123)
        );

        let dark = Palette::dark();
        let light = Palette::light();
        assert_eq!(dark.dock_glass(0.78), ResolvedTheme::Dark.glass_tint(0.78));
        assert_eq!(
            light.dock_glass(0.78),
            ResolvedTheme::Light.glass_tint(0.78)
        );
    }

    #[test]
    fn low_tint_keeps_a_diffused_lens_with_distinct_clear_and_lite_options() {
        let style = BackgroundStyle::LiquidGlass;
        for theme in [ResolvedTheme::Dark, ResolvedTheme::Light] {
            let tint = |t| theme.background_tint(style, t).a;
            assert_eq!(tint(0.), 0);
            assert!((10..=12).contains(&tint(0.2)));
            assert_eq!(tint(1.), theme.background_tint_base(style).a);
            assert!((1..=100).all(|step| {
                let t = step as f32 / 100.;
                (0..=2).contains(&(i16::from(tint(t)) - i16::from(tint(t - 0.01))))
            }));
            assert!(tint(0.2) < tint(0.8));
            assert!(tint(0.8) < tint(1.));
        }
        assert!(style.blur_radius_dip() > 0.);
        assert!(style.blur_radius_dip() < BackgroundStyle::Crystal.blur_radius_dip());
        assert_eq!(BackgroundStyle::ClearGlass.blur_radius_dip(), 0.);
        assert!(!BackgroundStyle::LiquidLite.uses_native_backdrop());
    }

    #[test]
    fn background_tint_scales_across_all_styles() {
        let dark = Palette::dark();
        let light = Palette::light();

        assert_eq!(
            dark.dock_background(BackgroundStyle::LiquidGlass, 0.78),
            Color::rgba(24, 22, 33, 80)
        );
        assert_eq!(
            light.dock_background(BackgroundStyle::LiquidGlass, 0.78),
            Color::rgba(240, 239, 246, 78)
        );
        assert_eq!(
            dark.dock_background(BackgroundStyle::LiquidGlass, 0.0),
            Color::rgba(24, 22, 33, 0)
        );
        assert_eq!(
            dark.dock_background(BackgroundStyle::Crystal, 0.78),
            Color::rgba(26, 32, 54, 37)
        );
        assert_eq!(
            light.dock_background(BackgroundStyle::Crystal, 0.78),
            Color::rgba(248, 250, 255, 42)
        );
        assert_eq!(
            dark.dock_background(BackgroundStyle::ClearGlass, 0.78),
            Color::rgba(22, 28, 48, 34)
        );
        assert_eq!(
            light.dock_background(BackgroundStyle::ClearGlass, 0.78),
            Color::rgba(250, 252, 255, 39)
        );
        assert_eq!(
            dark.dock_background(BackgroundStyle::Translucent, 0.78),
            dark.dock_glass(0.78)
        );
        assert_eq!(
            dark.dock_background(BackgroundStyle::Transparent, 1.0),
            Color::TRANSPARENT
        );
        assert_eq!(
            light.dock_background(BackgroundStyle::Transparent, 0.5),
            Color::TRANSPARENT
        );
        assert_eq!(
            dark.dock_background(BackgroundStyle::ClearGlass, 0.0),
            Color::rgba(22, 28, 48, 0)
        );
    }

    #[test]
    fn color_mix_hits_endpoints() {
        let a = Color::rgb(0, 0, 0);
        let b = Color::rgb(255, 255, 255);
        assert_eq!(a.mix(b, 0.0), a);
        assert_eq!(a.mix(b, 1.0), b);
        assert_eq!(a.mix(b, 0.5), Color::rgb(128, 128, 128));
    }

    #[test]
    fn accent_changes_with_theme() {
        let dark = Palette::dark().with_accent(AccentColor::Teal);
        let light = Palette::light().with_accent(AccentColor::Teal);
        assert_eq!(dark.accent, AccentColor::Teal.dark());
        assert_eq!(light.accent, AccentColor::Teal.light());
        assert_ne!(dark.accent, light.accent);
    }

    #[test]
    fn accent_round_trips() {
        let json = serde_json::to_string(&AccentColor::Violet).expect("serialize");
        assert_eq!(json, "\"violet\"");
        let restored: AccentColor = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(restored, AccentColor::Violet);
    }

    #[test]
    fn motion_accent_is_blue_violet_and_follows_the_accent() {
        let blue = Palette::dark().with_accent(AccentColor::Blue);
        let violet = Palette::dark().with_accent(AccentColor::Violet);
        assert_ne!(blue.motion_accent, blue.accent);
        assert_ne!(violet.motion_accent, violet.accent);
        assert_ne!(blue.motion_accent, violet.motion_accent);
        assert!(blue.motion_accent.b > blue.motion_accent.g);
    }
}
