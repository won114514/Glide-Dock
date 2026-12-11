//! Path safety, free-space capacity, and install/uninstall target validation.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf, Prefix};

use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
#[cfg(not(glide_uninstaller))]
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_RoamingAppData, FOLDERID_Windows};
#[cfg(not(glide_uninstaller))]
use windows::core::PCWSTR;

use super::registry::registered_install;
use super::shortcuts::known_folder;
#[cfg(not(glide_uninstaller))]
use super::{InstallOptions, MINIMUM_FREE_SPACE, find_install, inspect_payload, wide_path};
use super::{InstallRecord, PRODUCT};

/// Rejects root/system locations and non-empty directories for a new install.
pub(super) fn validate_install_directory(directory: &Path, update: bool) -> io::Result<PathBuf> {
    let full = local_path(directory)?;
    for folder in [
        FOLDERID_Windows,
        FOLDERID_RoamingAppData,
        FOLDERID_LocalAppData,
    ] {
        let protected = known_folder(&folder)?;
        let protected = if folder == FOLDERID_Windows {
            protected
        } else {
            protected.join(PRODUCT)
        };
        if is_at_or_below(&full, &protected) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "请选择没有程序或个人数据的独立文件夹。",
            ));
        }
    }
    existing_ancestor(&full)?;
    if full.exists() && !update && fs::read_dir(&full)?.next().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "新安装只能使用空文件夹。",
        ));
    }
    Ok(full)
}

pub(super) fn local_path(directory: &Path) -> io::Result<PathBuf> {
    let mut parts = directory.components();
    if let (Some(Component::Prefix(prefix)), Some(Component::RootDir)) =
        (parts.next(), parts.next())
        && let Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) = prefix.kind()
    {
        let mut result = PathBuf::from(format!("{}:\\", char::from(drive)));
        for part in parts {
            if let Component::Normal(name) = part
                && safe_component(name)
            {
                result.push(name);
            } else {
                return Err(invalid_directory());
            }
        }
        if result.file_name().is_some() {
            return Ok(result);
        }
    }
    Err(invalid_directory())
}

#[cfg(not(glide_uninstaller))]
pub(super) fn payload_path<R: io::Read>(
    entry: &zip::read::ZipFile<'_, R>,
) -> zip::result::ZipResult<PathBuf> {
    let path = entry
        .enclosed_name()
        .ok_or(zip::result::ZipError::InvalidArchive(
            "unsafe payload path".into(),
        ))?;
    if path.components().any(|part| match part {
        Component::Normal(name) => !safe_component(name),
        Component::CurDir => false,
        _ => true,
    }) {
        return Err(zip::result::ZipError::InvalidArchive(
            "unsafe payload path component".into(),
        ));
    }
    Ok(path.to_path_buf())
}

pub(super) fn invalid_directory() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "请选择本机磁盘上的文件夹，不能使用磁盘根目录或相对路径。",
    )
}

pub(super) fn safe_component(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    let base = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !name.ends_with([' ', '.'])
        && !name
            .chars()
            .any(|c| c.is_control() || "<>:\"|?*".contains(c))
        && !matches!(
            base.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !["COM", "LPT"].iter().any(|prefix| {
            base.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        })
}

pub(super) fn equal_path(left: &Path, right: &Path) -> bool {
    left.to_string_lossy().to_lowercase() == right.to_string_lossy().to_lowercase()
}

pub(super) fn is_at_or_below(path: &Path, root: &Path) -> bool {
    path.ancestors()
        .any(|candidate| equal_path(candidate, root))
}

/// Walks all ancestors, including existing junctions above a non-existent target.
pub(super) fn existing_ancestor(path: &Path) -> io::Result<&Path> {
    let mut nearest = None;
    for candidate in path.ancestors() {
        match fs::symlink_metadata(candidate) {
            Ok(metadata)
                if metadata.is_dir()
                    && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 =>
            {
                nearest.get_or_insert(candidate);
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "安装位置不能是文件、符号链接或重定向目录。",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
    }
    nearest.ok_or_else(invalid_directory)
}

/// Verifies the selected volume has room for the extracted application and rollback copy.
#[cfg(not(glide_uninstaller))]
pub fn validate_capacity(directory: &Path) -> io::Result<String> {
    let payload = inspect_payload().map_err(io::Error::other)?;
    let required = payload
        .uncompressed_bytes
        .saturating_add(128 * 1024 * 1024)
        .max(MINIMUM_FREE_SPACE);
    let probe = existing_ancestor(directory)?;
    let wide = wide_path(probe);
    let mut available = 0u64;
    unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut available), None, None) }?;
    if available < required {
        return Err(io::Error::other(format!(
            "磁盘空间不足：可用 {:.1} MiB，建议至少 {:.1} MiB。",
            available as f64 / 1_048_576.0,
            required as f64 / 1_048_576.0
        )));
    }
    Ok(format!(
        "可用 {:.1} GiB，安装需要至少 {} MiB。",
        available as f64 / 1_073_741_824.0,
        required.div_ceil(1_048_576)
    ))
}

#[cfg(not(glide_uninstaller))]
pub(super) fn verify_registered(record: &InstallRecord) -> io::Result<PathBuf> {
    let directory = validate_install_directory(&record.install_directory, true)?;
    let matched = registered_install(record.scope)
        .is_some_and(|found| equal_path(&directory, &found.install_directory));
    if !matched {
        return Err(io::Error::other("安装记录已变更。请关闭向导后重试。"));
    }
    Ok(directory)
}

pub fn verify_uninstall_target(record: &InstallRecord) -> io::Result<PathBuf> {
    let directory = validate_install_directory(&record.install_directory, true)?;
    if let Some(found) = registered_install(record.scope) {
        if equal_path(&directory, &found.install_directory) {
            return Ok(directory);
        }
    } else if !directory.try_exists()? {
        // A repeat request after successful cleanup is already complete. Never
        // accept an unregistered directory that could now contain unrelated files.
        return Ok(directory);
    }
    Err(io::Error::other("安装记录已变更。请关闭向导后重试。"))
}

#[cfg(not(glide_uninstaller))]
pub fn resolve_install_target(options: &InstallOptions) -> io::Result<PathBuf> {
    if options.update {
        return verify_registered(&InstallRecord {
            scope: options.scope,
            version: None,
            install_directory: options.install_directory.clone(),
        });
    }
    if find_install().is_some() {
        return Err(io::Error::other(
            "已找到现有安装。请重新打开向导更新该版本。",
        ));
    }
    validate_install_directory(&options.install_directory, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unique_nanos;

    #[test]
    fn new_install_refuses_nonempty_directory() {
        let root =
            crate::test_data_dir().join(format!("glide-installer-validation-{}", unique_nanos()));
        fs::create_dir_all(&root).expect("create test directory");
        fs::write(root.join("keep.txt"), "user data").expect("create sentinel");
        let result = validate_install_directory(&root, false);
        assert_eq!(
            result.expect_err("must refuse non-empty directory").kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            fs::read_to_string(root.join("keep.txt")).expect("sentinel remains"),
            "user data"
        );
        fs::remove_dir_all(root).expect("clean test directory");
    }

    #[test]
    fn paths_outside_a_directory_are_rejected() {
        assert!(!is_at_or_below(
            Path::new(r"D:\Apps\Glide-Dock-other"),
            Path::new(r"D:\Apps\Glide-Dock")
        ));
        assert!(is_at_or_below(
            Path::new(r"D:\Apps\Glide-Dock\assets"),
            Path::new(r"D:\Apps\Glide-Dock")
        ));
    }
}
