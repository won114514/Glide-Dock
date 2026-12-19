//! Backend-agnostic text measurement and rasterization contract for `dock-render`.

use dock_core::Color as ThemeColor;
use tiny_skia::Pixmap;

/// Font weight selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Weight {
    /// Regular text.
    Regular,
    /// Semibold text (titles, menu accents).
    Semibold,
}

/// Abstracts font lookup, text measurement, and grayscale glyph drawing.
///
/// Desktop builds inject a Win32 DirectWrite backend so `glide-dock.exe` avoids
/// loading megabytes of raw TrueType font files into heap memory.
pub trait TextBackend: Send + Sync {
    /// Returns `true` when at least one font face can render glyphs.
    fn is_available(&self) -> bool;

    /// Measures the advance width of a single line of text in pixels.
    fn measure(&self, text: &str, size: f32, weight: Weight) -> f32;

    /// Returns a visually centered baseline coordinate around `center_y`.
    fn centered_baseline(&self, center_y: f32, size: f32) -> f32;

    /// Draws `text` at `(x, baseline)` onto `pixmap`.
    #[allow(clippy::too_many_arguments)]
    fn draw(
        &self,
        pixmap: &mut Pixmap,
        text: &str,
        x: f32,
        baseline: f32,
        size: f32,
        color: ThemeColor,
        weight: Weight,
    );

    /// Truncates `text` with `...` when wider than `max_width`.
    fn ellipsize(&self, text: &str, max_width: f32, size: f32, weight: Weight) -> String {
        ellipsize_text(self, text, max_width, size, weight)
    }

    /// Truncates `text` with `...` when wider than `max_width`, returning the
    /// final measured width to avoid a redundant measurement pass.
    fn ellipsize_with_width(
        &self,
        text: &str,
        max_width: f32,
        size: f32,
        weight: Weight,
    ) -> (String, f32) {
        ellipsize_text_with_width(self, text, max_width, size, weight)
    }

    /// Draws a single centered line around `(center_x, center_y)`.
    #[allow(clippy::too_many_arguments)]
    fn draw_line_centered(
        &self,
        pixmap: &mut Pixmap,
        text: &str,
        center_x: f32,
        center_y: f32,
        size: f32,
        color: ThemeColor,
        weight: Weight,
    ) {
        if !self.is_available() || text.is_empty() || color.a == 0 {
            return;
        }
        let width = self.measure(text, size, weight);
        let baseline = self.centered_baseline(center_y, size);
        self.draw(
            pixmap,
            text,
            center_x - width / 2.0,
            baseline,
            size,
            color,
            weight,
        );
    }
}

/// Default text truncation helper shared across backends.
pub fn ellipsize_text<T: TextBackend + ?Sized>(
    backend: &T,
    text: &str,
    max_width: f32,
    size: f32,
    weight: Weight,
) -> String {
    ellipsize_text_with_width(backend, text, max_width, size, weight).0
}

/// Default text truncation helper returning both the fitted text and its width.
pub fn ellipsize_text_with_width<T: TextBackend + ?Sized>(
    backend: &T,
    text: &str,
    max_width: f32,
    size: f32,
    weight: Weight,
) -> (String, f32) {
    if !backend.is_available() || text.is_empty() {
        return (text.to_string(), 0.0);
    }
    let full_width = backend.measure(text, size, weight);
    if full_width <= max_width {
        return (text.to_string(), full_width);
    }
    let ellipsis = "...";
    let ellipsis_width = backend.measure(ellipsis, size, weight);
    if ellipsis_width >= max_width {
        return (ellipsis.to_string(), ellipsis_width);
    }

    let boundaries: Vec<usize> = text.char_indices().map(|(index, _)| index).collect();
    let mut low = 0usize;
    let mut high = boundaries.len();
    let mut candidate = String::new();
    let mut best_width = ellipsis_width;
    while low < high {
        let mid = low + (high - low) / 2;
        candidate.clear();
        candidate.push_str(&text[..boundaries[mid]]);
        candidate.push_str(ellipsis);
        let width = backend.measure(&candidate, size, weight);
        if width <= max_width {
            best_width = width;
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    let cutoff = low.saturating_sub(1);
    let mut result = text[..boundaries.get(cutoff).copied().unwrap_or(0)].to_string();
    result.push_str(ellipsis);
    (result, best_width)
}

/// A no-op [`TextBackend`] used for headless layouts and tests without system fonts.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoText;

impl TextBackend for NoText {
    fn is_available(&self) -> bool {
        false
    }

    fn measure(&self, _text: &str, _size: f32, _weight: Weight) -> f32 {
        0.0
    }

    fn centered_baseline(&self, center_y: f32, size: f32) -> f32 {
        center_y + size * 0.30
    }

    fn draw(
        &self,
        _pixmap: &mut Pixmap,
        _text: &str,
        _x: f32,
        _baseline: f32,
        _size: f32,
        _color: ThemeColor,
        _weight: Weight,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FixedWidthText;

    impl TextBackend for FixedWidthText {
        fn is_available(&self) -> bool {
            true
        }

        fn measure(&self, text: &str, size: f32, _weight: Weight) -> f32 {
            text.chars().count() as f32 * size * 0.5
        }

        fn centered_baseline(&self, center_y: f32, size: f32) -> f32 {
            center_y + size * 0.30
        }

        fn draw(
            &self,
            _pixmap: &mut Pixmap,
            _text: &str,
            _x: f32,
            _baseline: f32,
            _size: f32,
            _color: ThemeColor,
            _weight: Weight,
        ) {
        }
    }

    #[test]
    fn no_text_is_safe_and_inert() {
        let fonts = NoText;
        assert!(!fonts.is_available());
        assert_eq!(fonts.measure("hello", 14.0, Weight::Regular), 0.0);
        assert_eq!(fonts.centered_baseline(16.0, 10.0), 19.0);
        let mut pixmap = Pixmap::new(32, 32).expect("pixmap");
        fonts.draw(
            &mut pixmap,
            "hello",
            0.0,
            20.0,
            14.0,
            ThemeColor::rgb(255, 255, 255),
            Weight::Regular,
        );
        assert!(pixmap.pixels().iter().all(|pixel| pixel.alpha() == 0));
    }

    #[test]
    fn ellipsize_fits_budget() {
        let fonts = FixedWidthText;
        let text = "A very long application name that will not fit";
        let max = 120.0;
        let short = fonts.ellipsize(text, max, 14.0, Weight::Regular);
        assert!(short.ends_with("..."));
        assert!(fonts.measure(&short, 14.0, Weight::Regular) <= max + 0.5);
    }
}
