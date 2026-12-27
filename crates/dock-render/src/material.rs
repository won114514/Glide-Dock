//! Latest-only work queue for static glass layers. The UI never waits for pixels.
use crate::{
    LiquidBackdropSource,
    cache::{LiquidOverlayKey, LiquidRefractedKey},
    liquid_glass::{self, LiquidOverlaySlices, LiquidRefractedBand},
};
use dock_core::LockRecover;
use dock_core::theme::ResolvedTheme;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

type Key = (LiquidOverlayKey, Option<LiquidRefractedKey>);
struct Job {
    key: Key,
    source: Option<LiquidBackdropSource>,
    overlay: bool,
}
struct Layers {
    key: Key,
    overlay: Option<LiquidOverlaySlices>,
    refracted: Option<Arc<LiquidRefractedBand>>,
}
impl Job {
    fn render(self) -> Layers {
        let k = self.key.0;
        let scale = f32::from_bits(k.scale_bits);
        let radius = f32::from_bits(k.radius_bits);
        let opacity = f32::from(k.opacity_u8) / 255.0;
        let theme = if k.dark {
            ResolvedTheme::Dark
        } else {
            ResolvedTheme::Light
        };
        let overlay = if self.overlay {
            liquid_glass::render_static_overlay_slices(k.height, radius, scale, theme, opacity)
        } else {
            None
        };
        let refracted = self.source.and_then(|s| {
            liquid_glass::build_refracted_band(
                &s.pixels,
                s.band_rect,
                radius,
                scale,
                theme,
                opacity,
            )
            .map(Arc::new)
        });
        Layers {
            key: self.key,
            overlay,
            refracted,
        }
    }
}

#[derive(Default)]
pub(crate) struct MaterialWorker {
    pub notify: Option<Arc<dyn Fn() + Send + Sync>>,
    wake: Option<mpsc::SyncSender<()>>,
    job: Arc<Mutex<Option<Job>>>,
    result: Arc<Mutex<Option<Layers>>>,
    pending: Option<Key>,
    completed: Option<Key>,
}

impl MaterialWorker {
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }
    fn start(&mut self) -> bool {
        let Some(notify) = self.notify.clone() else {
            return false;
        };
        let (tx, rx) = mpsc::sync_channel(1);
        let jobs = self.job.clone();
        let results = self.result.clone();
        let worker = std::thread::Builder::new()
            .name("glide-liquid".into())
            .spawn(move || {
                loop {
                    match rx.recv_timeout(Duration::from_secs(10)) {
                        Ok(()) => {}
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            crate::blur::release_scratch();
                            continue;
                        }
                        Err(_) => break,
                    }
                    let Some(job) = jobs.lock_recover().take() else {
                        continue;
                    };
                    let layers = job.render();
                    if Arc::strong_count(&results) == 1 {
                        break;
                    }
                    *results.lock_recover() = Some(layers);
                    notify();
                }
            });
        if worker.is_err() {
            return false;
        }
        self.wake = Some(tx);
        true
    }

    // A key includes wallpaper generation, band dimensions, scale and theme.
    pub fn prepare(
        &mut self,
        key: Key,
        source: Option<&LiquidBackdropSource>,
        needs_overlay: bool,
        needs_refraction: bool,
    ) -> (
        Option<LiquidOverlaySlices>,
        Option<Arc<LiquidRefractedBand>>,
    ) {
        if !needs_overlay && !needs_refraction {
            self.pending = None;
            self.completed = None;
            return (None, None);
        }
        if self.completed == Some(key) {
            return (None, None);
        }
        if let Some(layers) = self.result.lock_recover().take()
            && layers.key == key
        {
            self.pending = None;
            self.completed = Some(key);
            return (layers.overlay, layers.refracted);
        }
        if self.pending != Some(key) && (self.wake.is_some() || self.start()) {
            self.completed = None;
            self.pending = Some(key);
            *self.job.lock_recover() = Some(Job {
                key,
                source: source.filter(|_| needs_refraction).cloned(),
                overlay: needs_overlay,
            });
            if self.wake.as_ref().is_none_or(|wake| {
                matches!(wake.try_send(()), Err(mpsc::TrySendError::Disconnected(_)))
            }) {
                self.wake = None;
                self.pending = None;
            }
        }
        (None, None)
    }
}
