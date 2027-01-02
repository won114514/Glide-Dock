//! Single-line editor for settings search and installer destinations. GPUI reports IME ranges in UTF-16, Rust slices in UTF-8.
use gpui::{prelude::*, *};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

fn byte_at(s: &str, utf16: usize) -> usize {
    let mut used = 0;
    for (i, c) in s.char_indices() {
        used += c.len_utf16();
        if used > utf16 {
            return i;
        }
    }
    s.len()
}
fn bytes(s: &str, r: Range<usize>) -> Range<usize> {
    let start = byte_at(s, r.start);
    start..byte_at(s, r.end).max(start)
}
type ShapeRuns = fn(&str, TextRun, &App) -> Vec<TextRun>;

/// User edits only. Loading a value from the model does not edit it again.
pub struct Edited;
impl EventEmitter<Edited> for TextInput {}

pub struct TextInput {
    role: Role,
    shape_runs: Option<ShapeRuns>,
    pub focus: FocusHandle,
    pub text: String,
    pub hint: &'static str,
    anchor: usize,
    caret: usize,
    pub marked: Option<Range<usize>>,
    layout: Option<(ShapedLine, Pixels)>,
}
impl TextInput {
    pub fn new(hint: &'static str, cx: &mut Context<Self>) -> Self {
        Self {
            role: Role::TextInput,
            shape_runs: None,
            focus: cx.focus_handle().tab_stop(true),
            text: String::new(),
            anchor: 0,
            caret: 0,
            marked: None,
            layout: None,
            hint,
        }
    }
    pub fn search(hint: &'static str, shape_runs: ShapeRuns, cx: &mut Context<Self>) -> Self {
        Self {
            role: Role::SearchInput,
            shape_runs: Some(shape_runs),
            ..Self::new(hint, cx)
        }
    }
    pub fn clear(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.set_text(String::new(), w, cx);
    }
    pub fn set_text(&mut self, text: String, w: &mut Window, cx: &mut Context<Self>) {
        self.text = text;
        self.anchor = self.text.len();
        self.caret = self.anchor;
        self.layout = None;
        self.marked = None;
        w.notify_text_input_changed(&self.focus);
        cx.notify()
    }
    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }
    fn utf16(&self, i: usize) -> usize {
        self.text[..i].encode_utf16().count()
    }
    fn offsets(&self, r: Range<usize>) -> Range<usize> {
        self.utf16(r.start)..self.utf16(r.end)
    }
    fn hit(&self, x: Pixels) -> usize {
        self.layout
            .as_ref()
            .filter(|(l, _)| l.text.as_ref() == self.text.as_str())
            .map(|(l, start)| l.closest_index_for_x(x - *start))
            .unwrap_or(self.text.len())
    }
    fn change(
        &mut self,
        range: Option<Range<usize>>,
        s: &str,
        ime: bool,
        sel: Option<Range<usize>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let r = range
            .map(|r| bytes(&self.text, r))
            .or_else(|| self.marked.take())
            .unwrap_or_else(|| self.selection());
        let clean = s.replace(['\n', '\r', '\t'], " ");
        let start = r.start;
        let end = start + clean.len();
        self.text.replace_range(r, &clean);
        self.marked = ime.then_some(start..end);
        self.anchor = end;
        self.caret = end;
        if let Some(sel) = sel {
            let range = bytes(&clean, sel);
            self.anchor = start + range.start;
            self.caret = start + range.end;
        }
        w.notify_text_input_changed(&self.focus);
        cx.emit(Edited);
        cx.notify();
    }
    fn key(&mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        let k = &event.keystroke;
        let r = self.selection();
        let left = self.text[..self.caret]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i);
        let right = self.caret
            + self.text[self.caret..]
                .graphemes(true)
                .next()
                .map_or(0, str::len);
        match (k.modifiers.control, k.key.as_str()) {
            (true, "a") => {
                self.anchor = 0;
                self.caret = self.text.len()
            }
            (true, "c" | "x") => {
                if !r.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(self.text[r].to_owned()));
                    if k.key == "x" {
                        self.change(None, "", false, None, w, cx)
                    }
                }
            }
            (true, "v") => {
                if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
                    self.change(None, &text, false, None, w, cx)
                }
            }
            (false, "backspace" | "delete") => {
                if r.is_empty() {
                    self.anchor = if k.key == "backspace" { left } else { right };
                }
                self.change(None, "", false, None, w, cx)
            }
            (false, "left" | "right" | "home" | "end") => {
                let collapse = !r.is_empty() && !k.modifiers.shift;
                self.caret = match k.key.as_str() {
                    "home" => 0,
                    "end" => self.text.len(),
                    "left" if collapse => r.start,
                    "left" => left,
                    _ if collapse => r.end,
                    _ => right,
                };
                if !k.modifiers.shift {
                    self.anchor = self.caret
                }
            }
            _ => return,
        }
        w.notify_text_selection_changed(&self.focus);
        cx.stop_propagation();
        cx.notify()
    }
}
impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        r: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = bytes(&self.text, r);
        *actual = Some(self.offsets(range.clone()));
        Some(self.text[range].to_owned())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.offsets(self.selection()),
            reversed: self.caret < self.anchor,
        })
    }
    fn set_selected_text_range(&mut self, r: Range<usize>, w: &mut Window, cx: &mut Context<Self>) {
        let range = bytes(&self.text, r);
        self.anchor = range.start;
        self.caret = range.end;
        w.notify_text_selection_changed(&self.focus);
        cx.notify()
    }
    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.utf16(self.text.len()))
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.clone().map(|r| self.offsets(r))
    }
    fn unmark_text(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.marked.take().is_some() {
            cx.emit(Edited);
        }
        w.notify_text_input_changed(&self.focus);
        cx.notify()
    }
    fn replace_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        s: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change(r, s, false, None, w, cx)
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        s: &str,
        sel: Option<Range<usize>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change(r, s, true, sel, w, cx)
    }
    fn bounds_for_range(
        &mut self,
        r: Range<usize>,
        b: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (line, x) = self.layout.as_ref()?;
        let selection = bytes(&self.text, r);
        Some(Bounds::from_corners(
            point(*x + line.x_for_index(selection.start), b.top()),
            point(*x + line.x_for_index(selection.end), b.bottom()),
        ))
    }
    fn character_index_for_point(
        &mut self,
        p: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.utf16(self.hit(p.x)))
    }
}
impl Render for TextInput {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let focus = self.focus.clone();
        let selected = focus.is_focused(w);
        let empty = self.text.is_empty();
        let display = if empty {
            self.hint.to_owned()
        } else {
            self.text.clone()
        };
        let r = self.selection();
        let caret = self.caret;
        let shape_runs = self.shape_runs;
        let compact = self.role == Role::TextInput && !selected && !empty;
        div()
            .id("text-input")
            .track_focus(&focus)
            .role(self.role)
            .aria_value(self.text.clone())
            .aria_placeholder(self.hint)
            .aria_label(self.hint)
            .flex_1()
            .min_w_0()
            .h(px(22.))
            .overflow_hidden()
            .cursor_text()
            .on_key_down(cx.listener(Self::key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, e: &MouseDownEvent, w, cx| {
                    w.focus(&s.focus, cx);
                    s.caret = s.hit(e.position.x);
                    if !e.modifiers.shift {
                        s.anchor = s.caret
                    }
                    // A shortened path has no one-to-one hit positions. On first
                    // click select it in full, then edit the unabridged value.
                    if e.click_count >= 2
                        || s.layout.as_ref().is_some_and(|(line, _)| {
                            !s.text.is_empty() && line.text.as_ref() != s.text.as_str()
                        })
                    {
                        s.anchor = 0;
                        s.caret = s.text.len()
                    }
                    cx.notify()
                }),
            )
            .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, w, cx| {
                if e.dragging() && s.focus.is_focused(w) {
                    s.caret = s.hit(e.position.x);
                    cx.notify()
                }
            }))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        let style = window.text_style();
                        let mut run = style.to_run(display.len());
                        if empty {
                            run.color = run.color.opacity(0.68);
                        }
                        let runs = match shape_runs {
                            Some(shape) => shape(&display, run, cx),
                            None => vec![run],
                        };
                        let font_size = px(13.);
                        let (line, offset) = if compact {
                            let (visible, visible_runs) = cx
                                .text_system()
                                .line_wrapper(runs[0].font.clone(), font_size)
                                .truncate_line(
                                    display.into(),
                                    bounds.size.width,
                                    "…",
                                    &runs,
                                    TruncateFrom::Middle,
                                );
                            (
                                window.text_system().shape_line(
                                    visible,
                                    font_size,
                                    &visible_runs,
                                    None,
                                ),
                                px(0.),
                            )
                        } else {
                            let line = window.text_system().shape_line(
                                display.into(),
                                font_size,
                                &runs,
                                None,
                            );
                            let offset =
                                (line.x_for_index(caret) + px(2.) - bounds.size.width).max(px(0.));
                            (line, offset)
                        };
                        let x = bounds.left() - offset;
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, entity.clone()),
                            cx,
                        );
                        if selected {
                            let p = x + line.x_for_index(r.start);
                            let width =
                                (line.x_for_index(r.end) - line.x_for_index(r.start)).max(px(1.5));
                            window.paint_quad(fill(
                                Bounds::new(point(p, bounds.top() + px(2.)), size(width, px(18.))),
                                style.color.opacity(if r.is_empty() { 1. } else { 0.2 }),
                            ));
                        }
                        let _ = line.paint(
                            point(x, bounds.top()),
                            bounds.size.height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                        entity.update(cx, |input, _| input.layout = Some((line, x)));
                    },
                )
                .size_full(),
            )
    }
}
#[cfg(test)]
mod tests {
    use super::bytes;
    #[test]
    fn ime_offsets_handle_surrogate_pairs_and_clamp_invalid_input() {
        let s = "图🚀标";
        assert_eq!(&s[bytes(s, 1..3)], "🚀");
        assert_eq!(&s[bytes(s, 3..99)], "标");
        assert_eq!(&s[bytes(s, 2..2)], "");
    }
}
