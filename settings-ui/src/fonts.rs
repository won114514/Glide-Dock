//! Use explicit script runs. DirectWrite's system fallback collection cannot
//! reliably resolve fonts that GPUI loaded privately for this process.
use dock_platform_windows::text::is_cjk_char;
use gpui::{App, Global, IntoElement, RenderOnce, SharedString, StyledText, TextRun, Window};

pub struct FontPair {
    chinese: SharedString,
    english: SharedString,
}

impl Global for FontPair {}

impl Default for FontPair {
    fn default() -> Self {
        Self::new(None, None, false)
    }
}

impl FontPair {
    pub fn new(zh: Option<&str>, en: Option<&str>, follow: bool) -> Self {
        let chinese = zh.map_or_else(|| "Microsoft YaHei UI".into(), SharedString::new);
        let english = if follow && zh.is_some() {
            chinese.clone()
        } else {
            en.map_or_else(|| "Segoe UI".into(), SharedString::new)
        };
        Self { chinese, english }
    }

    fn runs(&self, text: &str, mut base: TextRun) -> Vec<TextRun> {
        let mut runs: Vec<TextRun> = Vec::new();
        for ch in text.chars() {
            let family = if is_cjk_char(ch) {
                &self.chinese
            } else {
                &self.english
            };
            if let Some(last) = runs.last_mut().filter(|r| &r.font.family == family) {
                last.len += ch.len_utf8();
            } else {
                base.len = ch.len_utf8();
                base.font.family = family.clone();
                runs.push(base.clone());
            }
        }
        runs
    }
}

pub fn text_runs(text: &str, base: TextRun, cx: &App) -> Vec<TextRun> {
    if let Some(pair) = cx.try_global::<FontPair>() {
        pair.runs(text, base)
    } else {
        FontPair::default().runs(text, base)
    }
}

#[derive(IntoElement)]
pub struct UiText(pub SharedString);
impl RenderOnce for UiText {
    fn render(self, w: &mut Window, cx: &mut App) -> impl IntoElement {
        let runs = text_runs(&self.0, w.text_style().to_run(self.0.len()), cx);
        StyledText::new(self.0).with_runs(runs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{FontWeight, TextStyle};
    #[test]
    fn mixed_labels_keep_script_boundaries_and_style() {
        let text = "Glide 2，中文𠀀ABC";
        let style = TextStyle {
            font_weight: FontWeight::SEMIBOLD,
            ..Default::default()
        };
        for (en, follow, expected) in [
            (
                Some("Latin"),
                false,
                vec![
                    ("Latin", "Glide 2"),
                    ("中文字体", "，中文𠀀"),
                    ("Latin", "ABC"),
                ],
            ),
            (
                None,
                false,
                vec![
                    ("Segoe UI", "Glide 2"),
                    ("中文字体", "，中文𠀀"),
                    ("Segoe UI", "ABC"),
                ],
            ),
            (None, true, vec![("中文字体", text)]),
        ] {
            let runs =
                FontPair::new(Some("中文字体"), en, follow).runs(text, style.to_run(text.len()));
            assert_eq!(runs.len(), expected.len());
            let mut offset = 0;
            for (run, (family, slice)) in runs.iter().zip(expected) {
                assert_eq!(run.font.family.as_str(), family);
                assert_eq!(run.font.weight, FontWeight::SEMIBOLD);
                assert_eq!(&text[offset..offset + run.len], slice);
                offset += run.len;
            }
            assert_eq!(offset, text.len());
        }
    }
}
