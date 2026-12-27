//! Multi-source DWM thumbnail refraction for Liquid Glass rims.
//!
//! DWM updates every thumbnail inside the compositor, so pixel data never
//! enters this process and screenshot compatibility stays untouched.

use std::collections::HashMap;

use dock_core::Rect;
use dock_core::liquid_glass::{
    edge_displacement_for_bezel, effective_bezel_px, lens_clarity, lens_strip_opacity,
    rounded_rect_gradient,
};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_VISIBLE, DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties,
};
use windows::Win32::Graphics::Gdi::{COMPLEXREGION, GetWindowRgnBox};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetLayeredWindowAttributes, GetWindowDisplayAffinity,
    GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindowVisible, LAYERED_WINDOW_ATTRIBUTES_FLAGS,
    LWA_ALPHA, LWA_COLORKEY, WDA_NONE, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT,
};
use windows::core::BOOL;

use super::GlassSpec;

/// Maximum number of concentric sampling strips per capsule edge.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) const MAX_INTERVALS_PER_EDGE: i32 = 16;

/// Four sides, each with at most two corner pieces and a straight span.
const MAX_RINGS: i32 = 10;

/// Hard upper bound on active DWM thumbnail relationships across all sources.
pub(super) const MAX_TOTAL_THUMBNAILS: usize = 128;

/// Whether a visible window behind the Dock can be refracted via DWM thumbnails
/// or must fall back to the native `HostBackdropBrush` inside its bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SourcePolicy {
    Refract,
    Fallback,
}

/// One front-to-back occlusion interval behind the glass window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct BackdropSource {
    pub hwnd: HWND,
    pub visible_rect: RECT,
    pub window_rect: RECT,
    pub policy: SourcePolicy,
    pub is_desktop: bool,
}

struct Thumbnail(isize);

