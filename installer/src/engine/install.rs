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
    let mut fonts_preserved = true;
    let result = (|| {
        report(InstallProgress {
            percent: 2,
            message: "正在验证安装文件…".into(),
        });
        fs::create_dir(&stage)?;
        extract_payload(&stage, &mut report)?;
        write_uninstaller(&stage.join(UNINSTALL_EXE), uninstaller_bytes())?;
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
            rename_with_retry(&directory, &backup)?;
            old_moved = true;
        }
        fs::rename(&stage, &directory)?;
        new_moved = true;
        if options.update && old_moved {
            fonts_preserved = preserve_existing_fonts(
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
            let _ = rename_with_retry(&backup, &directory);
        }
        let _ = remove_install_tree(&stage, parent);
        return Err(error);
    }
    if old_moved {
        if fonts_preserved {
            let _ = remove_install_tree(&backup, parent);
        } else {
            // Deleting the backup now would permanently lose the user's downloaded
            // fonts; keep it and tell the user where to recover them.
            report(InstallProgress {
                percent: 99,
                message: format!(
                    "部分已下载字体未能迁移到新版本，旧版备份已保留在「{}」，可从中恢复 assets\\fonts。",
                    backup.display()
                ),
            });
        }
    }
    // Legacy-key cleanup is best-effort: a registry read failure here must not
    // report the whole install as failed after files are already deployed and
    // registered (a retry would then be blocked by "already installed").
    if options.update
        && registration_matches(options.scope, LEGACY_UNINSTALL_KEY, &directory).unwrap_or(false)
    {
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

fn rename_with_retry(from: &Path, to: &Path) -> io::Result<()> {
    for attempt in 0..10 {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) => {
                if attempt == 9 || !matches!(error.raw_os_error(), Some(5 | 32 | 33 | 145)) {
                    return Err(error);
                }
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
        }
    }
    unreachable!()
}

/// Copies user-downloaded font directories from the old install into the new one.
/// Returns `false` if any font directory could not be preserved so the caller can
/// keep the rollback backup instead of deleting the user's fonts.
fn preserve_existing_fonts(backup_fonts: &Path, target_fonts: &Path) -> bool {
    if !backup_fonts.is_dir() {
        return true;
    }
    let legacy_entries: std::collections::HashMap<String, dock_core::FontCatalogEntry> =
        fs::read(backup_fonts.join("catalog.json"))
            .ok()
            .and_then(|bytes| dock_platform_windows::parse_cloud_font_catalog(&bytes).ok())
            .map(|catalog| {
                catalog
                    .fonts
                    .into_iter()
                    .map(|entry| (entry.dir.to_ascii_lowercase(), entry))
                    .collect()
            })
            .unwrap_or_default();

    if fs::create_dir_all(target_fonts).is_err() {
        return false;
    }
    let Ok(entries) = fs::read_dir(backup_fonts) else {
        return false;
    };
    let mut all_preserved = true;
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let target_subdir = target_fonts.join(entry.file_name());
        if target_subdir.exists() {
            continue;
        }
        if copy_font_tree(&entry.path(), &target_subdir).is_err() {
            all_preserved = false;
            continue;
        }
        let sidecar_path = target_subdir.join("font.json");
        if !sidecar_path.is_file()
            && let Some(dir_name) = entry.file_name().to_str()
            && let Some(legacy_entry) = legacy_entries.get(&dir_name.to_ascii_lowercase())
        {
            let sidecar =
                dock_core::InstalledFontSidecar::from_entry(legacy_entry, "legacy-upgrade");
            if let Ok(bytes) = serde_json::to_vec_pretty(&sidecar) {
                let _ = fs::write(sidecar_path, bytes);
            }
        }
    }
    all_preserved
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

/// Downloads and installs user-selected font packages from the cloud `won114514/fonts` Release without failing core setup.
pub fn install_selected_fonts(
    install_directory: &Path,
    selected_fonts: &[String],
    route_mode: dock_core::ReleaseRouteMode,
    mut report: impl FnMut(InstallProgress),
) -> Vec<String> {
    let mut normalized_ids = Vec::new();
    for id in selected_fonts {
        let normalized = dock_core::normalize_font_id(id);
        if !normalized.is_empty()
            && !normalized_ids
                .iter()
                .any(|existing: &String| existing == &normalized)
        {
            normalized_ids.push(normalized);
        }
    }
    if normalized_ids.is_empty() {
        return Vec::new();
    }

    report(InstallProgress {
        percent: 5,
        message: "正在从云端获取字体目录…".into(),
    });
    let remote = match dock_platform_windows::font_release::fetch_cloud_font_catalog(route_mode) {
        Ok(remote) => remote,
        Err(error) => {
            return vec![format!(
                "未能获取云端字体目录（{error}）；安装完成后可在设置页面重试下载。"
            )];
        }
    };

    let mut entries = Vec::new();
    let mut warnings = Vec::new();
    for id in &normalized_ids {
        if let Some(entry) = remote.find_entry(id) {
            entries.push(entry);
        } else {
            warnings.push(format!("云端字体目录未找到字体：{id}"));
        }
    }
    if entries.is_empty() {
        return warnings;
    }

    let staging_root = std::env::temp_dir().join(format!(
        "glide-setup-fonts-{}-{}",
        std::process::id(),
        unique_nanos()
    ));
    let target_fonts_root = install_directory.join("assets").join("fonts");
    let total = entries.len();

    for (index, entry) in entries.iter().enumerate() {
        let base_percent = (index * 90 / total) as u8;
        let span_percent = (90 / total).max(1) as u8;
        report(InstallProgress {
            percent: 5 + base_percent,
            message: format!("正在下载字体（{}/{total}）：{}…", index + 1, entry.name),
        });
        let result = dock_platform_windows::font_release::download_and_stage_font(
            &remote.tag,
            remote.source,
            entry,
            &staging_root,
            route_mode,
            None,
            |progress| {
                let pct = progress
                    .received
                    .saturating_mul(100)
                    .checked_div(progress.total)
                    .map_or(0, |p| p.min(100) as u8);
                let scaled =
                    5 + base_percent + (u16::from(pct) * u16::from(span_percent) / 100) as u8;
                let speed = if progress.bytes_per_sec > 0 {
                    format!(
                        " · {}/s",
                        dock_core::format_byte_size(progress.bytes_per_sec)
                    )
                } else {
                    String::new()
                };
                let resume = if progress.resumed {
                    " · 断点续传"
                } else {
                    ""
                };
                report(InstallProgress {
                    percent: scaled.min(98),
                    message: format!(
                        "正在从 {} 下载字体（{}/{total}）：{}（{pct}%{speed}{resume}）",
                        progress.source.label(),
                        index + 1,
                        entry.name
                    ),
                });
            },
        )
        .map_err(|error| error.into_message())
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

fn write_uninstaller(destination: &Path, bytes: &[u8]) -> io::Result<()> {
    if !bytes.starts_with(b"PK\x03\x04") {
        return fs::write(destination, bytes);
    }
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(io::Error::other)?;
    if archive.len() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "安装包内嵌卸载程序格式无效。",
        ));
    }
    let entry = archive.by_index(0).map_err(io::Error::other)?;
    if entry.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "安装包内嵌卸载程序格式无效。",
        ));
    }
    let declared = entry.size();
    let mut file = File::create(destination)?;
    let copied = io::copy(&mut entry.take(declared.saturating_add(1)), &mut file)?;
    if copied != declared {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "安装包内嵌卸载程序大小不一致。",
        ));
    }
    Ok(())
}

