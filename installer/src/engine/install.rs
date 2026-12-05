//! Transactional payload extraction, upgrade rollback, and optional Release font installs.

use std::fs::{self, File};
use std::io::{self, Cursor, Read, Write};
use std::path::Path;

use zip::ZipArchive;

use super::registry::{
    RegKey, registration_matches, registry_root, restore_registration, snapshot_registration,
    write_registration,
};
use super::shortcuts::create_shortcuts;
use super::validation::{payload_path, resolve_install_target, validate_capacity};
use super::{
    InstallOptions, InstallProgress, InstallRecord, InstallScope, LEGACY_UNINSTALL_KEY,
    UNINSTALL_EXE, ensure_update_allowed, operation_lock, payload_bytes, platform_supported,
    remove_install_tree, request_dock_shutdown, uninstaller_bytes, unique_nanos,
};

/// Transactionally extracts and registers the application.
pub fn install(
    options: &InstallOptions,
    mut report: impl FnMut(InstallProgress),
) -> io::Result<InstallRecord> {
    let _operation = operation_lock()?;
    if !platform_supported() {
        return Err(io::Error::other(
            "此版本需要 Windows 10 1809 或更新的 64 位 Windows。",
        ));
    }
    if options.scope == InstallScope::AllUsers && !dock_platform_windows::is_elevated() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "全用户安装需要管理员权限。",
        ));
    }
    ensure_update_allowed(options)?;
    if uninstaller_bytes().is_empty() {
        return Err(io::Error::other("安装包未包含卸载程序。"));
    }
    let directory = resolve_install_target(options)?;
    if crate::elevation::is_inside(&std::env::current_exe()?, &directory) {
        return Err(io::Error::other(
            "请从“下载”文件夹或临时目录运行新版安装包。",
        ));
    }
    validate_capacity(&directory)?;
    let parent = directory
        .parent()
        .ok_or_else(|| io::Error::other("invalid install path"))?;
    fs::create_dir_all(parent)?;
    let token = format!("{}-{}", std::process::id(), unique_nanos());
    let stage = parent.join(format!(".Glide-Dock-stage-{token}"));
    let backup = parent.join(format!(".Glide-Dock-backup-{token}"));
    let root = registry_root(options.scope);
    let registration_before = snapshot_registration(root)?;
    let mut old_moved = false;
    let mut new_moved = false;
    let result = (|| {
        report(InstallProgress {
            percent: 2,
            message: "正在验证安装文件…".into(),
        });
        fs::create_dir(&stage)?;
        extract_payload(&stage, &mut report)?;
        fs::write(stage.join(UNINSTALL_EXE), uninstaller_bytes())?;
        report(InstallProgress {
            percent: 83,
            message: "正在关闭 Glide-Dock…".into(),
        });
        request_dock_shutdown(&directory)?;
        ensure_update_allowed(options)?;
        resolve_install_target(options)?;
        if directory.exists() {
            report(InstallProgress {
                percent: 88,
                message: "正在保留旧版本以便回滚…".into(),
            });
            fs::rename(&directory, &backup)?;
            old_moved = true;
        }
        fs::rename(&stage, &directory)?;
        new_moved = true;
        if options.update && old_moved {
            preserve_existing_fonts(
                &backup.join("assets").join("fonts"),
                &directory.join("assets").join("fonts"),
            );
        }
        report(InstallProgress {
            percent: 94,
            message: "正在创建快捷方式…".into(),
        });
        create_shortcuts(&directory, options.scope, options.create_desktop_shortcut)?;
        write_registration(&directory, options.scope)?;
        Ok(())
    })();

    if let Err(error) = result {
        restore_registration(root, registration_before.as_ref());
        if new_moved {
            let _ = remove_install_tree(&directory, parent);
        }
        if old_moved && backup.exists() {
            let _ = fs::rename(&backup, &directory);
        }
        let _ = remove_install_tree(&stage, parent);
        return Err(error);
    }
    if old_moved && let Err(error) = remove_install_tree(&backup, parent) {
        tracing::warn!(
            path = %backup.display(),
            %error,
            "installed successfully but could not remove the rollback copy"
        );
    }
    if options.update && registration_matches(options.scope, LEGACY_UNINSTALL_KEY, &directory)? {
        let _ = RegKey::delete(root, LEGACY_UNINSTALL_KEY);
    }
    report(InstallProgress {
        percent: 100,
        message: "程序文件与快捷方式已准备完成。".into(),
    });
    Ok(InstallRecord {
        scope: options.scope,
        version: Some(env!("CARGO_PKG_VERSION").into()),
        install_directory: directory,
    })
}

fn preserve_existing_fonts(backup_fonts: &Path, target_fonts: &Path) {
    if !backup_fonts.is_dir() {
        return;
    }
    let _ = fs::create_dir_all(target_fonts);
    let Ok(entries) = fs::read_dir(backup_fonts) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let target_subdir = target_fonts.join(entry.file_name());
        if !target_subdir.exists() {
            let _ = copy_font_tree(&entry.path(), &target_subdir);
        }
    }
}

