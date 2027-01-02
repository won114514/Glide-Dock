//! Main Dock presentation. A renderer failure switches this HWND to the CPU
//! for the remainder of the run. The tray menu continues to use its own DIB.

mod d2d;
mod gpu;
mod mask;

use dock_platform_windows::{LayeredSurface, PlatformError};
use dock_render::{DockFrame, HitShape, Renderer};
use windows::Win32::Foundation::{HWND, RECT};

use gpu::GpuSurface;
#[cfg(debug_assertions)]
use gpu::TestFault;
use mask::InputMask;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdleTrimMode {
    Visible,
    HiddenWarm,
    LongHidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Submission {
    Presented,
    Busy,
    Failed,
}

pub(crate) struct DockPresenter {
    hwnd: HWND,
    surface: LayeredSurface,
    gpu: Option<GpuSurface>,
    // A renderer override or GPU fault keeps hardware disabled for this run.
    gpu_blocked: bool,
    gpu_fallback_occurred: bool,
    input: InputMask,
    last_cpu_bounds: Option<dock_core::Rect>,
}

impl DockPresenter {
    pub(crate) fn new(hwnd: HWND) -> Result<Self, PlatformError> {
        let forced_cpu =
            std::env::var("GLIDE_DOCK_RENDERER").is_ok_and(|mode| mode.eq_ignore_ascii_case("cpu"));
        if forced_cpu {
            tracing::info!("Dock renderer forced to tiny-skia");
        }
        Ok(Self {
            hwnd,
            surface: LayeredSurface::new(hwnd)?,
            gpu: None,
            gpu_blocked: forced_cpu,
            gpu_fallback_occurred: false,
            input: InputMask::default(),
            last_cpu_bounds: None,
        })
    }

    /// A hidden window cannot wait for the usual animation loop to submit
    /// its first frame. Retry the same commands for at most three refreshes.
    pub(crate) fn present_before_show(
        &mut self,
        renderer: &mut Renderer,
        frame: &DockFrame,
        prev_hit_shapes: &[HitShape],
        gpu_requested: bool,
        hz: u32,
    ) -> Submission {
        let period = std::time::Duration::from_secs_f64(1.0 / f64::from(hz.clamp(60, 500)));
        present_with_busy_retries(
            3,
            || std::thread::sleep(period),
            |use_gpu| self.present(renderer, frame, prev_hit_shapes, use_gpu),
            gpu_requested,
        )
    }

    /// Checks whether the active GPU swap chain has a free present slot before
    /// spending CPU building a `DockFrame`. Returns `true` when rendering should
    /// proceed (including CPU mode, fallback, or first-time GPU initialization).
    pub(crate) fn try_prepare_gpu_slot(&mut self, gpu_requested: bool) -> bool {
        if !gpu_requested || self.gpu_blocked {
            return true;
        }
        match &mut self.gpu {
            Some(gpu) => gpu.try_acquire_present_slot(),
            None => true,
        }
    }

    pub(crate) fn present(
        &mut self,
        renderer: &mut Renderer,
        frame: &DockFrame,
        prev_hit_shapes: &[HitShape],
        gpu_requested: bool,
    ) -> Submission {
        if gpu_requested && !self.gpu_blocked && self.gpu.is_none() {
            #[cfg(debug_assertions)]
            let surface = GpuSurface::new(self.hwnd, frame.width, frame.height, test_fault());
            #[cfg(not(debug_assertions))]
            let surface = GpuSurface::new(self.hwnd, frame.width, frame.height);
            match surface {
                Ok(gpu) => self.gpu = Some(gpu),
                Err(error) => {
                    self.gpu_blocked = true;
                    self.gpu_fallback_occurred = true;
                    tracing::warn!(%error, "GPU initialization failed; using tiny-skia");
                }
            }
        }
        if gpu_requested
            && !self.gpu_blocked
            && let Some(gpu) = &mut self.gpu
        {
            let submitted = match gpu.present(frame) {
                Ok(false) => return Submission::Busy,
                Ok(true) => {
                    if let Err(error) =
                        self.input
                            .present(&mut self.surface, frame, prev_hit_shapes)
                    {
                        tracing::warn!(%error, "layered input mask update failed; keeping GPU active");
                        return Submission::Failed;
                    }
                    gpu.attach().map_err(|error| error.to_string())
                }
                Err(error) => Err(error.to_string()),
            };
            match submitted {
                Ok(()) => return Submission::Presented,
                Err(error) => {
                    self.force_cpu_fallback(&format!("GPU frame failed: {error}"));
                }
            }
        }
        let Some((pixmap, current_bounds)) = renderer.render_frame_and_bounds(frame) else {
            tracing::error!("could not allocate CPU Dock frame");
            return Submission::Failed;
        };
        let dirty = if self.gpu.is_some() {
            None
        } else {
            dirty_rect_union(
                self.last_cpu_bounds,
                current_bounds,
                pixmap.width(),
                pixmap.height(),
            )
        };
        match self
            .surface
            .present_dirty(pixmap.width(), pixmap.height(), pixmap.data(), dirty)
        {
            Ok(()) => {
                // Keep the visual attached until its CPU replacement is ready.
                if self.gpu.is_some() {
                    self.detach();
                    tracing::info!("GPU acceleration disabled; using tiny-skia");
                }
                self.last_cpu_bounds = current_bounds;
                Submission::Presented
            }
            Err(error) => {
                self.last_cpu_bounds = None;
                tracing::error!(%error, "CPU frame submission failed");
                Submission::Failed
            }
        }
    }

    /// Called only after a successful submission, reusing the bounds already
    /// computed during GPU or CPU rendering.
    pub(crate) fn presented_bounds(&self, _frame: &DockFrame) -> Option<dock_core::Rect> {
        if let Some(gpu) = &self.gpu {
            gpu.last_presented_bounds()
        } else {
            self.last_cpu_bounds
        }
    }

    /// DirectComposition requests a paint after device loss, even when no
    /// animation is running. Return true if the window needs a CPU repaint.
    pub(crate) fn recover_on_paint(&mut self) -> bool {
        if !self.gpu_blocked
            && let Some(gpu) = &self.gpu
            && let Err(error) = gpu.check_device()
        {
            self.force_cpu_fallback(&format!("GPU device lost: {error}"));
            return true;
        }
        false
    }

    pub(crate) fn detach(&mut self) {
        self.gpu = None;
        self.input = InputMask::default();
        self.last_cpu_bounds = None;
    }

    pub(crate) fn invalidate_input_mask(&mut self) {
        self.input.invalidate();
    }

    pub(crate) fn force_cpu_fallback(&mut self, reason: &str) {
        // Stop new GPU submissions immediately, but leave the previous visual
        // attached until present_dirty succeeds. Otherwise the hit mask would
        // be the only foreground during a retry or a busy-frame backoff.
        if self.gpu_blocked {
            return;
        }
        self.gpu_blocked = true;
        self.gpu_fallback_occurred = true;
        tracing::warn!(reason, "switching this HWND to tiny-skia");
    }

    /// Releases transient GPU scratch buffers and trims DXGI driver caches
    /// without destroying the active D3D11 device or swap chain.
    pub(crate) fn trim(&mut self) {
        self.input.trim();
        if let Some(gpu) = &mut self.gpu {
            gpu.trim();
        }
    }

    pub(crate) fn prune_dead_textures(&mut self) {
        if let Some(gpu) = &mut self.gpu {
            gpu.prune_dead_textures();
        }
    }

    pub(crate) fn trim_idle(&mut self, mode: IdleTrimMode) {
        match mode {
            IdleTrimMode::Visible => {
                self.input.trim();
                if let Some(gpu) = &mut self.gpu {
                    gpu.trim_deep();
                }
            }
            IdleTrimMode::HiddenWarm => {
                self.surface.release_bitmap();
                self.input = InputMask::default();
                self.last_cpu_bounds = None;
                if let Some(gpu) = &mut self.gpu {
                    gpu.trim_hidden_warm(d2d::WARM_HIDDEN_TEXTURE_BUDGET_BYTES);
                }
            }
            IdleTrimMode::LongHidden => {
                self.surface.release_bitmap();
                self.input = InputMask::default();
                self.last_cpu_bounds = None;
                if let Some(gpu) = &mut self.gpu {
                    gpu.discard_textures();
                }
            }
        }
    }

    pub(crate) fn take_texture_stats(&mut self) -> TextureStats {
        self.gpu
            .as_mut()
            .map(GpuSurface::take_texture_stats)
            .unwrap_or_default()
    }
    pub(crate) fn hardware_available(&self) -> bool {
        !self.gpu_blocked
    }

    pub(crate) fn gpu_active(&self) -> bool {
        self.gpu.is_some()
    }

    pub(crate) fn gpu_fallback_occurred(&self) -> bool {
        self.gpu_fallback_occurred
    }
}

#[cfg(debug_assertions)]
fn test_fault() -> Option<TestFault> {
    match std::env::var("GLIDE_DOCK_GPU_TEST_FAULT").ok().as_deref() {
        Some("init") => Some(TestFault::Init),
        Some("present") => Some(TestFault::Present),
        Some("busy") => Some(TestFault::Busy),
        Some("busy_all") => Some(TestFault::BusyAlways),
        _ => None,
    }
}

fn dirty_rect_union(
    previous: Option<dock_core::Rect>,
    current: Option<dock_core::Rect>,
    width: u32,
    height: u32,
) -> Option<RECT> {
    let union = match (previous, current) {
        (Some(a), Some(b)) => dock_core::Rect::from_ltrb(
            a.left().min(b.left()),
            a.top().min(b.top()),
            a.right().max(b.right()),
            a.bottom().max(b.bottom()),
        ),
        _ => return None,
    };
    Some(RECT {
        left: (union.left() - 2.0).floor().clamp(0.0, width as f32) as i32,
        top: (union.top() - 2.0).floor().clamp(0.0, height as f32) as i32,
        right: (union.right() + 2.0).ceil().clamp(0.0, width as f32) as i32,
        bottom: (union.bottom() + 2.0).ceil().clamp(0.0, height as f32) as i32,
    })
}

fn present_with_busy_retries(
    max_retries: usize,
    mut wait: impl FnMut(),
    mut submit: impl FnMut(bool) -> Submission,
    gpu_requested: bool,
) -> Submission {
    for retry in 0..=max_retries {
        let result = submit(gpu_requested);
        if result != Submission::Busy {
            if retry > 0 {
                tracing::info!(retry, ?result, "first frame retry finished");
            }
            return result;
        }
        if retry < max_retries {
            wait();
        }
    }
    // Keep the configured preference. A later animation can retry the
    // GPU after the desktop has finished initializing.
    tracing::warn!("first GPU frame still busy after three retries, submitting CPU frame");
    submit(false)
}

#[derive(Default)]
pub(crate) struct TextureStats {
    pub(crate) requests: u64,
    pub(crate) hits: u64,
    pub(crate) upload_bytes: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_frame_retries_busy_and_falls_back_to_cpu_after_budget() {
        let mut calls = Vec::new();
        let mut waits = 0usize;
        let result = present_with_busy_retries(
            3,
            || waits += 1,
            |gpu| {
                calls.push(gpu);
                if gpu {
                    Submission::Busy
                } else {
                    Submission::Presented
                }
            },
            true,
        );
        assert_eq!(result, Submission::Presented);
        assert_eq!(waits, 3);
        assert_eq!(calls, vec![true, true, true, true, false]);

        let mut calls = Vec::new();
        let mut waits = 0usize;
        let result = present_with_busy_retries(
            3,
            || waits += 1,
            |gpu| {
                calls.push(gpu);
                if calls.len() <= 2 {
                    Submission::Busy
                } else {
                    Submission::Presented
                }
            },
            true,
        );
        assert_eq!(result, Submission::Presented);
        assert_eq!(waits, 2);
        assert_eq!(calls, vec![true, true, true]);
    }
}