fn extract_payload(destination: &Path, report: &mut impl FnMut(InstallProgress)) -> io::Result<()> {
    let mut archive = ZipArchive::new(Cursor::new(payload_bytes())).map_err(io::Error::other)?;
    let total = archive.file_names().count().max(1);
    let mut buffer = vec![0_u8; 64 * 1024];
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

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    #[test]
    fn write_uninstaller_supports_raw_and_zip_payloads() {
        let dir = std::env::temp_dir().join(format!(
            "glide-dock-write-uninstaller-{}-{}",
            std::process::id(),
            unique_nanos()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");

        let raw_path = dir.join("raw.exe");
        write_uninstaller(&raw_path, b"MZ-raw-uninstaller").expect("write raw uninstaller");
        assert_eq!(
            fs::read(&raw_path).expect("read raw"),
            b"MZ-raw-uninstaller"
        );

        let mut buf = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(Cursor::new(&mut buf));
            zip.start_file("glide-uninstall.exe", SimpleFileOptions::default())
                .expect("start zip entry");
            zip.write_all(b"MZ-zipped-uninstaller")
                .expect("write zip entry");
            zip.finish().expect("finish zip");
        }
        let zip_path = dir.join("zip.exe");
        write_uninstaller(&zip_path, &buf).expect("write zipped uninstaller");
        assert_eq!(
            fs::read(&zip_path).expect("read unzipped"),
            b"MZ-zipped-uninstaller"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
