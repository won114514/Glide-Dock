//! Per-pixel Win32 hit testing comes from the layered DIB. Its one-bit coverage
//! is independent of the DirectComposition visual layered over it.

use dock_platform_windows::{LayeredSurface, Result};
use dock_render::{DockFrame, HitShape};
use windows::Win32::Foundation::RECT;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Span(i32, i32);

#[derive(Default)]
struct SpanRows {
    y_start: usize,
    y_end: usize,
    offsets: Vec<u32>,
    spans: Vec<Span>,
}

impl SpanRows {
    fn clear(&mut self) {
        self.y_start = 0;
        self.y_end = 0;
        self.offsets.clear();
        self.spans.clear();
    }

    fn row(&self, y: usize) -> &[Span] {
        if y < self.y_start || y >= self.y_end {
            return &[];
        }
        let idx = y - self.y_start;
        let start = self.offsets[idx] as usize;
        let end = self.offsets[idx + 1] as usize;
        &self.spans[start..end]
    }
}

#[derive(Default)]
pub(super) struct InputMask {
    displayed: SpanRows,
    next: SpanRows,
    counts: Vec<u32>,
    write_pos: Vec<u32>,
    last_width: u32,
    last_height: u32,
    last_clip_bottom: Option<u32>,
    last_shapes_valid: bool,
}

impl InputMask {
    pub(super) fn present(
        &mut self,
        surface: &mut LayeredSurface,
        frame: &DockFrame,
        prev_hit_shapes: &[HitShape],
    ) -> Result<()> {
        let clip_rows = frame
            .clip_bottom
            .map(|y| (y.floor().max(0.0) as u32).min(frame.height))
            .filter(|&y| y < frame.height);
        if surface.has_valid_input_mask()
            && self.last_shapes_valid
            && self.last_width == frame.width
            && self.last_height == frame.height
            && self.last_clip_bottom == clip_rows
            && prev_hit_shapes == frame.hit_shapes.as_slice()
        {
            return Ok(());
        }
        self.last_shapes_valid = false;
        let width = frame.width as i32;
        let height = frame.height as i32;
        let effective_height = clip_rows.unwrap_or(frame.height) as i32;
        build_rows(
            &mut self.next,
            &mut self.counts,
            &mut self.write_pos,
            width,
            height,
            effective_height,
            &frame.hit_shapes,
        );
        surface.update_input_mask(frame.width, frame.height, |pixels, rebuild| {
            diff_span_rows(pixels, width as usize, &self.displayed, &self.next, rebuild)
        })?;
        std::mem::swap(&mut self.displayed, &mut self.next);
        self.last_width = frame.width;
        self.last_height = frame.height;
        self.last_clip_bottom = clip_rows;
        self.last_shapes_valid = true;
        Ok(())
    }

    /// Marks the previous shape cache invalid so the next frame does not skip
    /// updating even if its shapes match the caller's stale slice.
    pub(super) fn invalidate(&mut self) {
        self.last_shapes_valid = false;
    }

    /// Releases transient scratch buffers while retaining `displayed`
    /// so incremental diffing keeps working on the next wake.
    pub(super) fn trim(&mut self) {
        self.next = SpanRows::default();
        self.counts = Vec::new();
        self.write_pos = Vec::new();
    }
}

fn diff_span_rows(
    pixels: &mut [u32],
    width: usize,
    displayed: &SpanRows,
    next: &SpanRows,
    rebuild: bool,
) -> Option<RECT> {
    let (y_min, y_max) = if rebuild {
        (next.y_start, next.y_end)
    } else {
        match (
            displayed.y_start < displayed.y_end,
            next.y_start < next.y_end,
        ) {
            (false, false) => return None,
            (true, false) => (displayed.y_start, displayed.y_end),
            (false, true) => (next.y_start, next.y_end),
            (true, true) => (
                displayed.y_start.min(next.y_start),
                displayed.y_end.max(next.y_end),
            ),
        }
    };
    let mut dirty = None;
    for y in y_min..y_max {
        let spans = next.row(y);
        let old = if rebuild { &[][..] } else { displayed.row(y) };
        if old == spans {
            continue;
        }
        let row = &mut pixels[y * width..][..width];
        let mut paint = |span: Span, hit: bool| {
            // Minimum nonzero alpha. The DComp layer provides the
            // artwork, including pixels outside these spans.
            row[span.0 as usize..span.1 as usize].fill(if hit { 0x0100_0000 } else { 0 });
            extend_dirty(&mut dirty, span, y as i32);
        };
        difference(old, spans, |span| paint(span, false));
        difference(spans, old, |span| paint(span, true));
    }
    dirty
}

