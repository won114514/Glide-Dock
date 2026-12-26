use super::*;
impl AppState {
    fn spawn_worker(
        &mut self,
        generation: u64,
        queue: EventQueue,
        hwnd_raw: isize,
        task: impl FnOnce() + Send + 'static,
    ) {
        match thread::Builder::new()
            .name("glide-bootstrap-worker".into())
            .spawn(task)
        {
            Ok(handle) => self.worker = Some(handle),
            Err(error) => {
                push_event(
                    &queue,
                    hwnd_raw,
                    generation,
                    WorkerEvent::Failed {
                        title: "无法启动下载任务".into(),
                        detail: error.to_string(),
                        tag: self.tag.clone(),
                        failed_source: None,
                        has_partial: false,
                    },
                );
            }
        }
    }

    pub(super) fn start_prepare(&mut self, mode: ReleaseRouteMode) {
        self.mode = mode;
        self.prepared = None;
        self.anim.done_at = None;
        self.phase = Phase::Checking;
        self.anim.display_progress = 0.0;
        self.mark_phase_transition("安装 Glide-Dock");
        let (generation, cancel, queue, hwnd_raw) = self.next_worker_slot();
        let config = self.config.clone();
        let worker_queue = queue.clone();
        self.spawn_worker(generation, queue, hwnd_raw, move || {
            prepare_release(&config, mode, &cancel, |event| {
                push_event(&worker_queue, hwnd_raw, generation, event);
            });
        });
        self.ensure_animating();
    }

    pub(super) fn start_download(&mut self, prepared: PreparedRelease) {
        self.anim.done_at = None;
        self.tag = Some(prepared.tag.clone());
        self.phase = Phase::Downloading {
            source: prepared.primary_source,
            received: 0,
            total: prepared.installer_size,
            bytes_per_sec: 0,
            resumed: prepared.has_partial,
        };
        self.anim.display_progress = 0.0;
        self.mark_phase_transition("下载 Glide-Dock");
        let (generation, cancel, queue, hwnd_raw) = self.next_worker_slot();
        let worker_queue = queue.clone();
        self.spawn_worker(generation, queue, hwnd_raw, move || {
            download_prepared(&prepared, &cancel, |event| {
                push_event(&worker_queue, hwnd_raw, generation, event);
            });
        });
        self.ensure_animating();
    }

    pub(super) fn start_launch(
        &mut self,
        tag: String,
        path: PathBuf,
        expected_sha256: String,
        cached: bool,
    ) {
        let (generation, _cancel, queue, hwnd_raw) = self.next_worker_slot();
        let passthrough = self.config.passthrough_args.clone();
        if self.anim.done_at.is_none() {
            self.anim.done_at = Some(Instant::now());
        }
        self.phase = Phase::Launching { cached };
        self.anim.display_progress = 1.0;
        self.mark_phase_transition("已准备就绪");
        let worker_queue = queue.clone();
        self.spawn_worker(generation, queue, hwnd_raw, move || {
            launch_verified_cache(
                tag,
                &path,
                &expected_sha256,
                &passthrough,
                cached,
                |event| {
                    push_event(&worker_queue, hwnd_raw, generation, event);
                },
            );
        });
        self.ensure_animating();
    }

    pub(super) fn stop_worker_nonblocking(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        let _ = self.worker.take();
        self.queue.lock_recover().clear();
    }

