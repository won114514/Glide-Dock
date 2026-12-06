//! Uninstall registry inspection, transactional snapshot/rollback, and updates.

use std::io;
use std::path::{Path, PathBuf};

use dock_platform_windows::registry::Key;
#[cfg(not(glide_uninstaller))]
use dock_platform_windows::registry::Value;
#[cfg(all(test, not(glide_uninstaller)))]
use windows::Win32::System::Registry::REG_SAM_FLAGS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE,
};

use super::validation::equal_path;
use super::{InstallRecord, InstallScope, LEGACY_UNINSTALL_KEY, UNINSTALL_KEY};
#[cfg(not(glide_uninstaller))]
use super::{PRODUCT, UNINSTALL_EXE};

#[cfg(not(all(test, not(glide_uninstaller))))]
pub(super) type RegRoot = HKEY;
#[cfg(not(all(test, not(glide_uninstaller))))]
pub(super) type RegKey = Key;
#[cfg(all(not(all(test, not(glide_uninstaller))), not(glide_uninstaller)))]
pub(super) type RegValue = Value;

#[cfg(all(test, not(glide_uninstaller)))]
#[derive(Clone, Copy)]
pub(super) enum RegRoot {
    Real(HKEY),
    Virtual(InstallScope),
}

#[cfg(all(test, not(glide_uninstaller)))]
#[derive(Clone)]
pub(super) enum RegValue {
    Real(Value),
    Text(String),
    Dword(u32),
}

#[cfg(all(test, not(glide_uninstaller)))]
pub(super) enum RegKey {
    Real(Key),
    Virtual { scope: InstallScope, path: String },
}

#[cfg(all(test, not(glide_uninstaller)))]
impl RegKey {
    pub(super) fn open(
        root: RegRoot,
        path: &str,
        access: REG_SAM_FLAGS,
    ) -> io::Result<Option<Self>> {
        match root {
            RegRoot::Real(hkey) => Key::open(hkey, path, access).map(|opt| opt.map(Self::Real)),
            RegRoot::Virtual(scope) => {
                if super::flow_tests::reg_exists(scope, path) {
                    Ok(Some(Self::Virtual {
                        scope,
                        path: path.to_owned(),
                    }))
                } else {
                    Ok(None)
                }
            }
        }
    }

    pub(super) fn create(root: RegRoot, path: &str) -> io::Result<Self> {
        match root {
            RegRoot::Real(hkey) => Key::create(hkey, path).map(Self::Real),
            RegRoot::Virtual(scope) => {
                super::flow_tests::reg_create(scope, path);
                Ok(Self::Virtual {
                    scope,
                    path: path.to_owned(),
                })
            }
        }
    }

    pub(super) fn delete(root: RegRoot, path: &str) -> io::Result<()> {
        match root {
            RegRoot::Real(hkey) => Key::delete(hkey, path),
            RegRoot::Virtual(scope) => super::flow_tests::reg_delete(scope, path),
        }
    }

    pub(super) fn read(&self, name: &str) -> io::Result<Option<RegValue>> {
        match self {
            Self::Real(key) => key.read(name).map(|opt| opt.map(RegValue::Real)),
            Self::Virtual { scope, path } => Ok(super::flow_tests::reg_read(*scope, path, name)),
        }
    }

    pub(super) fn text(&self, name: &str) -> io::Result<Option<String>> {
        match self {
            Self::Real(key) => key.text(name),
            Self::Virtual { scope, path } => {
                Ok(match super::flow_tests::reg_read(*scope, path, name) {
                    Some(RegValue::Text(value)) => Some(value),
                    _ => None,
                })
            }
        }
    }

    pub(super) fn dword(&self, name: &str) -> io::Result<Option<u32>> {
        match self {
            Self::Real(key) => key.dword(name),
            Self::Virtual { scope, path } => {
                Ok(match super::flow_tests::reg_read(*scope, path, name) {
                    Some(RegValue::Dword(value)) => Some(value),
                    _ => None,
                })
            }
        }
    }

    pub(super) fn set_text(&self, name: &str, text: &str) -> io::Result<()> {
        match self {
            Self::Real(key) => key.set_text(name, text),
            Self::Virtual { scope, path } => {
                super::flow_tests::reg_write(*scope, path, name, RegValue::Text(text.to_owned()));
                Ok(())
            }
        }
    }

    pub(super) fn set_dword(&self, name: &str, number: u32) -> io::Result<()> {
        match self {
            Self::Real(key) => key.set_dword(name, number),
            Self::Virtual { scope, path } => {
                super::flow_tests::reg_write(*scope, path, name, RegValue::Dword(number));
                Ok(())
            }
        }
    }

    pub(super) fn write(&self, name: &str, value: &RegValue) -> io::Result<()> {
        match (self, value) {
            (Self::Real(key), RegValue::Real(inner)) => key.write(name, inner),
            (Self::Virtual { scope, path }, _) => {
                super::flow_tests::reg_write(*scope, path, name, value.clone());
                Ok(())
            }
            (Self::Real(_), _) => unreachable!("real registry key cannot hold virtual value"),
        }
    }