fn build_rows(
    out: &mut SpanRows,
    counts: &mut Vec<u32>,
    write_pos: &mut Vec<u32>,
    width: i32,
    height: i32,
    effective_height: i32,
    shapes: &[HitShape],
) {
    let max_y = effective_height.clamp(0, height);
    let mut min_row = max_y;
    let mut max_row = 0i32;
    for shape in shapes {
        let top = (shape.rect.top().ceil() as i32).clamp(0, max_y);
        let bottom = (shape.rect.bottom().ceil() as i32).clamp(top, max_y);
        if top < bottom {
            min_row = min_row.min(top);
            max_row = max_row.max(bottom);
        }
    }
    if min_row >= max_row || width <= 0 {
        out.clear();
        return;
    }

    let row_count = (max_row - min_row) as usize;
    counts.clear();
    counts.resize(row_count, 0);
    let mut total_spans = 0usize;
    for shape in shapes {
        let top = (shape.rect.top().ceil() as i32).clamp(min_row, max_row);
        let bottom = (shape.rect.bottom().ceil() as i32).clamp(top, max_row);
        for y in top..bottom {
            if let Some((left, right)) = shape.span(y) {
                let left = left.max(0);
                let right = right.min(width);
                if left < right {
                    counts[(y - min_row) as usize] += 1;
                    total_spans += 1;
                }
            }
        }
    }
    if total_spans == 0 {
        out.clear();
        return;
    }

    out.y_start = min_row as usize;
    out.y_end = max_row as usize;
    out.offsets.clear();
    out.offsets.reserve(row_count + 1);
    write_pos.clear();
    write_pos.reserve(row_count);
    let mut acc = 0u32;
    for &count in counts.iter() {
        out.offsets.push(acc);
        write_pos.push(acc);
        acc += count;
    }
    out.offsets.push(acc);

    out.spans.resize(total_spans, Span(0, 0));
    for shape in shapes {
        let top = (shape.rect.top().ceil() as i32).clamp(min_row, max_row);
        let bottom = (shape.rect.bottom().ceil() as i32).clamp(top, max_row);
        for y in top..bottom {
            if let Some((left, right)) = shape.span(y) {
                let left = left.max(0);
                let right = right.min(width);
                if left < right {
                    let slot = (y - min_row) as usize;
                    let idx = write_pos[slot] as usize;
                    out.spans[idx] = Span(left, right);
                    write_pos[slot] += 1;
                }
            }
        }
    }

    // Merge overlapping/adjacent spans in-place; skip sorting single-span rows.
    let mut read_start = 0usize;
    let mut write_end = 0usize;
    out.offsets[0] = 0;
    for r in 0..row_count {
        let read_end = out.offsets[r + 1] as usize;
        let len = read_end - read_start;
        if len == 1 {
            out.spans[write_end] = out.spans[read_start];
            write_end += 1;
        } else if len > 1 {
            out.spans[read_start..read_end].sort_unstable();
            let mut prev = out.spans[read_start];
            for i in (read_start + 1)..read_end {
                let cur = out.spans[i];
                if cur.0 <= prev.1 {
                    prev.1 = prev.1.max(cur.1);
                } else {
                    out.spans[write_end] = prev;
                    write_end += 1;
                    prev = cur;
                }
            }
            out.spans[write_end] = prev;
            write_end += 1;
        }
        read_start = read_end;
        out.offsets[r + 1] = write_end as u32;
    }
    out.spans.truncate(write_end);
}

// Visit just the pixels in `source` that are absent from `subtract`.
fn difference(source: &[Span], subtract: &[Span], mut emit: impl FnMut(Span)) {
    let mut index = 0;
    for &Span(mut left, right) in source {
        while let Some(&Span(cut_left, cut_right)) = subtract.get(index) {
            if cut_left >= right {
                break;
            }
            if left < cut_left {
                emit(Span(left, cut_left));
            }
            left = left.max(cut_right);
            if left >= right {
                break;
            }
            index += 1;
        }
        if left < right {
            emit(Span(left, right));
        }
    }
}

