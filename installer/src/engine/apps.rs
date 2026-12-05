//! First-run recommended application discovery and initial Dock configuration generation.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use dock_core::models::{DockConfig, DockItem, ItemKind, LaunchType};
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Programs, FOLDERID_PublicDesktop,
};

use super::RecommendedApp;
use super::shortcuts::known_folder;

/// Creates a fresh config only when the current user's config does not exist.
pub fn create_first_run_config(
    theme: dock_core::theme::ThemeMode,
    apps: &[RecommendedApp],
) -> io::Result<()> {
    let path = dock_storage::config_dir().join("config.json");
    if path.exists() {
        return Ok(());
    }
    let mut config = DockConfig::default();
    config.appearance.theme = theme;
    for app in apps {
        if app.path.is_file() {
            let mut item = DockItem::application(
                config.items.len() as u32 + 1,
                app.name.clone(),
                app.path.to_string_lossy().into_owned(),
            );
            item.launch_type = LaunchType::Auto;
            item.normalize();
            config.items.push(item);
        }
    }
    config.next_item_id = config.items.len() as u32 + 1;
    dock_storage::ConfigStore::new(path)
        .save(&config)
        .map_err(io::Error::other)
}

/// Scans Start Menu and desktop shortcuts for launchable applications.
pub fn scan_installed_apps() -> Vec<RecommendedApp> {
    std::thread::Builder::new()
        .name("glide-setup-app-scan".into())
        .spawn(scan_installed_apps_sta)
        .and_then(|worker| {
            worker
                .join()
                .map_err(|_| io::Error::other("应用扫描线程意外退出。"))
        })
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "could not scan installed applications");
            Vec::new()
        })
}

fn scan_installed_apps_sta() -> Vec<RecommendedApp> {
    let _com = dock_platform_windows::ComGuard::sta();
    let mut apps = Vec::new();
    let mut names = HashSet::new();
    for (folder, source) in [
        (&FOLDERID_Programs, "当前账户"),
        (&FOLDERID_Desktop, "当前账户桌面"),
        (&FOLDERID_CommonPrograms, "这台电脑"),
        (&FOLDERID_PublicDesktop, "公共桌面"),
    ] {
        if let Ok(directory) = known_folder(folder) {
            collect_application_shortcuts(&directory, source, 0, &mut names, &mut apps);
        }
    }

    let windows = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let program_files = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    let program_files_x86 = std::env::var_os("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));
    for (name, path) in [
        ("文件资源管理器", windows.join("explorer.exe")),
        (
            "Microsoft Edge",
            [
                program_files.join(r"Microsoft\Edge\Application\msedge.exe"),
                program_files_x86.join(r"Microsoft\Edge\Application\msedge.exe"),
            ]
            .into_iter()
            .find(|path| path.is_file())
            .unwrap_or_default(),
        ),
        ("计算器", windows.join(r"System32\calc.exe")),
    ] {
        if path.is_file() && names.insert(name.to_lowercase()) {
            apps.push(RecommendedApp {
                name: name.into(),
                path,
                source: "Windows".into(),
            });
        }
    }
    apps.sort_by_key(|app| app.name.to_lowercase());
    apps
}

fn collect_application_shortcuts(
    directory: &Path,
    source: &str,
    depth: usize,
    names: &mut HashSet<String>,
    apps: &mut Vec<RecommendedApp>,
) {
    if depth > 6 || apps.len() >= 300 {
        return;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        if apps.len() >= 300 {
            return;
        }
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            collect_application_shortcuts(&path, source, depth + 1, names, apps);
            continue;
        }
        if !file_type.is_file()
            || !path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("lnk"))
        {
            continue;
        }
        let resolved = dock_platform_windows::resolve(&path.to_string_lossy());
        if resolved.kind != ItemKind::Application
            || (resolved.launch_type != LaunchType::PackagedApp
                && !Path::new(&resolved.target_path).is_file())
        {
            continue;
        }
        let name = resolved.display_name.trim();
        if name.is_empty() || !names.insert(name.to_lowercase()) {
            continue;
        }
        apps.push(RecommendedApp {
            name: name.to_owned(),
            path,
            source: source.into(),
        });
    }
}
