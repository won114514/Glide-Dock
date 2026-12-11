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
        .unwrap_or_default()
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
            if is_excluded_shortcut_dir(&path) {
                continue;
            }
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
        if !should_recommend_shortcut(
            name,
            &resolved.target_path,
            resolved.arguments.as_deref(),
            resolved.launch_type,
        ) || !names.insert(name.to_lowercase())
        {
            continue;
        }
        apps.push(RecommendedApp {
            name: name.to_owned(),
            path,
            source: source.into(),
        });
    }
}

fn is_excluded_shortcut_dir(path: &Path) -> bool {
    let Some(dir_name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let lower = dir_name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "administrative tools"
            | "windows administrative tools"
            | "system tools"
            | "windows system"
            | "accessories"
            | "windows accessories"
            | "ease of access"
            | "accessibility"
            | "startup"
            | "maintenance"
            | "windows kits"
            | "windows powershell"
            | "visual studio tools"
            | "microsoft office tools"
    ) || matches!(
        dir_name.trim(),
        "管理工具"
            | "Windows 管理工具"
            | "系统工具"
            | "附件"
            | "Windows 附件"
            | "轻松使用"
            | "辅助功能"
            | "启动"
            | "维护"
            | "Microsoft Office 工具"
    )
}

fn should_recommend_shortcut(
    display_name: &str,
    target_path: &str,
    arguments: Option<&str>,
    launch_type: LaunchType,
) -> bool {
    let name = display_name.trim();
    if name.is_empty() {
        return false;
    }

    let lower_name = name.to_ascii_lowercase();
    let lower_target = target_path.trim().to_ascii_lowercase();
    let lower_args = arguments.unwrap_or_default().to_ascii_lowercase();

    // Exclude uninstallers, docs, logs, and web shortcut placeholders by display name.
    if lower_name.contains("uninstall")
        || name.contains("卸载")
        || lower_name.contains("readme")
        || lower_name.contains("release notes")
        || lower_name.contains("manual")
        || lower_name.contains("module docs")
        || lower_name.contains("documentation")
        || name.contains("官方网站")
        || name.contains("帮助文档")
        || name.contains("安装向导")
        || lower_name.contains("install additional tools")
        || lower_name == "visual studio installer"
    {
        return false;
    }

    // Exclude developer CLI prompts, SDK/Office diagnostic tools, and Windows built-in admin tools.
    if [
        "application verifier",
        "developer command prompt",
        "developer powershell",
        "native tools command prompt",
        "cross tools command prompt",
        "command prompt",
        "debuggable package manager",
        "spreadsheet compare",
        "database compare",
        "dfrgui",
        "disk cleanup",
        "recoverydrive",
        "recovery drive",
        "registry editor",
        "remote desktop connection",
        "resource monitor",
        "performance monitor",
        "steps recorder",
        "character map",
        "component services",
        "computer management",
        "event viewer",
        "iscsi initiator",
        "memory diagnostics",
        "odbc data sources",
        "print management",
        "security configuration",
        "system configuration",
        "system information",
        "task scheduler",
        "windows defender firewall",
        "windows app cert kit",
        "gpuview",
        "windows performance",
        "powershell ise",
    ]
    .iter()
    .any(|pattern| lower_name.contains(pattern))
        || [
            "磁盘清理",
            "碎片整理",
            "优化驱动器",
            "恢复驱动器",
            "注册表编辑器",
            "远程桌面连接",
            "资源监视器",
            "性能监视器",
            "步骤记录器",
            "字符映射表",
            "组件服务",
            "计算机管理",
            "事件查看器",
            "内存诊断",
            "打印管理",
            "系统配置",
            "系统信息",
            "任务计划程序",
            "语言首选项",
            "遥测日志",
        ]
        .iter()
        .any(|pattern| name.contains(pattern))
    {
        return false;
    }

    if launch_type != LaunchType::PackagedApp {
        let target = Path::new(target_path);
        let stem = target
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();

        if matches!(
            stem.as_str(),
            "cmd"
                | "powershell"
                | "pwsh"
                | "powershell_ise"
                | "wscript"
                | "cscript"
                | "mshta"
                | "rundll32"
                | "msiexec"
                | "regedit"
                | "dfrgui"
                | "cleanmgr"
                | "psr"
                | "resmon"
                | "perfmon"
                | "recoverydrive"
                | "mstsc"
                | "msinfo32"
                | "msconfig"
                | "mmc"
                | "charmap"
                | "mdsched"
                | "iscsicpl"
                | "odbcad32"
                | "appverif"
                | "vs_installer"
                | "uninst"
                | "uninstall"
                | "unins000"
                | "spreadsheetcompare"
                | "databasecompare"
        ) || stem.starts_with("unins")
        {
            return false;
        }

        // System32/SysWOW64/WinSxS binaries are admin/system tools; everyday Windows apps
        // (Explorer, Edge, Calculator) are added explicitly in scan_installed_apps_sta.
        let normalized_target = lower_target.replace('/', "\\");
        let windir = std::env::var("WINDIR")
            .unwrap_or_else(|_| r"C:\Windows".to_string())
            .to_ascii_lowercase();
        if normalized_target.starts_with(&format!("{windir}\\system32\\"))
            || normalized_target.starts_with(&format!("{windir}\\syswow64\\"))
            || normalized_target.starts_with(&format!("{windir}\\winsxs\\"))
            || normalized_target == format!("{windir}\\regedit.exe")
            || normalized_target == format!("{windir}\\explorer.exe")
        {
            return false;
        }

        // Skip shortcuts that merely launch a script or developer shell via arguments.
        if lower_args.contains("vsdevcmd") || lower_args.contains("launch-vsdevshell") {
            return false;
        }
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_system_admin_dev_shells_and_uninstallers() {
        for (name, target, args) in [
            (
                "Application Verifier (WOW)",
                r"C:\Windows\SysWOW64\appverif.exe",
                None,
            ),
            (
                "Application Verifier (X64)",
                r"C:\Windows\System32\appverif.exe",
                None,
            ),
            (
                "Developer Command Prompt for VS 2026",
                r"C:\Windows\System32\cmd.exe",
                Some(r"/k C:\VS\Common7\Tools\VsDevCmd.bat"),
            ),
            (
                "Developer PowerShell for VS",
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
                Some("-NoExit -Command Launch-VsDevShell"),
            ),
            ("dfrgui", r"C:\Windows\System32\dfrgui.exe", None),
            ("Disk Cleanup", r"C:\Windows\System32\cleanmgr.exe", None),
            (
                "RecoveryDrive",
                r"C:\Windows\System32\RecoveryDrive.exe",
                None,
            ),
            ("Registry Editor", r"C:\Windows\regedit.exe", None),
            (
                "Remote Desktop Connection",
                r"C:\Windows\System32\mstsc.exe",
                None,
            ),
            (
                "Resource Monitor",
                r"C:\Windows\System32\perfmon.exe",
                Some("/res"),
            ),
            (
                "Spreadsheet Compare",
                r"C:\Program Files\Microsoft Office\root\Office16\DCF\SPREADSHEETCOMPARE.EXE",
                None,
            ),
            ("Steps Recorder", r"C:\Windows\System32\psr.exe", None),
            (
                "卸载微信",
                r"C:\Program Files\Tencent\Weixin\Uninstall.exe",
                None,
            ),
            (
                "Visual Studio Installer",
                r"C:\Program Files (x86)\Microsoft Visual Studio\Installer\setup.exe",
                None,
            ),
        ] {
            assert!(
                !should_recommend_shortcut(name, target, args, LaunchType::Auto),
                "expected {name} to be filtered out"
            );
        }
    }

    #[test]
    fn keeps_everyday_desktop_applications() {
        for (name, target) in [
            (
                "Antigravity",
                r"C:\Users\Demo\AppData\Local\Programs\Antigravity\Antigravity.exe",
            ),
            ("Bandizip", r"C:\Program Files\Bandizip\Bandizip.exe"),
            (
                "Epic Games Launcher",
                r"C:\Program Files (x86)\Epic Games\Launcher\Portal\Binaries\Win32\EpicGamesLauncher.exe",
            ),
            (
                "RustRover 2026.3",
                r"C:\Program Files\JetBrains\RustRover 2026.3\bin\rustrover64.exe",
            ),
            ("Steam", r"C:\Program Files (x86)\Steam\steam.exe"),
            (
                "Visual Studio",
                r"C:\Program Files\Microsoft Visual Studio\2026\Community\Common7\IDE\devenv.exe",
            ),
            ("微信", r"C:\Program Files\Tencent\Weixin\Weixin.exe"),
        ] {
            assert!(
                should_recommend_shortcut(name, target, None, LaunchType::Auto),
                "expected {name} to stay in recommended apps"
            );
        }
    }

    #[test]
    fn excludes_admin_and_dev_tool_subfolders() {
        for folder in [
            Path::new(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Administrative Tools"),
            Path::new(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Windows Kits"),
            Path::new(
                r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Visual Studio\Visual Studio Tools",
            ),
            Path::new(
                r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Microsoft Office 工具",
            ),
        ] {
            assert!(
                is_excluded_shortcut_dir(folder),
                "expected {folder:?} to be excluded"
            );
        }
        assert!(!is_excluded_shortcut_dir(Path::new(
            r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\JetBrains"
        )));
    }
}