fn copy_font_tree(source: &Path, destination: &Path) -> io::Result<()> {
    fs::create_dir_all(destination)?;
    for item in fs::read_dir(source)? {
        let item = item?;
        let file_type = item.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_file() {
            fs::copy(item.path(), destination.join(item.file_name()))?;
        }
    }
    Ok(())
}

/// Downloads and installs user-selected font packages from Release without failing core setup.
pub fn install_selected_fonts(
    install_directory: &Path,
    selected_fonts: &[String],
    mut report: impl FnMut(InstallProgress),
) -> Vec<String> {
    let catalog = dock_platform_windows::builtin_font_catalog();
    let mut entries = Vec::new();
    for id in selected_fonts {
        let normalized = dock_core::normalize_font_id(id);
        if let Some(entry) = catalog.iter().find(|item| item.id == normalized)
            && !entries
                .iter()
                .any(|existing: &&dock_core::FontCatalogEntry| existing.id == entry.id)
        {
            entries.push(entry);
        }
    }
    if entries.is_empty() {
        return Vec::new();
    }

    report(InstallProgress {
        percent: 5,
        message: "正在连接 Release 获取字体列表…".into(),
    });
    let remote = match dock_platform_windows::font_release::fetch_remote_font_manifest(env!(
        "CARGO_PKG_VERSION"
    )) {
        Ok(remote) => remote,
        Err(error) => {
            return vec![format!(
                "未能下载所选字体（{error}）；安装完成后可在设置页面重试下载。"
            )];
        }
    };

    let staging_root = std::env::temp_dir().join(format!(
        "glide-setup-fonts-{}-{}",
        std::process::id(),
        unique_nanos()
    ));
    let target_fonts_root = install_directory.join("assets").join("fonts");
    let total = entries.len();
    let mut warnings = Vec::new();

    for (index, entry) in entries.iter().enumerate() {
        let base_percent = (index * 90 / total) as u8;
        let span_percent = (90 / total).max(1) as u8;
        report(InstallProgress {
            percent: 5 + base_percent,
            message: format!("正在下载字体（{}/{total}）：{}…", index + 1, entry.name),
        });
        let result = dock_platform_windows::font_release::download_and_extract_font(
            &remote,
            entry,
            &staging_root,
            |source, pct| {
                let scaled =
                    5 + base_percent + (u16::from(pct) * u16::from(span_percent) / 100) as u8;
                report(InstallProgress {
                    percent: scaled.min(98),
                    message: format!(
                        "正在从 {} 下载字体（{}/{total}）：{}（{pct}%）",
                        source.label(),
                        index + 1,
                        entry.name
                    ),
                });
            },
        )
        .and_then(|staged_dir| {
            dock_platform_windows::font_release::install_staged_font_dir(
                &target_fonts_root,
                &entry.dir,
                &staged_dir,
            )
            .map_err(|error| error.to_string())
        });
        if let Err(error) = result {
            warnings.push(format!(
                "字体 {} 下载失败：{error}（安装完成后可在设置中重试）",
                entry.name
            ));
        }
    }

    let _ = fs::remove_dir_all(&staging_root);
    report(InstallProgress {
        percent: 100,
        message: "字体下载处理完成。".into(),
    });
    warnings
}

fn extract_payload(destination: &Path, report: &mut impl FnMut(InstallProgress)) -> io::Result<()> {
    let mut archive = ZipArchive::new(Cursor::new(payload_bytes())).map_err(io::Error::other)?;
    let total = archive.file_names().count().max(1);
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(io::Error::other)?;
        let relative = payload_path(&entry).map_err(io::Error::other)?;
        let destination_path = destination.join(relative);
        if !destination_path.starts_with(destination) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "安装包包含无效的文件路径。",
            ));
        }
        if entry.is_dir() {
            fs::create_dir_all(destination_path)?;
            continue;
        }
        if entry
            .unix_mode()
            .is_some_and(|mode| mode & 0o170000 == 0o120000)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "安装包不能包含符号链接。",
            ));
        }
        let parent = destination_path
            .parent()
            .ok_or_else(|| io::Error::other("invalid payload path"))?;
        fs::create_dir_all(parent)?;
        let mut file = File::create(&destination_path)?;
        let declared = entry.size();
        let mut copied = 0u64;
        let mut buffer = [0; 64 * 1024];
        loop {
            let bytes = entry.read(&mut buffer)?;
            if bytes == 0 {
                break;
            }
            copied = copied
                .checked_add(bytes as u64)
                .ok_or_else(|| io::Error::other("extracted file size overflow"))?;
            if copied > declared {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "安装文件超过了压缩包声明的大小。",
                ));
            }
            file.write_all(&buffer[..bytes])?;
        }
        if copied != declared {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "安装文件大小与压缩包声明不一致。",
            ));
        }
        report(InstallProgress {
            percent: 5 + (index * 75 / total) as u8,
            message: format!("正在释放程序文件（{}/{total}）…", index + 1),
        });
    }
    Ok(())
}
