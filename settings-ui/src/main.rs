//! Short-lived GPUI process. Only the host writes the user's configuration.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod assets;
mod capsule;
mod components;
mod fonts;
mod glass_controls;
mod glass_style;
mod hotkey;
mod ipc;
mod licenses;
mod liquid;
mod material;
mod native;
mod pages;
mod panel;
#[cfg(any(all(debug_assertions, feature = "capture"), feature = "preview", test))]
mod preview;
mod session;
mod settings;
#[cfg(test)]
mod tests;
use dock_ui::theme;
#[cfg(test)]
mod windows_tests;
mod windows_ui;

use dock_core::settings_ipc::{MAX_COPYDATA_BYTES, UiBootstrap, UiLaunchMode};
use gpui::{prelude::*, *};
use panel::Kind;
use session::Session;
use std::{io::Read, process::ExitCode};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

fn application() -> anyhow::Result<Application> {
    Ok(dock_ui::application()?.with_quit_mode(QuitMode::Explicit))
}
fn read_bootstrap(reader: impl Read) -> anyhow::Result<UiBootstrap> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_COPYDATA_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= MAX_COPYDATA_BYTES,
        "bootstrap payload exceeds 1 MiB"
    );
    Ok(serde_json::from_slice(&bytes)?)
}
fn start() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    // SAFETY: set process DPI awareness before creating the dispatcher or any window.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    native::bind_packaged_aumid();
    let _com = dock_platform_windows::ComGuard::sta();
    #[cfg(any(all(debug_assertions, feature = "capture"), feature = "preview", test))]
    if let Some(dev) = preview::parse(&args) {
        return preview::run(dev);
    }
    let mut d = read_bootstrap(std::io::stdin())?;
    let kind = match d.mode {
        UiLaunchMode::Settings => Kind::Settings,
        UiLaunchMode::Update => Kind::Update,
        UiLaunchMode::Announcement if d.popup_announcement.is_none() => return Ok(()),
        UiLaunchMode::Announcement => Kind::Announcement,
        UiLaunchMode::Notice(_) => Kind::Notice,
    };
    let hwnd = args
        .windows(2)
        .find(|p| p[0] == "--dock-hwnd")
        .and_then(|p| p[1].parse().ok())
        .unwrap_or(d.dock_hwnd);
    ipc::init_ipc_globals(hwnd, std::mem::take(&mut d.session_token));
    let events = ipc::event_stream();
    let (commands, threads) = ipc::spawn_ipc_threads(hwnd);
    #[cfg(debug_assertions)]
    if kind == Kind::Settings && std::env::var_os("GLIDE_DOCK_UI_SMOKE").is_some() {
        use settings::Edit;
        for edit in [
            Edit::Material(dock_core::models::BackgroundStyle::Crystal),
            Edit::RenderMode(dock_core::models::RenderMode::Gpu),
            Edit::Hide(true),
        ] {
            let _ = commands.send(edit.apply(&mut d));
        }
        return Ok(());
    }
    application()?.run(move |cx| {
        let state = cx.new(|_| Session::new(d, commands, false));
        let weak = state.downgrade();
        cx.on_window_closed(move |cx, id| {
            let _ = weak.update(cx, |s, cx| s.closed(id, cx));
        })
        .detach();
        state.update(cx, |s, cx| {
            s.open(kind, cx);
            s.fonts(cx)
        });
        cx.spawn(async move |cx| {
            while let Ok(event) = events.recv().await {
                state.update(cx, |s, cx| s.event(event, cx));
            }
        })
        .detach()
    });
    drop(threads);
    Ok(())
}
fn main() -> ExitCode {
    match start() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("glide-settings: {err:#}");
            if !cfg!(debug_assertions) {
                dock_platform_windows::show_message(
                    Default::default(),
                    "Glide-Dock 设置",
                    &format!("无法启动设置窗口。{err}"),
                    true,
                )
            }
            ExitCode::FAILURE
        }
    }
}
