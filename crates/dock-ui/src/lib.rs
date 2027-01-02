//! Shared UI resources. The Dock process itself does not depend on this crate.
pub mod assets;
pub mod chrome;
pub mod input;
pub mod motion;
pub mod setup;
pub mod theme;

use gpui::Application;
use std::rc::Rc;

/// A fallible platform constructor lets us report graphics initialization errors via Win32.
pub fn application() -> anyhow::Result<Application> {
    let platform: Rc<dyn gpui_platform::Platform> =
        Rc::new(gpui_platform_windows::WindowsPlatform::new(false)?);
    Ok(Application::with_platform(platform).with_assets(assets::Assets))
}
