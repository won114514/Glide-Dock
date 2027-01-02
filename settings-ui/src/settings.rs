//! Field definitions and actions shared by navigation, search and input devices.
use dock_core::{
    models::{
        AutoHideMode, BackgroundStyle, DockFont, DockLayer, HotkeyBinding, HotkeyModifiers,
        HoverPreset, LaunchPreset, RenderMode,
    },
    settings_ipc::*,
    theme::{AccentColor, ThemeMode},
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Page {
    #[default]
    General,
    Appearance,
    Behavior,
    Motion,
    Diagnostics,
    About,
    Announcements,
    Support,
    Licenses,
}
impl Page {
    pub const NAV: [Self; 6] = [
        Self::General,
        Self::Appearance,
        Self::Behavior,
        Self::Motion,
        Self::Diagnostics,
        Self::About,
    ];
    pub fn title(self) -> &'static str {
        match self {
            Self::General => "常规",
            Self::Appearance => "外观",
            Self::Behavior => "行为",
            Self::Motion => "动画",
            Self::Diagnostics => "诊断与维护",
            Self::About => "关于",
            Self::Announcements => "官方公告",
            Self::Support => "支持 Glide-Dock",
            Self::Licenses => "开源鸣谢",
        }
    }
    pub fn glyph(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Appearance => "appearance",
            Self::Behavior => "behavior",
            Self::Motion => "motion",
            Self::Diagnostics => "diagnostics",
            Self::Announcements => "announcements",
            Self::About => "about",
            Self::Support => "support",
            Self::Licenses => "licenses",
        }
    }
    pub fn parent(self) -> Self {
        match self {
            Self::Announcements | Self::Support | Self::Licenses => Self::About,
            _ => self,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Slider {
    Opacity,
    Size,
    Spacing,
    Padding,
    Radius,
    Edge,
    Offset,
    Delay,
    Scale,
    Hover,
    Elasticity,
    Range,
}
impl Slider {
    pub fn range(self) -> (f32, f32, f32, &'static str) {
        match self {
            Self::Opacity | Self::Elasticity => (0., 100., 1., "%"),
            Self::Size => (24., 128., 1., "DIP"),
            Self::Spacing => (0., 48., 1., "DIP"),
            Self::Padding => (4., 48., 1., "DIP"),
            Self::Radius => (0., 64., 1., "DIP"),
            Self::Edge => (0., 200., 1., "DIP"),
            Self::Offset => (-500., 500., 1., "DIP"),
            Self::Delay => (100., 1500., 50., "ms"),
            Self::Scale => (1.05, 3.5, 0.05, "×"),
            Self::Hover => (80., 400., 5., "ms"),
            Self::Range => (0.5, 8., 0.1, "格"),
        }
    }
    pub fn snap(self, x: f32) -> f32 {
        let (min, max, step, _) = self.range();
        (min + ((x - min) / step).round() * step).clamp(min, max)
    }
    pub fn value(self, v: &SettingsValues) -> f32 {
        let a = &v.appearance;
        let m = &v.motion;
        match self {
            Self::Opacity => a.opacity * 100.,
            Self::Size => a.icon_size,
            Self::Spacing => a.spacing,
            Self::Padding => a.padding,
            Self::Radius => a.corner_radius,
            Self::Edge => a.edge_margin,
            Self::Offset => v.monitor.offset,
            Self::Delay => v.behavior.auto_hide_delay_ms as f32,
            Self::Scale => m.max_scale,
            Self::Hover => m.hover_ms as f32,
            Self::Elasticity => m.elasticity * 100.,
            Self::Range => m.range_slots,
        }
    }
    fn set(self, v: &mut SettingsValues, x: f32) {
        let n = self.snap(x);
        let a = &mut v.appearance;
        let m = &mut v.motion;
        match self {
            Self::Opacity => a.opacity = n / 100.,
            Self::Size => a.icon_size = n,
            Self::Spacing => a.spacing = n,
            Self::Padding => a.padding = n,
            Self::Radius => a.corner_radius = n,
            Self::Edge => a.edge_margin = n,
            Self::Offset => v.monitor.offset = n,
            Self::Delay => v.behavior.auto_hide_delay_ms = n as u32,
            Self::Scale => m.max_scale = n,
            Self::Hover => m.hover_ms = n as u32,
            Self::Elasticity => m.elasticity = n / 100.,
            Self::Range => m.range_slots = n,
        }
    }
}

#[derive(Clone)]
pub enum Edit {
    Theme(ThemeMode),
    Accent(AccentColor),
    Chinese(String),
    English(String),
    Startup(bool),
    Method(StartupChoice),
    Material(BackgroundStyle),
    Refraction(bool),
    PreciseRefraction(bool),
    RenderMode(RenderMode),
    Number(Slider, f32),
    Layer(DockLayer),
    Hide(bool),
    Timing(AutoHideMode),
    Reveal(bool),
    Yield(bool),
    Shortcut(bool),
    Key(HotkeyBinding),
    Magnify(bool),
    Focus(bool),
    Launch(bool),
    Tooltip(bool),
    Indicator(bool),
    Lock(bool),
    Motion(bool),
    Reduced(bool),
    Hover(HoverPreset),
    Animation(LaunchPreset),
    Check(bool),
    Interval(u32),
    Notify(bool),
    Source(ReleaseRouteMode),
    Receive(bool),
    Popup(bool),
}
impl Edit {
    /// Edit only the chosen field on the most recent host snapshot, including for long slider drags.
    pub fn apply(self, d: &mut UiBootstrap) -> SettingsCommand {
        use SettingsCommand as Cmd;
        let v = &mut d.values;
        let a = &mut v.appearance;
        let b = &mut v.behavior;
        let m = &mut v.motion;
        let u = &mut d.update_view;
        let n = &mut d.announcements_view;
        let mut shared = |edit: AppearanceEdit| {
            edit.apply(a);
            Cmd::SetAppearance(edit)
        };
        match self {
            Self::Theme(x) => return shared(AppearanceEdit::Theme(x)),
            Self::Material(x) => return shared(AppearanceEdit::Material(x)),
            Self::RenderMode(x) => return shared(AppearanceEdit::RenderMode(x)),
            Self::Layer(x) => return shared(AppearanceEdit::Layer(x)),
            Self::Accent(x) => a.accent = x,
            Self::Chinese(x) => a.dock_font = DockFont::from_id(&x),
            Self::English(x) => a.dock_font_en = DockFont::from_en_id(&x),
            Self::Startup(enabled) => {
                d.startup_enabled = enabled;
                return Cmd::SetStartup {
                    enabled,
                    mode: d.startup_mode,
                };
            }
            Self::Method(mode) => {
                d.startup_mode = mode;
                return if d.startup_enabled {
                    Cmd::SetStartup {
                        enabled: true,
                        mode,
                    }
                } else {
                    Cmd::SetStartupMode(mode)
                };
            }
            Self::Refraction(x) => a.liquid_window_refraction = x,
            Self::PreciseRefraction(x) => {
                // The material can change in the tray while the pointer is down.
                if a.background_style == BackgroundStyle::LiquidGlass && a.liquid_window_refraction
                {
                    a.precise_liquid_refraction = x;
                }
            }
            Self::Number(slider, x) => slider.set(v, x),
            Self::Hide(x) => b.auto_hide = x,
            Self::Timing(x) => b.auto_hide_mode = x,
            Self::Reveal(x) => b.edge_reveal = x,
            Self::Yield(x) => b.yield_to_fullscreen = x,
            Self::Shortcut(x) => b.toggle_hotkey.enabled = x,
            Self::Key(key) => {
                b.toggle_hotkey = HotkeyBinding {
                    enabled: b.toggle_hotkey.enabled,
                    ..key
                }
            }
            Self::Magnify(x) => b.magnification = x,
            Self::Focus(x) => b.focus_running_window = x,
            Self::Launch(x) => b.launch_animation = x,
            Self::Tooltip(x) => b.show_tooltips = x,
            Self::Indicator(x) => b.show_running_indicator = x,
            Self::Lock(x) => b.locked = x,
            Self::Motion(x) => m.enabled = x,
            Self::Reduced(x) => m.respect_reduced_motion = x,
            Self::Hover(x) => m.hover_preset = x,
            Self::Animation(x) => m.launch_preset = x,
            Self::Check(_) | Self::Interval(_) | Self::Notify(_) | Self::Source(_) => {
                match self {
                    Self::Check(x) => u.check_on_startup = x,
                    Self::Interval(x) => u.check_interval_hours = x,
                    Self::Notify(x) => u.notify_popup = x,
                    Self::Source(x) => u.route_mode = x,
                    _ => {}
                }
                return Cmd::SetUpdateConfig {
                    check_on_startup: u.check_on_startup,
                    check_interval_hours: u.check_interval_hours,
                    notify_popup: u.notify_popup,
                    route_mode: u.route_mode,
                };
            }
            Self::Receive(_) | Self::Popup(_) => {
                if let Self::Receive(x) = self {
                    n.enabled = x
                } else if let Self::Popup(x) = self {
                    n.popup_enabled = x
                }
                return Cmd::SetAnnouncementConfig {
                    enabled: n.enabled,
                    popup_enabled: n.popup_enabled,
                };
            }
        }
        v.normalize();
        Cmd::Apply(Box::new(v.clone()))
    }
}

pub fn preset(key: u32) -> HotkeyBinding {
    if key == 0 {
        return HotkeyBinding::default_toggle();
    }
    HotkeyBinding {
        enabled: true,
        key,
        modifiers: HotkeyModifiers {
            alt: true,
            ..Default::default()
        },
    }
}
pub fn show_yield(v: &SettingsValues) -> bool {
    v.appearance.layer != DockLayer::Desktop || v.behavior.auto_hide || v.behavior.edge_reveal
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn each_page_has_its_own_outline_glyph() {
        use gpui::AssetSource;
        let mut seen = std::collections::HashSet::new();
        for page in
            Page::NAV
                .into_iter()
                .chain([Page::Announcements, Page::Support, Page::Licenses])
        {
            let name = page.glyph();
            let svg = crate::assets::Assets.load(name).unwrap().unwrap();
            let markup = std::str::from_utf8(svg.as_ref()).unwrap();
            assert!(markup.contains(r#"viewBox="0 0 24 24""#), "{page:?}");
            assert!(markup.contains(r#"fill="none""#), "{page:?}");
            assert!(seen.insert(svg), "duplicate icon for {page:?}");
        }
    }

    #[test]
    fn all_numeric_controls_roundtrip_and_clamp() {
        use Slider::*;
        let mut v = SettingsValues::default();
        for s in [
            Opacity, Size, Spacing, Padding, Radius, Edge, Offset, Delay, Scale, Hover, Elasticity,
            Range,
        ] {
            let (lo, hi, step, _) = s.range();
            for (x, y) in [(lo - 17., lo), (hi + 17., hi), (lo + step * 1.1, lo + step)] {
                s.set(&mut v, x);
                v.normalize();
                assert!((s.value(&v) - y).abs() < 0.001, "{s:?} {}", s.value(&v));
            }
        }
    }
}