fn extend_dirty(dirty: &mut Option<RECT>, span: Span, y: i32) {
    if let Some(dirty) = dirty {
        dirty.left = dirty.left.min(span.0);
        dirty.right = dirty.right.max(span.1);
        dirty.bottom = y + 1;
    } else {
        *dirty = Some(RECT {
            left: span.0,
            top: y,
            right: span.1,
            bottom: y + 1,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dock_core::Rect;

    fn reference_mask(
        width: usize,
        height: usize,
        effective_height: i32,
        shapes: &[HitShape],
    ) -> Vec<u32> {
        let mut out = vec![0u32; width * height];
        let max_y = effective_height.clamp(0, height as i32);
        for shape in shapes {
            let top = (shape.rect.top().ceil() as i32).clamp(0, max_y);
            let bottom = (shape.rect.bottom().ceil() as i32).clamp(top, max_y);
            for y in top..bottom {
                if let Some((left, right)) = shape.span(y) {
                    let l = left.max(0).min(width as i32) as usize;
                    let r = right.max(0).min(width as i32) as usize;
                    if l < r {
                        out[y as usize * width + l..y as usize * width + r].fill(0x0100_0000);
                    }
                }
            }
        }
        out
    }

    #[test]
    fn mask_clips_and_unions_rounded_background_and_icon() {
        let shapes = [
            HitShape {
                rect: Rect::new(2.0, 2.0, 12.0, 12.0),
                radius: 6.0,
            },
            HitShape {
                rect: Rect::new(6.0, -1.0, 4.0, 8.0),
                radius: 0.0,
            },
        ];
        let mut rows = SpanRows::default();
        let (mut counts, mut write_pos) = (Vec::new(), Vec::new());
        build_rows(&mut rows, &mut counts, &mut write_pos, 12, 16, 16, &shapes);
        assert_eq!(rows.row(0), [Span(6, 10)]);
        assert_eq!(rows.row(5), [Span(3, 12)]);
        assert_eq!(rows.row(8), [Span(2, 12)]);
        assert!(rows.row(15).is_empty());
    }

    #[test]
    fn flat_span_rows_match_reference_across_resizes_clip_empty_and_trim() {
        let (width, height) = (32usize, 24usize);
        let mut pixels = vec![0u32; width * height];
        let mut mask = InputMask::default();

        let sequence: &[(i32, &[HitShape])] = &[
            (
                24,
                &[
                    HitShape {
                        rect: Rect::new(4.0, 14.0, 24.0, 8.0),
                        radius: 4.0,
                    },
                    HitShape {
                        rect: Rect::new(8.0, 10.0, 6.0, 10.0),
                        radius: 0.0,
                    },
                    HitShape {
                        rect: Rect::new(12.0, 12.0, 8.0, 6.0),
                        radius: 2.0,
                    },
                ],
            ),
            // Same shapes: dirty must be None.
            (
                24,
                &[
                    HitShape {
                        rect: Rect::new(4.0, 14.0, 24.0, 8.0),
                        radius: 4.0,
                    },
                    HitShape {
                        rect: Rect::new(8.0, 10.0, 6.0, 10.0),
                        radius: 0.0,
                    },
                    HitShape {
                        rect: Rect::new(12.0, 12.0, 8.0, 6.0),
                        radius: 2.0,
                    },
                ],
            ),
            // Shrink active band via clip_bottom.
            (
                16,
                &[
                    HitShape {
                        rect: Rect::new(4.0, 14.0, 24.0, 8.0),
                        radius: 4.0,
                    },
                    HitShape {
                        rect: Rect::new(8.0, 10.0, 6.0, 10.0),
                        radius: 0.0,
                    },
                ],
            ),
            // Clear to empty.
            (24, &[]),
            // Expand upward after trim().
            (
                24,
                &[HitShape {
                    rect: Rect::new(2.0, 2.0, 28.0, 20.0),
                    radius: 6.0,
                }],
            ),
        ];

        for (step, &(eff_h, shapes)) in sequence.iter().enumerate() {
            if step == 4 {
                mask.trim();
            }
            let rebuild = step == 0;
            build_rows(
                &mut mask.next,
                &mut mask.counts,
                &mut mask.write_pos,
                width as i32,
                height as i32,
                eff_h,
                shapes,
            );
            let dirty = diff_span_rows(&mut pixels, width, &mask.displayed, &mask.next, rebuild);
            if step == 1 {
                assert_eq!(dirty, None);
            } else {
                assert!(dirty.is_some(), "step {step} should report dirty rect");
            }
            let expected = reference_mask(width, height, eff_h, shapes);
            assert_eq!(pixels, expected, "step {step} mismatch");
            std::mem::swap(&mut mask.displayed, &mut mask.next);
        }
    }

    #[test]
    fn touching_shapes_do_not_repaint_unchanged_pixels() {
        let before = [Span(2, 8), Span(9, 12)];
        let after = [Span(0, 4), Span(5, 11)];
        let mut clear = Vec::new();
        let mut paint = Vec::new();
        difference(&before, &after, |span| clear.push(span));
        difference(&after, &before, |span| paint.push(span));
        assert_eq!(clear, [Span(4, 5), Span(11, 12)]);
        assert_eq!(paint, [Span(0, 2), Span(8, 9)]);
    }
}
