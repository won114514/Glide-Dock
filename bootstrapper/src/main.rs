#![cfg_attr(not(test), windows_subsystem = "windows")]

mod downloader;
mod ui;

use dock_platform_windows::system::{is_low_integrity, show_message, windows_build};
use windows::Win32::Foundation::HWND;

const PRODUCT_TITLE: &str = "Glide-Dock 安装程序";
const MIN_WINDOWS_BUILD: u32 = 17_763;

fn main() {
    if windows_build() < MIN_WINDOWS_BUILD {
        show_message(
            HWND::default(),
            PRODUCT_TITLE,
            "此安装程序需要 Windows 10 1809 或更高版本的 64 位系统。",
            true,
        );
        return;
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    let config = match downloader::parse_cli_args(&args) {
        Ok(cfg) => cfg,
        Err(message) => {
            show_message(HWND::default(), PRODUCT_TITLE, &message, true);
            return;
        }
    };

    let _com = dock_platform_windows::ComGuard::sta();
    if let Err(error) = ui::run(config, is_low_integrity()) {
        show_message(
            HWND::default(),
            PRODUCT_TITLE,
            &format!("无法打开在线安装窗口：{error}"),
            true,
        );
    }
}
