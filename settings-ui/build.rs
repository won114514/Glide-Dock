fn main() {
    for path in [
        "ui/settings.slint",
        "ui/auth-window.slint",
        "ui/font-manager.slint",
        "ui/components.slint",
        "ui/notice-dialog.slint",
        "ui/update-window.slint",
        "ui/window-controls.slint",
        "ui/styles.slint",
        "ui/pages/general.slint",
        "ui/pages/appearance.slint",
        "ui/pages/behavior.slint",
        "ui/pages/motion.slint",
        "ui/pages/account.slint",
        "ui/pages/diagnostics.slint",
        "ui/pages/about.slint",
        "ui/pages/open-source.slint",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    slint_build::compile("ui/settings.slint").expect("failed to compile Glide-Dock settings UI");

    #[cfg(windows)]
    {
        let icon = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("assets")
            .join("brand")
            .join("03-Windows-ICO")
            .join("Glide-Dock-FullColor.ico");
        println!("cargo:rerun-if-changed={}", icon.display());
        let mut resource = winres::WindowsResource::new();
        resource.set_icon(icon.to_string_lossy().as_ref());
        resource
            .compile()
            .expect("failed to embed the Glide-Dock Windows icon");
    }
}
