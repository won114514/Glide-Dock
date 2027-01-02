fn main() {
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
        resource.set("ProductName", "Glide-Dock");
        resource.set("CompanyName", "won114514");
        resource.set("FileDescription", "Glide-Dock online installer");
        resource.set("OriginalFilename", "Glide-Dock-WebSetup.exe");
        resource.set(
            "LegalCopyright",
            "Glide-Dock contributors (MIT OR Apache-2.0)",
        );
        // GPUI already embeds the asInvoker, Windows 10 and PerMonitorV2 manifest.
        resource
            .compile()
            .expect("failed to embed Glide-Dock bootstrapper resources");
    }
}