    pub(super) fn remove(&self, name: &str) -> io::Result<()> {
        match self {
            Self::Real(key) => key.remove(name),
            Self::Virtual { scope, path } => {
                super::flow_tests::reg_remove(*scope, path, name);
                Ok(())
            }
        }
    }
}

#[cfg(not(glide_uninstaller))]
pub(super) type RegistrySnapshot = Vec<(&'static str, Option<RegValue>)>;

/// Finds the registered installation, preferring a machine-wide registration.
pub fn find_install() -> Option<InstallRecord> {
    registered_install(InstallScope::AllUsers)
        .or_else(|| registered_install(InstallScope::CurrentUser))
}

pub(super) fn registered_install(scope: InstallScope) -> Option<InstallRecord> {
    read_install(scope, UNINSTALL_KEY).or_else(|| read_install(scope, LEGACY_UNINSTALL_KEY))
}

pub(super) fn registry_root(scope: InstallScope) -> RegRoot {
    #[cfg(all(test, not(glide_uninstaller)))]
    if super::flow_tests::sandbox_active() {
        return RegRoot::Virtual(scope);
    }
    let hkey = match scope {
        InstallScope::CurrentUser => HKEY_CURRENT_USER,
        InstallScope::AllUsers => HKEY_LOCAL_MACHINE,
    };
    #[cfg(all(test, not(glide_uninstaller)))]
    {
        RegRoot::Real(hkey)
    }
    #[cfg(not(all(test, not(glide_uninstaller))))]
    {
        hkey
    }
}

#[cfg(not(glide_uninstaller))]
pub(super) fn snapshot_registration(root: RegRoot) -> io::Result<Option<RegistrySnapshot>> {
    let Some(key) = RegKey::open(root, UNINSTALL_KEY, KEY_QUERY_VALUE)? else {
        return Ok(None);
    };
    let mut values = Vec::new();
    for name in [
        "DisplayName",
        "DisplayVersion",
        "Publisher",
        "InstallLocation",
        "DisplayIcon",
        "UninstallString",
        "QuietUninstallString",
        "OwnerSid",
        "InstallScope",
        "NoModify",
        "NoRepair",
    ] {
        values.push((name, key.read(name)?));
    }
    Ok(Some(values))
}

#[cfg(not(glide_uninstaller))]
pub(super) fn restore_registration(root: RegRoot, before: Option<&RegistrySnapshot>) {
    let Ok(key) = RegKey::create(root, UNINSTALL_KEY) else {
        return;
    };
    if let Some(before) = before {
        for (name, value) in before {
            if let Some(value) = value {
                let _ = key.write(name, value);
            } else {
                let _ = key.remove(name);
            }
        }
    } else {
        drop(key);
        let _ = RegKey::delete(root, UNINSTALL_KEY);
    }
}

#[cfg(not(glide_uninstaller))]
pub(super) fn write_registration(directory: &Path, scope: InstallScope) -> io::Result<()> {
    let root = registry_root(scope);
    let key = RegKey::create(root, UNINSTALL_KEY)?;
    let exe = directory.join("glide-dock.exe");
    let setup = directory.join(UNINSTALL_EXE);
    key.set_text("DisplayName", PRODUCT)?;
    key.set_text("DisplayVersion", env!("CARGO_PKG_VERSION"))?;
    key.set_text("Publisher", "Glide-Dock contributors")?;
    key.set_text("InstallLocation", &directory.to_string_lossy())?;
    key.set_text("DisplayIcon", &exe.to_string_lossy())?;
    key.set_text(
        "UninstallString",
        &format!("\"{}\" --uninstall", setup.display()),
    )?;
    key.set_text(
        "QuietUninstallString",
        &format!("\"{}\" --uninstall", setup.display()),
    )?;
    key.set_text("InstallScope", scope.id())?;
    key.set_dword("NoModify", 1)?;
    key.set_dword("NoRepair", 1)
}

fn read_install(scope: InstallScope, key_path: &str) -> Option<InstallRecord> {
    let key = RegKey::open(registry_root(scope), key_path, KEY_QUERY_VALUE).ok()??;
    let path = key.text("InstallLocation").ok()??;
    let directory = PathBuf::from(path);
    // A failed cleanup may already have removed the main executable. The registry
    // remains authoritative until uninstall finishes, so these installs can resume.
    Some(InstallRecord {
        scope,
        version: key.text("DisplayVersion").ok().flatten(),
        install_directory: directory,
    })
}

pub(super) fn registration_matches(
    scope: InstallScope,
    key_path: &str,
    directory: &Path,
) -> io::Result<bool> {
    let Some(key) = RegKey::open(registry_root(scope), key_path, KEY_QUERY_VALUE)? else {
        return Ok(false);
    };
    let Some(path) = key.text("InstallLocation")? else {
        return Ok(false);
    };
    Ok(equal_path(Path::new(&path), directory))
}