impl Drop for Thumbnail {
    fn drop(&mut self) {
        unsafe {
            let _ = DwmUnregisterThumbnail(self.0);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct AppliedTile {
    dst: RECT,
    src: RECT,
    opacity: u8,
}

struct TileSlot {
    handle: Thumbnail,
    last_props: Option<AppliedTile>,
}

struct SourcePool {
    tiles: Vec<TileSlot>,
}

#[derive(Clone, Copy, Debug)]
struct BaseStrip {
    dst: RECT,
    src: RECT,
    opacity: u8,
    horizontal: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PlannedTile {
    pub source: HWND,
    pub source_window_rect: RECT,
    pub source_visible_rect: RECT,
    pub is_desktop: bool,
    pub dst: RECT,
    pub src_screen: RECT,
    pub opacity: u8,
}

#[inline]
fn rect_non_empty(rect: RECT) -> bool {
    rect.left < rect.right && rect.top < rect.bottom
}

#[inline]
fn intersect_rect(a: RECT, b: RECT) -> Option<RECT> {
    let hit = RECT {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    };
    rect_non_empty(hit).then_some(hit)
}

#[inline]
fn rect_contains(outer: RECT, inner: RECT) -> bool {
    outer.left <= inner.left
        && outer.top <= inner.top
        && outer.right >= inner.right
        && outer.bottom >= inner.bottom
}

#[inline]
fn translate_rect(rect: RECT, dx: i32, dy: i32) -> RECT {
    RECT {
        left: rect.left + dx,
        top: rect.top + dy,
        right: rect.right + dx,
        bottom: rect.bottom + dy,
    }
}

/// Inset a row to the rounded-rectangle outer contour.
fn inset(radius: f32, depth: f32) -> i32 {
    let y = (radius - depth).max(0.0);
    (radius - (radius * radius - y * y).max(0.0).sqrt()).ceil() as i32
}

fn lerp_edge(base0: i32, base1: i32, dst0: i32, dst1: i32, pos: i32) -> i32 {
    let dst_span = i64::from(dst1 - dst0);
    if dst_span <= 0 {
        return base0;
    }
    let src_span = i64::from(base1 - base0);
    let offset = i64::from(pos - dst0);
    base0 + ((offset * src_span + dst_span / 2) / dst_span) as i32
}

fn map_sub_rect(strip: BaseStrip, sub_dst: RECT) -> RECT {
    RECT {
        left: lerp_edge(
            strip.src.left,
            strip.src.right,
            strip.dst.left,
            strip.dst.right,
            sub_dst.left,
        ),
        top: lerp_edge(
            strip.src.top,
            strip.src.bottom,
            strip.dst.top,
            strip.dst.bottom,
            sub_dst.top,
        ),
        right: lerp_edge(
            strip.src.left,
            strip.src.right,
            strip.dst.left,
            strip.dst.right,
            sub_dst.right,
        ),
        bottom: lerp_edge(
            strip.src.top,
            strip.src.bottom,
            strip.dst.top,
            strip.dst.bottom,
            sub_dst.bottom,
        ),
    }
}

fn clip_strip_bottom(strip: BaseStrip, clip_y: i32) -> Option<BaseStrip> {
    if strip.dst.top >= clip_y {
        return None;
    }
    if strip.dst.bottom <= clip_y {
        return Some(strip);
    }
    let dst = RECT {
        bottom: clip_y,
        ..strip.dst
    };
    let src = map_sub_rect(strip, dst);
    rect_non_empty(src).then_some(BaseStrip { dst, src, ..strip })
}

/// Inverts the monotonic mapping `s(d) = d + displacement(d / bezel)` on `[rim, span]`.
fn solve_dst_for_src(target_s: f32, bezel: f32, rim: i32, span: i32, scale: f32) -> i32 {
    let mut lo = rim as f32;
    let mut hi = span as f32;
    for _ in 0..24 {
        let mid = 0.5 * (lo + hi);
        let t = (mid / bezel).clamp(0.0, 1.0);
        if mid + edge_displacement_for_bezel(t, bezel, scale) < target_s {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    (0.5 * (lo + hi)).round() as i32
}

/// Generates disjoint, SDF-mitered sampling strips around all four edges.
/// Strips are ordered outermost-first so budget capping keeps the strongest
/// optical bands.
fn build_strips(spec: GlassSpec, shifts: &mut Vec<i32>) -> Vec<BaseStrip> {
    let w = spec.width as i32;
    let h = spec.height as i32;
    let scale = spec.dpi_scale.clamp(0.5, 4.0);
    let r = spec.radius.clamp(0.0, w.min(h) as f32 * 0.5);
    let bezel = effective_bezel_px(w as f32, h as f32, scale);
    let rim = (0.75 * scale).round().max(1.0) as i32;
    let span = (bezel.round() as i32).min(w.min(h) / 2);
    if spec.opacity <= 0.0 || span <= rim || w <= 2 * rim || h <= 2 * rim {
        return Vec::new();
    }
    let clip_bottom = spec.clip_bottom_px.map(|px| px as i32).filter(|&px| px < h);
    if matches!(clip_bottom, Some(px) if px <= 0) {
        return Vec::new();
    }

    // One or more source pixels per interval, with no repeated rows. Allocate
    // extra samples where the clarity changes fastest, keeping both axes on
    // the same boundaries. A ring needs at most 4 sides x 3 segments.
    let source_at = |d: f32| d + edge_displacement_for_bezel(d / bezel, bezel, scale);
    let src_start = (source_at(rim as f32).round() as i32).clamp(rim, span - 1);
    // The four sides use one discrete depth profile. Save it before clipping
    // for auto-hide so every window gets the same shift at shared endpoints.
    shifts.resize(rim as usize, src_start - rim);
    let count = (span - src_start).min(MAX_RINGS).min(span - rim);
    let corner_end = r.ceil() as i32;
    let dock_rect = Rect::new(0.0, 0.0, w as f32, h as f32);
    let mut result = Vec::with_capacity((count * 12) as usize);
    let mut a = rim;
    let mut src_a = src_start;
    for i in 1..=count {
        let remaining = count - i;
        let src_b = if remaining == 0 {
            span
        } else if span - src_start == count {
            src_start + i
        } else {
            let fraction = i as f32 / count as f32;
            let (mut lo, mut hi) = (0.0, 1.0);
            for _ in 0..12 {
                let t = 0.5 * (lo + hi);
                if 0.6 * t + 0.4 * (1.0 - lens_clarity(t)) < fraction {
                    lo = t;
                } else {
                    hi = t;
                }
            }
            (source_at(hi * bezel).round() as i32).clamp(src_a + 1, span - remaining)
        };
        let b = if remaining == 0 {
            span
        } else {
            let min_end = (a + 1).max(span - 4 * (span - src_b));
            let max_end = (span - remaining).min(a + 4 * (src_b - src_a));
            solve_dst_for_src(src_b as f32, bezel, rim, span, scale).clamp(min_end, max_end)
        };
        // Several near-identical lip strips can be one bilinear stretch.
        // Leave a and src_a unchanged until the combined interval is emitted.
        if remaining > 0 && b as f32 <= bezel * 0.14 && i == 1 {
            continue;
        }
        shifts.extend((a..b).map(|d| lerp_edge(src_a, src_b, a, b, d) - d));
        let depth = (a + b) as f32 * 0.5;
        let t = (depth / bezel).clamp(0.0, 1.0);
        // Integrate clarity over the strip instead of sampling a single row.
        let weight = u16::from(lens_strip_opacity(a as f32 / bezel, spec.opacity))
            + 4 * u16::from(lens_strip_opacity(t, spec.opacity))
            + u16::from(lens_strip_opacity(b as f32 / bezel, spec.opacity));
        // Keep the aligned final row even for a sub-half-alpha DPI tail.
        let opacity = ((weight + 3) / 6).max(1) as u8;
        let shift = edge_displacement_for_bezel(t, bezel, scale);
        let edge_a = inset(r, a as f32);
        for horizontal in [true, false] {
            // Partition the miter at opposite ends of [a,b) to avoid overlap.
            let (length, thickness, start) = if horizontal {
                (w, h, edge_a.max(a))
            } else {
                (h, w, edge_a.max(b))
            };
            if 2 * start >= length {
                continue;
            }
            let outer = start as f32 + 0.5;
            let (gx, gy) = if horizontal {
                rounded_rect_gradient(outer, depth, dock_rect, r)
            } else {
                rounded_rect_gradient(depth, outer, dock_rect, r)
            };
            let tangent = if horizontal { gx.abs() } else { gy.abs() };
            let end = corner_end.min(length / 2);
            let bend = ((shift * tangent).round() as i32).min((end - start) / 2);
            let mut emit = |dl: i32, dr: i32, sl: i32, sr: i32| {
                if dr <= dl || sr <= sl {
                    return;
                }
                for far in [false, true] {
                    let rect = |l, r, near, last| {
                        let (top, bottom) = if far {
                            (thickness - last, thickness - near)
                        } else {
                            (near, last)
                        };
                        if horizontal {
                            RECT {
                                left: l,
                                top,
                                right: r,
                                bottom,
                            }
                        } else {
                            RECT {
                                left: top,
                                top: l,
                                right: bottom,
                                bottom: r,
                            }
                        }
                    };
                    result.push(BaseStrip {
                        dst: rect(dl, dr, a, b),
                        src: rect(sl, sr, src_a, src_b),
                        opacity,
                        horizontal,
                    });
                }
            };
            // Bend only the arcs. Preserve 1:1 alignment along every straight
            // segment, including the short vertical sides of the capsule.
            // If the angular correction contributes less than a pixel after
            // blending, keep a single strip. This also avoids seams in the tail.
            if bend * i32::from(opacity) >= 255 && end - start >= 4 {
                emit(start, end, start + bend, end);
                emit(end, length - end, end, length - end);
                emit(
                    length - end,
                    length - start,
                    length - end,
                    length - start - bend,
                );
            } else {
                emit(start, length - start, start, length - start);
            }
        }
        a = b;
        src_a = src_b;
    }

    if let Some(clip_y) = clip_bottom {
        result = result
            .into_iter()
            .filter_map(|strip| clip_strip_bottom(strip, clip_y))
            .collect();
    }
    result
}

#[cfg(test)]
fn strips(spec: GlassSpec) -> Vec<BaseStrip> {
    build_strips(spec, &mut Vec::new())
}

/// Splits `piece \ hit` into at most 4 disjoint rectangles, preserving strip
/// continuity along the primary axis first.
fn subtract_rect(piece: RECT, hit: RECT, horizontal: bool, out: &mut Vec<RECT>) {
    if horizontal {
        let left = RECT {
            right: hit.left,
            ..piece
        };
        let right = RECT {
            left: hit.right,
            ..piece
        };
        let top = RECT {
            left: hit.left,
            right: hit.right,
            bottom: hit.top,
            ..piece
        };
        let bottom = RECT {
            left: hit.left,
            right: hit.right,
            top: hit.bottom,
            ..piece
        };
        for part in [left, right, top, bottom] {
            if rect_non_empty(part) {
                out.push(part);
            }
        }
    } else {
        let top = RECT {
            bottom: hit.top,
            ..piece
        };
        let bottom = RECT {
            top: hit.bottom,
            ..piece
        };
        let left = RECT {
            top: hit.top,
            bottom: hit.bottom,
            right: hit.left,
            ..piece
        };
        let right = RECT {
            top: hit.top,
            bottom: hit.bottom,
            left: hit.right,
            ..piece
        };
        for part in [top, bottom, left, right] {
            if rect_non_empty(part) {
                out.push(part);
            }
        }
    }
}

/// Anchor the lens to an approaching window edge. Clipping a displaced image
/// after mapping stretches the last source row over a band and then shows
/// the same border again through the live glass. Limit displacement at each
/// shared interval endpoint, reserving the actual border at its true position.
fn fit_window_lens(
    strip: BaseStrip,
    dst: RECT,
    bounds: RECT,
    spec: GlassSpec,
    shifts: &[i32],
) -> Option<(RECT, u8)> {
    let border = spec.dpi_scale.round().max(1.0) as i32;
    let vertical = !strip.horizontal;
    let axis = |r: RECT| {
        if vertical {
            (r.left, r.right)
        } else {
            (r.top, r.bottom)
        }
    };
    let span = if vertical { spec.width } else { spec.height } as i32;
    let reverse = axis(strip.dst).0 >= span / 2;
    let depth = |r| {
        let (a, b) = axis(r);
        if reverse {
            (span - b, span - a)
        } else {
            (a, b)
        }
    };
    let limit = depth(bounds).1 - border;
    // Use the exact rasterized profile, including its rounding. Subtract
    // the same residual shift from every band. A one-pixel band must never
    // collapse, even at fractional DPI.
    let residual = shifts.get(limit.max(0) as usize).copied().unwrap_or(0);
    let fit = |p: i32, sample: i32, lo: i32, hi: i32, normal: bool| {
        if normal {
            let delta = ((sample - p).abs() - residual).max(0);
            return (p + (sample - p).signum() * delta).clamp(lo, hi);
        }
        sample.clamp(
            p - (p - lo - border).max(0) / 2,
            p + (hi - p - border).max(0) / 2,
        )
    };
    let mapped = map_sub_rect(strip, dst);
    let x = |p, s| fit(p, s, bounds.left, bounds.right, vertical);
    let y = |p, s| fit(p, s, bounds.top, bounds.bottom, !vertical);
    let src = RECT {
        left: x(dst.left, mapped.left),
        right: x(dst.right, mapped.right),
        top: y(dst.top, mapped.top),
        bottom: y(dst.bottom, mapped.bottom),
    };
    // Fade the final few pixels into the same native window, even if the
    // window only grazes the outside of the capsule.
    let (a, b) = depth(dst);
    let scale = spec.dpi_scale.clamp(0.5, 4.0);
    let fade = |v: f32| {
        let t = v.clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let boundary = fade((limit as f32 - (a + b) as f32 * 0.5) / (5.0 * scale));
    // While the displaced text is several pixels from its original position,
    // mixing the original back in produces a second, weaker line of text.
    let (sa, sb) = depth(src);
    let shift = (sa - a + sb - b) as f32 * 0.5;
    let clarity = f32::from(lens_strip_opacity(0.0, spec.opacity)) * fade(shift / (3.2 * scale));
    let opacity = (f32::from(strip.opacity).max(clarity) * boundary).round() as u8;
    (rect_non_empty(src) && opacity > 0 && (limit - a > 1 || src != dst)).then_some((src, opacity))
}

/// Partition in display space first to respect foreground occlusion. Adapt
/// the sampling coordinates only within each visible source.
pub(super) fn plan_tiles(
    spec: GlassSpec,
    sources: &[BackdropSource],
    max_thumbnails: usize,
) -> Vec<PlannedTile> {
    if sources.is_empty() || max_thumbnails == 0 {
        return Vec::new();
    }
    let mut planned = Vec::new();
    let mut remaining = Vec::with_capacity(8);
    let mut next_remaining = Vec::with_capacity(8);

    let mut shifts = Vec::new();
    let bands = build_strips(spec, &mut shifts);
    for &strip in &bands {
        if planned.len() >= max_thumbnails {
            break;
        }
        remaining.clear();
        remaining.push(translate_rect(strip.dst, spec.x, spec.y));

        for source in sources {
            if remaining.is_empty() || planned.len() >= max_thumbnails {
                break;
            }
            next_remaining.clear();
            for &piece in &remaining {
                let Some(hit) = intersect_rect(piece, source.visible_rect) else {
                    next_remaining.push(piece);
                    continue;
                };
                subtract_rect(piece, hit, strip.horizontal, &mut next_remaining);
                if source.policy != SourcePolicy::Refract || planned.len() >= max_thumbnails {
                    continue;
                }
                let hit_local = translate_rect(hit, -spec.x, -spec.y);
                let mapped = if source.is_desktop {
                    Some((map_sub_rect(strip, hit_local), strip.opacity))
                } else {
                    fit_window_lens(
                        strip,
                        hit_local,
                        translate_rect(source.visible_rect, -spec.x, -spec.y),
                        spec,
                        &shifts,
                    )
                };
                let Some((src_local, opacity)) = mapped else {
                    continue;
                };
                let src_screen = translate_rect(src_local, spec.x, spec.y);
                let Some(clamped_src) = intersect_rect(src_screen, source.visible_rect) else {
                    continue;
                };
                let hit_w = i64::from(hit_local.right - hit_local.left);
                let hit_h = i64::from(hit_local.bottom - hit_local.top);
                let src_w = i64::from(clamped_src.right - clamped_src.left);
                let src_h = i64::from(clamped_src.bottom - clamped_src.top);
                let unclipped = clamped_src == src_screen;
                let usable = if unclipped {
                    src_h * 4 >= hit_h && src_w * 4 >= hit_w
                } else {
                    src_h * 3 >= hit_h && src_w * 2 >= hit_w
                };
                if !usable {
                    continue;
                }
                planned.push(PlannedTile {
                    source: source.hwnd,
                    source_window_rect: source.window_rect,
                    source_visible_rect: source.visible_rect,
                    is_desktop: source.is_desktop,
                    dst: hit_local,
                    src_screen: clamped_src,
                    opacity,
                });
            }
            std::mem::swap(&mut remaining, &mut next_remaining);
        }
    }

    planned
}

fn work_area_to_rect(area: crate::monitor::WorkArea) -> RECT {
    RECT {
        left: area.left,
        top: area.top,
        right: area.right,
        bottom: area.bottom,
    }
}

fn window_region_is_complex(hwnd: HWND) -> bool {
    let mut rgn_box = RECT::default();
    let kind = unsafe { GetWindowRgnBox(hwnd, &mut rgn_box) };
    kind == COMPLEXREGION
}

/// Enumerates visible windows strictly behind `glass_hwnd` overlapping `spec`
/// in front-to-back Z order, ending with the desktop shell host if uncovered.
pub(super) struct BackdropScan {
    pub sources: Vec<BackdropSource>,
    pub seen_glass: bool,
    pub visited: usize,
    pub fully_covered: bool,
    pub skipped_desktop_class: usize,
}

fn work_area_from_rect(rect: RECT) -> crate::monitor::WorkArea {
    crate::monitor::WorkArea {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

pub(super) fn collect_backdrop_sources_report(
    glass_hwnd: HWND,
    spec: GlassSpec,
    allow_windows: bool,
    excluded: &[HWND],
    scan_bounds: Option<RECT>,
) -> BackdropScan {
    let dock_rect = scan_bounds.unwrap_or(RECT {
        left: spec.x,
        top: spec.y,
        right: spec.x + spec.width as i32,
        bottom: spec.y + spec.height as i32,
    });
    let desktop_hwnd = crate::window::find_desktop_shell_view_host().filter(|&hwnd| {
        matches!(
            crate::window::window_class_name(hwnd).as_str(),
            "Progman" | "WorkerW"
        )
    });

    struct EnumContext<'a> {
        glass_hwnd: HWND,
        dock_rect: RECT,
        desktop_hwnd: Option<HWND>,
        allow_windows: bool,
        excluded: &'a [HWND],
        seen_glass: bool,
        visited: usize,
        fully_covered: bool,
        skipped_desktop_class: usize,
        sources: Vec<BackdropSource>,
    }

    unsafe extern "system" fn enum_behind(cur: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut EnumContext<'_>) };
        if !ctx.seen_glass {
            if cur == ctx.glass_hwnd {
                ctx.seen_glass = true;
            }
            return BOOL(1);
        }
        if ctx.visited >= 1024 {
            return BOOL(0);
        }
        ctx.visited += 1;

        if ctx.excluded.contains(&cur)
            || !unsafe { IsWindowVisible(cur) }.as_bool()
            || unsafe { IsIconic(cur) }.as_bool()
            || crate::system::is_window_cloaked(cur)
        {
            return BOOL(1);
        }

        let ex_style = unsafe { GetWindowLongPtrW(cur, GWL_EXSTYLE) } as u32;
        if (ex_style & WS_EX_LAYERED.0) != 0 && (ex_style & WS_EX_TRANSPARENT.0) != 0 {
            return BOOL(1);
        }

        let is_shell = crate::window::is_shell_surface(cur)
            || crate::window::is_desktop_or_taskbar_window(cur);
        let class = crate::window::window_class_name(cur);
        let is_desktop_class =
            Some(cur) == ctx.desktop_hwnd || class == "Progman" || class == "WorkerW";
        if !is_shell
            && !is_desktop_class
            && (ex_style & WS_EX_TOOLWINDOW.0) != 0
            && (ex_style & WS_EX_APPWINDOW.0) == 0
        {
            return BOOL(1);
        }

        let Some(win_area) = crate::system::window_rect(cur) else {
            return BOOL(1);
        };
        let win_rect = work_area_to_rect(win_area);
        let vis_rect = crate::system::extended_frame_bounds(cur)
            .map(work_area_to_rect)
            .and_then(|ext| intersect_rect(ext, win_rect))
            .unwrap_or(win_rect);
        if !rect_non_empty(vis_rect) || intersect_rect(vis_rect, ctx.dock_rect).is_none() {
            return BOOL(1);
        }

        // Check layered transparency before treating a desktop-class window as
        // an opaque boundary; hidden/transparent WorkerW helpers exist above
        // normal maximized windows on Windows 11.
        let mut layered_fallback = false;
        if (ex_style & WS_EX_LAYERED.0) != 0 {
            let mut alpha = 0u8;
            let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
            match unsafe {
                GetLayeredWindowAttributes(cur, None, Some(&mut alpha), Some(&mut flags))
            } {
                Ok(()) => {
                    if flags.contains(LWA_ALPHA) && alpha == 0 {
                        // Fully invisible layered window; let content behind show through.
                        return BOOL(1);
                    }
                    if flags.contains(LWA_COLORKEY) || (flags.contains(LWA_ALPHA) && alpha < 250) {
                        layered_fallback = true;
                    }
                }
                Err(_) => {
                    // Per-pixel alpha (`UpdateLayeredWindow`) cannot be safely treated as opaque.
                    layered_fallback = true;
                }
            }
        }

        if is_desktop_class {
            let is_tool =
                (ex_style & WS_EX_TOOLWINDOW.0) != 0 && (ex_style & WS_EX_APPWINDOW.0) == 0;
            if Some(cur) == ctx.desktop_hwnd
                || class == "Progman"
                || (!is_tool && !layered_fallback && rect_contains(vis_rect, ctx.dock_rect))
            {
                return BOOL(0);
            }
            ctx.skipped_desktop_class += 1;
            return BOOL(1);
        }

        let mut policy = if !ctx.allow_windows || is_shell || layered_fallback {
            SourcePolicy::Fallback
        } else {
            SourcePolicy::Refract
        };

        if policy == SourcePolicy::Refract && window_region_is_complex(cur) {
            policy = SourcePolicy::Fallback;
        }

        if policy == SourcePolicy::Refract {
            let mut affinity = 0u32;
            let affinity_ok = unsafe { GetWindowDisplayAffinity(cur, &mut affinity) }.is_ok()
                && affinity == WDA_NONE.0;
            if !affinity_ok {
                policy = SourcePolicy::Fallback;
            }
        }

        ctx.sources.push(BackdropSource {
            hwnd: cur,
            visible_rect: vis_rect,
            window_rect: win_rect,
            policy,
            is_desktop: false,
        });

        if rect_contains(vis_rect, ctx.dock_rect) {
            ctx.fully_covered = true;
            return BOOL(0);
        }
        BOOL(1)
    }

    // Use EnumWindows rather than GetWindow(GW_HWNDNEXT) so an inaccessible or
    // UIPI-protected window cannot abort traversal with ERROR_INVALID_WINDOW_HANDLE.
    let mut ctx = EnumContext {
        glass_hwnd,
        dock_rect,
        desktop_hwnd,
        allow_windows,
        excluded,
        seen_glass: false,
        visited: 0,
        fully_covered: false,
        skipped_desktop_class: 0,
        sources: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_behind), LPARAM((&raw mut ctx) as isize));
    }
    let EnumContext {
        seen_glass,
        visited,
        fully_covered,
        skipped_desktop_class,
        mut sources,
        ..
    } = ctx;

    if seen_glass
        && visited < 1024
        && !fully_covered
        && let Some(desktop) = desktop_hwnd
        && unsafe { IsWindowVisible(desktop) }.as_bool()
    {
        let mut desk_rect = RECT::default();
        if unsafe { GetWindowRect(desktop, &mut desk_rect) }.is_ok()
            && intersect_rect(desk_rect, dock_rect).is_some()
        {
            sources.push(BackdropSource {
                hwnd: desktop,
                visible_rect: desk_rect,
                window_rect: desk_rect,
                policy: SourcePolicy::Refract,
                is_desktop: true,
            });
        }
    }

    if !seen_glass {
        tracing::warn!(
            ?glass_hwnd,
            ?dock_rect,
            "glass HWND not found during EnumWindows backdrop scan"
        );
    }

    BackdropScan {
        sources,
        seen_glass,
        visited,
        fully_covered,
        skipped_desktop_class,
    }
}

#[cfg(test)]
pub(super) fn collect_backdrop_sources(
    glass_hwnd: HWND,
    spec: GlassSpec,
    allow_windows: bool,
    excluded: &[HWND],
) -> Vec<BackdropSource> {
    collect_backdrop_sources_report(glass_hwnd, spec, allow_windows, excluded, None).sources
}

fn resolve_source_origin(
    size_cx: i32,
    size_cy: i32,
    window_rect: RECT,
    visible_rect: RECT,
    is_desktop: bool,
) -> Option<(i32, i32)> {
    let win_w = window_rect.right - window_rect.left;
    let win_h = window_rect.bottom - window_rect.top;
    if size_cx == win_w && size_cy == win_h {
        return Some((window_rect.left, window_rect.top));
    }
    if !is_desktop {
        let vis_w = visible_rect.right - visible_rect.left;
        let vis_h = visible_rect.bottom - visible_rect.top;
        if size_cx == vis_w && size_cy == vis_h {
            return Some((visible_rect.left, visible_rect.top));
        }
    }
    None
}

/// Manages pooled DWM thumbnail handles across one or more live backdrop windows.
pub(super) struct LiveLens {
    pools: HashMap<isize, SourcePool>,
    last_spec: Option<GlassSpec>,
    last_sources: Vec<BackdropSource>,
    total_handles: usize,
}

impl LiveLens {
    pub(super) fn new() -> Self {
        Self {
            pools: HashMap::new(),
            last_spec: None,
            last_sources: Vec::new(),
            total_handles: 0,
        }
    }

    /// Incrementally updates thumbnails only for sources or strips that changed.
    pub(super) fn update(
        &mut self,
        dest: HWND,
        spec: GlassSpec,
        sources: &[BackdropSource],
        scan_meta: Option<(bool, usize, bool, usize, &[HWND])>,
    ) {
        if self.last_spec == Some(spec) && self.last_sources.as_slice() == sources {
            return;
        }
        let sources_changed = self.last_sources.len() != sources.len()
            || self.last_sources.iter().zip(sources.iter()).any(|(a, b)| {
                a.hwnd != b.hwnd || a.policy != b.policy || a.is_desktop != b.is_desktop
            });
        let planned = plan_tiles(spec, sources, MAX_TOTAL_THUMBNAILS);
        let expected_handles = planned.len();

        // Group planned tiles by source HWND while preserving deterministic order.
        let mut group_order: Vec<isize> = Vec::new();
        let mut groups: HashMap<isize, Vec<PlannedTile>> = HashMap::new();
        for tile in planned {
            let key = tile.source.0 as isize;
            if let Some(bucket) = groups.get_mut(&key) {
                bucket.push(tile);
            } else {
                group_order.push(key);
                groups.insert(key, vec![tile]);
            }
        }

        // Phase 1: release unused pools and excess handles before allocating so
        // the global thumbnail count never transiently exceeds the budget.
        self.pools.retain(|key, _| groups.contains_key(key));
        for (&key, pool) in &mut self.pools {
            let desired = groups.get(&key).map_or(0, Vec::len);
            if pool.tiles.len() > desired {
                pool.tiles.truncate(desired);
            }
        }
        self.total_handles = self.pools.values().map(|pool| pool.tiles.len()).sum();

        // Phase 2: validate each source and incrementally apply changed properties.
        for key in group_order {
            let Some(tiles) = groups.remove(&key) else {
                continue;
            };
            let first = tiles[0];
            if !unsafe { IsWindowVisible(first.source) }.as_bool() {
                self.drop_pool(key);
                continue;
            }

            let pool = self.pools.entry(key).or_insert_with(|| SourcePool {
                tiles: Vec::with_capacity(tiles.len()),
            });
            if pool.tiles.is_empty() {
                if self.total_handles >= MAX_TOTAL_THUMBNAILS {
                    self.drop_pool(key);
                    continue;
                }
                let Ok(handle) = (unsafe { DwmRegisterThumbnail(dest, first.source) }) else {
                    self.drop_pool(key);
                    continue;
                };
                pool.tiles.push(TileSlot {
                    handle: Thumbnail(handle),
                    last_props: None,
                });
                self.total_handles += 1;
            }

            let size = match unsafe { DwmQueryThumbnailSourceSize(pool.tiles[0].handle.0) } {
                Ok(size) => size,
                Err(_) => {
                    self.drop_pool(key);
                    continue;
                }
            };
            let Some((origin_x, origin_y)) = resolve_source_origin(
                size.cx,
                size.cy,
                first.source_window_rect,
                first.source_visible_rect,
                first.is_desktop,
            ) else {
                self.drop_pool(key);
                continue;
            };

            let mut used = 0usize;
            let mut failed = false;
            for tile in tiles {
                let src = RECT {
                    left: tile.src_screen.left - origin_x,
                    top: tile.src_screen.top - origin_y,
                    right: tile.src_screen.right - origin_x,
                    bottom: tile.src_screen.bottom - origin_y,
                };
                if src.left < 0
                    || src.top < 0
                    || src.right > size.cx
                    || src.bottom > size.cy
                    || !rect_non_empty(src)
                {
                    continue;
                }
                if used == pool.tiles.len() {
                    if self.total_handles >= MAX_TOTAL_THUMBNAILS {
                        break;
                    }
                    let Ok(handle) = (unsafe { DwmRegisterThumbnail(dest, tile.source) }) else {
                        failed = true;
                        break;
                    };
                    pool.tiles.push(TileSlot {
                        handle: Thumbnail(handle),
                        last_props: None,
                    });
                    self.total_handles += 1;
                }
                let applied = AppliedTile {
                    dst: tile.dst,
                    src,
                    opacity: tile.opacity,
                };
                let slot = &mut pool.tiles[used];
                if slot.last_props != Some(applied) {
                    let props = DWM_THUMBNAIL_PROPERTIES {
                        dwFlags: DWM_TNP_RECTDESTINATION
                            | DWM_TNP_RECTSOURCE
                            | DWM_TNP_VISIBLE
                            | DWM_TNP_OPACITY,
                        rcDestination: applied.dst,
                        rcSource: applied.src,
                        opacity: applied.opacity,
                        fVisible: BOOL(1),
                        ..Default::default()
                    };
                    if unsafe { DwmUpdateThumbnailProperties(slot.handle.0, &props) }.is_err() {
                        failed = true;
                        break;
                    }
                    slot.last_props = Some(applied);
                }
                used += 1;
            }

            if failed || used == 0 {
                self.drop_pool(key);
            } else if pool.tiles.len() > used {
                self.total_handles = self.total_handles.saturating_sub(pool.tiles.len() - used);
                pool.tiles.truncate(used);
            }
        }

        if sources_changed {
            let has_desktop = sources.iter().any(|s| s.is_desktop);
            let summary: Vec<String> = sources
                .iter()
                .take(4)
                .map(|s| {
                    format!(
                        "{:?}:{}({:?},{},{},{},{})",
                        s.hwnd,
                        crate::window::window_class_name(s.hwnd),
                        s.policy,
                        s.visible_rect.left,
                        s.visible_rect.top,
                        s.visible_rect.right,
                        s.visible_rect.bottom
                    )
                })
                .collect();
            let (seen_glass, visited, fully_covered, skipped_worker, overlapping_app) =
                match scan_meta {
                    Some((seen, vis, full, skipped, excluded)) => {
                        let dock_area = work_area_from_rect(RECT {
                            left: spec.x,
                            top: spec.y,
                            right: spec.x + spec.width as i32,
                            bottom: spec.y + spec.height as i32,
                        });
                        let overlap = has_desktop
                            && crate::system::has_window_overlapping_rect(dock_area, excluded);
                        (seen, vis, full, skipped, overlap)
                    }
                    None => (true, 0, false, 0, false),
                };
            tracing::info!(
                handles = self.total_handles,
                total_sources = sources.len(),
                has_desktop,
                seen_glass,
                visited,
                fully_covered,
                skipped_worker,
                overlapping_app,
                dock_x = spec.x,
                dock_y = spec.y,
                dock_w = spec.width,
                dock_h = spec.height,
                ?summary,
                "live lens sources updated"
            );
        }

        // DWM can report stale source extents during maximize/restore. Retry
        // incomplete submissions even when the next scan looks identical.
        self.last_spec = (self.total_handles == expected_handles).then_some(spec);
        self.last_sources.clear();
        self.last_sources.extend_from_slice(sources);
    }

    fn drop_pool(&mut self, key: isize) {
        if let Some(removed) = self.pools.remove(&key) {
            self.total_handles = self.total_handles.saturating_sub(removed.tiles.len());
        }
    }

    #[cfg(test)]
    pub(super) fn handle_count(&self) -> usize {
        self.total_handles
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dock_core::BackgroundStyle;

    fn sample(scale: f32, radius_dip: f32) -> GlassSpec {
        GlassSpec {
            x: 100,
            y: 900,
            width: (813.0 * scale).round() as u32,
            height: (76.0 * scale).round() as u32,
            radius: radius_dip * scale,
            style: BackgroundStyle::LiquidGlass,
            dark: true,
            opacity: 0.2,
            dpi_scale: scale,
            clip_bottom_px: None,
        }
    }

    fn desktop_source(spec: GlassSpec) -> BackdropSource {
        let rect = RECT {
            left: spec.x - 100,
            top: spec.y - 200,
            right: spec.x + spec.width as i32 + 100,
            bottom: spec.y + spec.height as i32 + 100,
        };
        BackdropSource {
            hwnd: HWND(1 as _),
            visible_rect: rect,
            window_rect: rect,
            policy: SourcePolicy::Refract,
            is_desktop: true,
        }
    }

    fn assert_pairwise_disjoint(rects: &[RECT]) {
        for (i, &d) in rects.iter().enumerate() {
            for &p in &rects[..i] {
                assert!(
                    p.bottom <= d.top
                        || p.top >= d.bottom
                        || p.left >= d.right
                        || p.right <= d.left,
                    "overlapping rects: {p:?} vs {d:?}"
                );
            }
        }
    }

    #[test]
    fn grazing_window_border_stays_at_its_real_edge() {
        for scale in [1.0, 1.25, 1.5, 2.0, 2.5, 3.0] {
            let spec = GlassSpec {
                x: -1234,
                height: (89.0_f32 * scale).round() as u32,
                ..sample(scale, 32.0)
            };
            let desktop = desktop_source(spec);
            let w = spec.width as i32;
            let h = spec.height as i32;
            for edge in 0..4 {
                for depth in 4..=(28.0 * scale) as i32 {
                    let mut rect = desktop.visible_rect;
                    match edge {
                        0 => rect.bottom = spec.y + depth,
                        1 => rect.top = spec.y + h - depth,
                        2 => rect.right = spec.x + depth,
                        _ => rect.left = spec.x + w - depth,
                    }
                    let win = BackdropSource {
                        hwnd: HWND(5 as _),
                        visible_rect: rect,
                        window_rect: rect,
                        is_desktop: false,
                        ..desktop
                    };
                    let tiles = plan_tiles(spec, &[win, desktop], MAX_TOTAL_THUMBNAILS);
                    let axis = |r: RECT| match edge {
                        0 => (r.top, r.bottom, r.left <= w / 2 && r.right > w / 2),
                        1 => (h - r.bottom, h - r.top, r.left <= w / 2 && r.right > w / 2),
                        2 => (r.left, r.right, r.top <= h / 2 && r.bottom > h / 2),
                        _ => (w - r.right, w - r.left, r.top <= h / 2 && r.bottom > h / 2),
                    };
                    let mut previous = None;
                    let mut max_shift = 0;
                    for tile in tiles.iter().filter(|t| !t.is_desktop) {
                        assert!(rect_contains(rect, tile.src_screen));
                        let (a, b, middle) = axis(tile.dst);
                        if !middle {
                            continue;
                        }
                        let (sa, sb, _) = axis(translate_rect(tile.src_screen, -spec.x, -spec.y));
                        if let Some(pair) = previous {
                            assert_eq!(pair, (a, sa), "gap at {scale}x edge={edge} depth={depth}");
                        }
                        previous = Some((b, sb));
                        max_shift = max_shift.max(sa - a);
                        assert!(sa >= a && sb >= b && sb <= depth);
                        if sb == depth {
                            assert_eq!(b, depth, "border repeated early {tile:?}");
                        }
                    }
                    if depth >= (12.0 * scale).round() as i32 {
                        assert!(
                            max_shift >= (3.0 * scale) as i32,
                            "missing refraction {scale} {edge} {depth}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn failed_thumbnail_does_not_cache_a_successful_scan() {
        let spec = sample(1.25, 32.0);
        let mut source = desktop_source(spec);
        source.hwnd = HWND::default();
        let mut lens = LiveLens::new();
        lens.update(HWND::default(), spec, &[source], None);
        assert!(lens.last_spec.is_none());
        assert_eq!(lens.handle_count(), 0);
    }

    #[test]
    fn small_and_fractional_docks_keep_contiguous_rows() {
        for scale in [0.5, 1.0, 1.25, 1.5, 1.75, 2.0, 2.25, 3.0, 4.0] {
            for height in 1..=180 {
                let spec = GlassSpec {
                    height,
                    ..sample(scale, 32.0)
                };
                let bands = strips(spec);
                assert!(bands.len() <= MAX_TOTAL_THUMBNAILS);
                let mid = spec.width as i32 / 2;
                let mut previous = None;
                for strip in bands.iter().filter(|s| {
                    s.horizontal
                        && s.dst.top < height as i32 / 2
                        && s.dst.left <= mid
                        && s.dst.right > mid
                }) {
                    if let Some((end, src_end)) = previous {
                        assert_eq!((strip.dst.top, strip.src.top), (end, src_end));
                    }
                    assert!(strip.src.bottom > strip.src.top);
                    previous = Some((strip.dst.bottom, strip.src.bottom));
                }
            }
        }
    }

    #[test]
    fn edge_bands_are_bounded_disjoint_and_fade_smoothly_across_scales() {
        for scale in [0.5, 1.0, 1.25, 1.5, 1.75, 2.0, 4.0] {
            for radius_dip in [0.0, 16.0, 32.0, 38.0] {
                let spec = sample(scale, radius_dip);
                let bands = strips(spec);
                assert!(!bands.is_empty(), "scale={scale} r={radius_dip}");
                assert!(
                    bands.len() <= MAX_TOTAL_THUMBNAILS,
                    "scale={scale} r={radius_dip} count={}",
                    bands.len()
                );
                let (w, h) = (spec.width as i32, spec.height as i32);
                let dsts: Vec<RECT> = bands.iter().map(|b| b.dst).collect();
                assert_pairwise_disjoint(&dsts);
                for band in &bands {
                    for rect in [band.src, band.dst] {
                        assert!(rect.left >= 0 && rect.right <= w && rect.left < rect.right);
                        assert!(rect.top >= 0 && rect.bottom <= h && rect.top < rect.bottom);
                    }
                }
                let min_op = bands.iter().map(|b| b.opacity).min().unwrap();
                let max_op = bands.iter().map(|b| b.opacity).max().unwrap();
                if scale >= 1.0 {
                    assert!(
                        min_op <= 10,
                        "innermost band should taper near zero (no cliff): scale={scale} r={radius_dip} min_op={min_op}"
                    );
                } else {
                    // At 0.5x synthetic DPI only ~3 integer source pixels remain,
                    // so the innermost strip spans the remaining bezel tail.
                    assert!(
                        min_op < max_op && min_op <= 32,
                        "scale={scale} r={radius_dip} min_op={min_op} max_op={max_op}"
                    );
                }
            }
        }

        // At 100%-200% DPI / 32 DIP radius / 20% opacity, verify contiguous
        // non-reversing source intervals, bounded magnification (>= 0.5), and
        // undistorted horizontal middle spans.
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let spec = sample(scale, 32.0);
            let corner_end = spec.radius.ceil() as i32;
            let bands = strips(spec);
            let mut top_rows: Vec<(i32, i32, i32, i32)> = bands
                .iter()
                .filter(|b| b.horizontal && b.dst.top < spec.height as i32 / 2)
                .map(|b| (b.dst.top, b.dst.bottom, b.src.top, b.src.bottom))
                .collect();
            top_rows.sort_unstable();
            top_rows.dedup();
            assert!(
                !top_rows.is_empty() && top_rows.len() <= MAX_INTERVALS_PER_EDGE as usize,
                "scale={scale} rows={}",
                top_rows.len()
            );
            for pair in top_rows.windows(2) {
                assert_eq!(pair[0].1, pair[1].0, "scale={scale} dst gap: {pair:?}");
                assert_eq!(
                    pair[0].3, pair[1].2,
                    "scale={scale} src must be contiguous (no repeat/reverse/gap): {pair:?}"
                );
            }
            for &(dt, db, st, sb) in &top_rows {
                assert!(
                    (sb - st) * 4 >= (db - dt),
                    "scale={scale} excessive vertical stretch: dst=[{dt},{db}) src=[{st},{sb})"
                );
            }
            // Middle horizontal pieces spanning [corner_end, w - corner_end]
            // must preserve exact 1:1 horizontal alignment.
            for b in bands.iter().filter(|b| {
                b.horizontal
                    && b.dst.left <= corner_end
                    && b.dst.right >= spec.width as i32 - corner_end
                    && b.dst.right - b.dst.left > (spec.width as i32) / 2
            }) {
                if b.dst.left == corner_end && b.dst.right == spec.width as i32 - corner_end {
                    assert_eq!(b.src.left, b.dst.left);
                    assert_eq!(b.src.right, b.dst.right);
                }
            }
        }

        // At 125% DPI / 32 DIP radius / 20% opacity, verify smooth taper and
        // presence of a fading inner tail reaching zero shift at the boundary.
        let spec = sample(1.25, 32.0);
        let bands = strips(spec);
        let top_bands: Vec<&BaseStrip> = bands
            .iter()
            .filter(|b| b.horizontal && b.dst.top < spec.height as i32 / 2)
            .collect();
        let middle: Vec<_> = top_bands
            .iter()
            .filter(|band| {
                band.dst.left <= spec.width as i32 / 2 && band.dst.right > spec.width as i32 / 2
            })
            .collect();
        for pair in middle.windows(2) {
            assert!(pair[0].opacity >= pair[1].opacity);
            assert!(
                pair[0].opacity - pair[1].opacity <= 50,
                "visible step: {pair:?}"
            );
        }
        assert!(bands.len() <= 96, "leave headroom for multiple windows");
        let left_bands: Vec<&BaseStrip> = bands
            .iter()
            .filter(|b| !b.horizontal && b.dst.left < spec.width as i32 / 2)
            .collect();
        assert!(!top_bands.is_empty());
        assert!(top_bands.first().unwrap().opacity > 200);
        assert!(top_bands.last().unwrap().opacity <= 4);
        assert!(
            top_bands
                .iter()
                .any(|b| b.src.bottom == b.dst.bottom && b.opacity > 0),
            "inner fade strip reaching zero displacement must remain to finish fading"
        );
        // Symmetric 45° miter at outer bands.
        assert_eq!(top_bands[0].dst.left, left_bands[0].dst.top);
        assert!(
            strips(GlassSpec {
                opacity: 0.0,
                ..spec
            })
            .is_empty()
        );
        assert!(
            strips(GlassSpec {
                width: 1,
                height: 1,
                ..spec
            })
            .is_empty()
        );
    }

    #[test]
    fn clip_bottom_preserves_visible_refraction_during_slide() {
        let spec = sample(1.25, 32.0);
        let half = spec.height / 2;
        let clipped = strips(GlassSpec {
            clip_bottom_px: Some(half),
            ..spec
        });
        assert!(!clipped.is_empty());
        assert!(clipped.iter().all(|b| b.dst.bottom <= half as i32));
        assert!(
            strips(GlassSpec {
                clip_bottom_px: Some(0),
                ..spec
            })
            .is_empty()
        );
    }

    #[test]
    fn multi_source_plan_partitions_windows_desktop_fallback_and_budget() {
        let spec = sample(1.25, 32.0);
        let desk = desktop_source(spec);
        let dock_mid_x = spec.x + (spec.width / 2) as i32;

        // 1. Non-overlapping window -> 100% desktop.
        let far_win = BackdropSource {
            hwnd: HWND(2 as _),
            visible_rect: RECT {
                left: spec.x - 500,
                top: spec.y - 500,
                right: spec.x - 50,
                bottom: spec.y - 50,
            },
            window_rect: RECT {
                left: spec.x - 500,
                top: spec.y - 500,
                right: spec.x - 50,
                bottom: spec.y - 50,
            },
            policy: SourcePolicy::Refract,
            is_desktop: false,
        };
        let only_desk = plan_tiles(spec, &[far_win, desk], MAX_TOTAL_THUMBNAILS);
        assert!(!only_desk.is_empty());
        assert!(only_desk.iter().all(|t| t.is_desktop));

        // 2. Refract window covering left half + desktop -> split sources, disjoint.
        let left_rect = RECT {
            left: spec.x - 200,
            top: spec.y - 200,
            right: dock_mid_x,
            bottom: spec.y + spec.height as i32 + 200,
        };
        let left_win = BackdropSource {
            hwnd: HWND(3 as _),
            visible_rect: left_rect,
            window_rect: left_rect,
            policy: SourcePolicy::Refract,
            is_desktop: false,
        };
        let split = plan_tiles(spec, &[left_win, desk], MAX_TOTAL_THUMBNAILS);
        assert!(split.iter().any(|t| t.source == HWND(3 as _)));
        assert!(split.iter().any(|t| t.is_desktop));
        assert_pairwise_disjoint(&split.iter().map(|t| t.dst).collect::<Vec<_>>());

        // 3. Fallback window covering left half -> no tiles on left, desktop on right.
        let left_fallback = BackdropSource {
            policy: SourcePolicy::Fallback,
            ..left_win
        };
        let fallback_split = plan_tiles(spec, &[left_fallback, desk], MAX_TOTAL_THUMBNAILS);
        assert!(fallback_split.iter().all(|t| t.is_desktop));
        assert!(
            fallback_split
                .iter()
                .all(|t| spec.x + t.dst.left >= dock_mid_x)
        );

        // 4. Full-dock covering window -> 100% window, 0 desktop.
        let full_win = BackdropSource {
            hwnd: HWND(4 as _),
            visible_rect: desk.visible_rect,
            window_rect: desk.window_rect,
            policy: SourcePolicy::Refract,
            is_desktop: false,
        };
        let full = plan_tiles(spec, &[full_win, desk], MAX_TOTAL_THUMBNAILS);
        assert!(!full.is_empty());
        assert!(full.iter().all(|t| t.source == HWND(4 as _)));

        // 5. Overlapping front/back windows + desktop -> exact Z-order occlusion.
        let front_rect = RECT {
            left: spec.x + 120,
            top: spec.y - 100,
            right: spec.x + 320,
            bottom: spec.y + spec.height as i32 + 100,
        };
        let front_win = BackdropSource {
            hwnd: HWND(5 as _),
            visible_rect: front_rect,
            window_rect: front_rect,
            policy: SourcePolicy::Refract,
            is_desktop: false,
        };
        let stacked = plan_tiles(spec, &[front_win, left_win, desk], MAX_TOTAL_THUMBNAILS);
        assert!(stacked.iter().any(|t| t.source == HWND(5 as _)));
        assert!(stacked.iter().any(|t| t.source == HWND(3 as _)));
        assert!(stacked.iter().any(|t| t.is_desktop));
        assert_pairwise_disjoint(&stacked.iter().map(|t| t.dst).collect::<Vec<_>>());

        // 6. Grazing window covering top 3 px -> out-of-bounds refracted sample falls back.
        let graze_rect = RECT {
            left: spec.x,
            top: spec.y - 200,
            right: spec.x + spec.width as i32,
            bottom: spec.y + 3,
        };
        let graze_win = BackdropSource {
            hwnd: HWND(6 as _),
            visible_rect: graze_rect,
            window_rect: graze_rect,
            policy: SourcePolicy::Refract,
            is_desktop: false,
        };
        let grazed = plan_tiles(spec, &[graze_win, desk], MAX_TOTAL_THUMBNAILS);
        assert!(grazed.iter().all(|t| t.source != HWND(6 as _)));
        assert!(grazed.iter().any(|t| t.is_desktop));

        // 7. Pathological multi-window stack producing >128 pieces -> capped at 128,
        // outer strips prioritized, and pairwise disjoint.
        let mut slices = Vec::new();
        for i in 0..8 {
            let r = RECT {
                left: spec.x + i * 110,
                top: spec.y - 100,
                right: spec.x + i * 110 + 90,
                bottom: spec.y + spec.height as i32 + 100,
            };
            slices.push(BackdropSource {
                hwnd: HWND((100 + i) as _),
                visible_rect: r,
                window_rect: r,
                policy: SourcePolicy::Refract,
                is_desktop: false,
            });
        }
        slices.push(desk);
        let capped = plan_tiles(spec, &slices, MAX_TOTAL_THUMBNAILS);
        assert_eq!(capped.len(), MAX_TOTAL_THUMBNAILS);
        assert_pairwise_disjoint(&capped.iter().map(|t| t.dst).collect::<Vec<_>>());
        assert!(capped[0].opacity >= capped.last().unwrap().opacity);
    }
}
