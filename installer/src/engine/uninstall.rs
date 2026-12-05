//! Installation removal, lock retry handling, and optional user data deletion.

use std::fs;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_RoamingAppData};

use super::registry::{RegKey, registration_matches, registry_root};
use super::shortcuts::{known_folder, remove_shortcuts};
use super::validation::{invalid_directory, local_path, verify_uninstall_target};
use super::{
    InstallProgress, InstallRecord, InstallScope, LEGACY_UNINSTALL_KEY, PRODUCT, UNINSTALL_KEY,
    operation_lock, remove_install_tree, request_dock_shutdown,
};

/// Removes a registered install tree and its machine/user shortcuts. It never touches user settings.
pub fn uninstall(
    record: &InstallRecord,
    mut report: impl FnMut(InstallProgress),
) -> io::Result<Vec<String>> {
    let _operation = operation_lock()?;
    if record.scope == InstallScope::AllUsers && !dock_platform_windows::is_elevated() {
        return Err(io::Error::other("全用户卸载需要管理员权限。"));
    }
    report(InstallProgress {
        percent: 8,
        message: "正在验证卸载信息…".into(),
    });
    let directory = verify_uninstall_target(record)?;
    let root = registry_root(record.scope);
    let mut matching_keys = Vec::new();
    for key in [UNINSTALL_KEY, LEGACY_UNINSTALL_KEY] {
        if registration_matches(record.scope, key, &directory)? {
            matching_keys.push(key);
        }
    }
    report(InstallProgress {
        percent: 24,
        message: "正在关闭 Glide-Dock…".into(),
    });
    request_dock_shutdown(&directory)?;
    let parent = directory.parent().ok_or_else(invalid_directory)?;
    report(InstallProgress {
        percent: 52,
        message: "正在移除程序文件…".into(),
    });
    let mut warnings = remove_uninstall_tree(&directory, parent)?;
    report(InstallProgress {
        percent: 78,
        message: "正在移除快捷方式…".into(),
    });
    if let Err(error) = remove_shortcuts(record.scope) {
        warnings.push(format!("程序已卸载，但部分快捷方式未能清理：{error}"));
    }
    report(InstallProgress {
        percent: 92,
        message: "正在清理卸载记录…".into(),
    });
    for key in matching_keys {
        if let Err(error) = RegKey::delete(root, key) {
            warnings.push(format!("程序已卸载，但卸载记录未能清理：{error}"));
        }
    }
    Ok(warnings)
}

fn remaining_install_files(directory: &Path) -> io::Result<bool> {
    let metadata = match fs::symlink_metadata(directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Ok(true);
    }
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        // Do not follow junctions or symlinks while classifying a failed removal.
        if !kind.is_dir()
            || fs::symlink_metadata(entry.path())?.file_attributes()
                & FILE_ATTRIBUTE_REPARSE_POINT.0
                != 0
            || remaining_install_files(&entry.path())?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn remove_uninstall_tree(directory: &Path, parent: &Path) -> io::Result<Vec<String>> {
    for attempt in 0..10 {
        match remove_install_tree(directory, parent) {
            Ok(()) => return Ok(Vec::new()),
            Err(error) => {
                if matches!(remaining_install_files(directory), Ok(false)) {
                    return Ok(vec![format!(
                        "程序文件已移除，但空目录暂时无法删除：{}。关闭占用该目录的窗口后可手动删除。{error}",
                        directory.display()
                    )]);
                }
                if attempt == 9 || !matches!(error.raw_os_error(), Some(5 | 32 | 33 | 145)) {
                    return Err(io::Error::other(format!(
                        "仍有程序文件未能移除，卸载尚未完成：{}。已保留卸载记录，关闭占用程序后可直接重试。{error}",
                        directory.display()
                    )));
                }
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
        }
    }
    unreachable!()
}

pub fn user_data_directories() -> io::Result<[PathBuf; 2]> {
    Ok([
        known_folder(&FOLDERID_RoamingAppData)?.join(PRODUCT),
        known_folder(&FOLDERID_LocalAppData)?.join(PRODUCT),
    ])
}

pub fn remove_user_data() -> io::Result<()> {
    for directory in user_data_directories()? {
        if !directory.exists() {
            continue;
        }
        let path = local_path(&directory)?;
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(io::Error::other("个人数据目录已被重定向，拒绝自动删除。"));
        }
        fs::remove_dir_all(path)?;
    }
    Ok(())
}