    pub(super) fn drain_events(&mut self) {
        let events: Vec<(u64, WorkerEvent)> = self.queue.lock_recover().drain(..).collect();
        for (generation, event) in events {
            if generation != self.worker_gen {
                continue;
            }
            match event {
                WorkerEvent::Checking { mode } => {
                    self.mode = mode;
                    self.phase = Phase::Checking;
                    self.anim.done_at = None;
                    self.mark_phase_transition("安装 Glide-Dock");
                }
                WorkerEvent::Prepared(prepared) => {
                    self.tag = Some(prepared.tag.clone());
                    let cached = prepared.cached;
                    let has_partial = prepared.has_partial;
                    self.prepared = Some(*prepared);
                    self.anim.done_at = None;
                    self.phase = Phase::Ready {
                        cached,
                        has_partial,
                    };
                    self.mark_phase_transition("安装 Glide-Dock");
                }
                WorkerEvent::Downloading {
                    tag,
                    source,
                    received,
                    total,
                    bytes_per_sec,
                    resumed,
                } => {
                    self.tag = Some(tag);
                    self.phase = Phase::Downloading {
                        source,
                        received,
                        total,
                        bytes_per_sec,
                        resumed,
                    };
                    self.anim.done_at = None;
                    self.mark_phase_transition("下载 Glide-Dock");
                }
                WorkerEvent::Verifying { tag } => {
                    self.tag = Some(tag);
                    self.phase = Phase::Verifying;
                    self.anim.display_progress = 1.0;
                    self.mark_phase_transition("校验 Glide-Dock");
                }
                WorkerEvent::Downloaded { tag, path } => {
                    self.tag = Some(tag.clone());
                    if let Some(expected_sha256) =
                        self.prepared.as_ref().map(|p| p.expected_sha256.clone())
                    {
                        self.start_launch(tag, path, expected_sha256, false);
                        return;
                    }
                }
                WorkerEvent::Launching { tag, cached } => {
                    self.tag = Some(tag);
                    if self.anim.done_at.is_none() {
                        self.anim.done_at = Some(Instant::now());
                    }
                    self.phase = Phase::Launching { cached };
                    self.anim.display_progress = 1.0;
                    self.mark_phase_transition("已准备就绪");
                }
                WorkerEvent::Launched => {
                    if self.anim.done_at.is_none() {
                        self.anim.done_at = Some(Instant::now());
                    }
                    self.phase = Phase::Launched;
                    self.anim.display_progress = 1.0;
                    self.mark_phase_transition("已准备就绪");
                    let delay_ms = if self.motion { 420 } else { 100 };
                    unsafe {
                        let _ = SetTimer(Some(self.hwnd), TIMER_AUTOCLOSE, delay_ms, None);
                    }
                }
                WorkerEvent::Cancelled { tag, has_partial } => {
                    if let Some(t) = tag {
                        self.tag = Some(t);
                    }
                    self.anim.done_at = None;
                    self.phase = Phase::Cancelled { has_partial };
                    self.mark_phase_transition("已取消下载");
                    if self.closing {
                        unsafe {
                            let _ = DestroyWindow(self.hwnd);
                        }
                        return;
                    }
                }
                WorkerEvent::Failed {
                    title,
                    detail,
                    tag,
                    failed_source,
                    has_partial,
                } => {
                    if let Some(t) = tag {
                        self.tag = Some(t);
                    }
                    self.anim.done_at = None;
                    self.mark_phase_transition(&title);
                    self.phase = Phase::Failed {
                        title,
                        detail,
                        failed_source,
                        has_partial,
                    };
                }
            }
        }
        self.ensure_animating();
    }

    pub(super) fn open_browser_fallback(&self) {
        let url = wide(&browser_release_url(self.mode, self.tag.as_deref()));
        unsafe {
            let _ = ShellExecuteW(
                Some(self.hwnd),
                w!("open"),
                PCWSTR(url.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOW,
            );
        }
    }

    pub(super) fn reveal_file(&self, path: &Path) {
        let _ = Command::new("explorer.exe")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn();
    }

    pub(super) fn select_source(&mut self, next: ReleaseRouteMode) {
        if self.mode == next
            || matches!(
                self.phase,
                Phase::Verifying | Phase::Launching { .. } | Phase::Launched
            )
        {
            return;
        }
        self.start_prepare(next);
    }

    pub(super) fn handle_button(&mut self, id: HitId) {
        match id {
            HitId::Close => self.request_close(),
            HitId::SourceSmart => self.select_source(ReleaseRouteMode::Smart),
            HitId::SourceCnb => self.select_source(ReleaseRouteMode::Cnb),
            HitId::SourceGithub => self.select_source(ReleaseRouteMode::Github),
            HitId::CancelLink => {
                if matches!(self.phase, Phase::Checking | Phase::Downloading { .. }) {
                    self.cancel.store(true, Ordering::Relaxed);
                }
            }
            HitId::FooterLink => match &self.phase {
                Phase::Ready { cached: true, .. } => {
                    if let Some(prepared) = &self.prepared {
                        self.reveal_file(&prepared.final_path);
                    }
                }
                Phase::Failed { .. } => self.open_browser_fallback(),
                _ => {}
            },
            HitId::Primary => match &self.phase {
                Phase::Ready { cached: true, .. } => {
                    if let Some(prepared) = self.prepared.clone() {
                        self.start_launch(
                            prepared.tag,
                            prepared.final_path,
                            prepared.expected_sha256,
                            true,
                        );
                    }
                }
                Phase::Ready { cached: false, .. }
                | Phase::Cancelled { .. }
                | Phase::Failed { .. } => {
                    if let Some(prepared) = self.prepared.clone() {
                        self.start_download(prepared);
                    } else {
                        self.start_prepare(self.mode);
                    }
                }
                _ => {}
            },
            HitId::Secondary => match &self.phase {
                Phase::Ready { .. } | Phase::Cancelled { .. } => unsafe {
                    let _ = DestroyWindow(self.hwnd);
                },
                Phase::Failed { failed_source, .. } => {
                    let next_mode = match failed_source {
                        Some(ReleaseSource::Cnb) => ReleaseRouteMode::Github,
                        Some(ReleaseSource::Github) => ReleaseRouteMode::Cnb,
                        None => match self.mode {
                            ReleaseRouteMode::Cnb => ReleaseRouteMode::Github,
                            _ => ReleaseRouteMode::Cnb,
                        },
                    };
                    self.start_prepare(next_mode);
                }
                _ => {}
            },
        }
    }

    pub(super) fn request_close(&mut self) {
        if matches!(self.phase, Phase::Checking | Phase::Downloading { .. }) {
            self.closing = true;
            self.cancel.store(true, Ordering::Relaxed);
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        } else if !matches!(self.phase, Phase::Launching { .. }) {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}
