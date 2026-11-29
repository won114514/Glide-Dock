//! Discovery and validation of `assets/fonts/catalog.json` font packages.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

use dock_core::{BUILTIN_FONT_CATALOG_JSON, FontCatalogEntry, normalize_font_id};

/// Parses the embedded `assets/fonts/catalog.json` into normalized entries marked uninstalled.
#[must_use]
pub fn builtin_font_catalog() -> Vec<FontCatalogEntry> {
    let mut entries: Vec<FontCatalogEntry> =
        serde_json::from_str(BUILTIN_FONT_CATALOG_JSON).unwrap_or_default();
    for entry in &mut entries {
        entry.id = normalize_font_id(&entry.id);
        entry.installed = false;
        entry.total_bytes = 0;
    }
    entries
}

/// Locates the `assets/fonts` directory next to the executable or in the repository root.
#[must_use]
pub fn fonts_root() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let installed = dir.join("assets").join("fonts");
        if installed.join("catalog.json").is_file() || installed.is_dir() {
            return Some(installed);
        }
    }
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
    if workspace.is_dir() {
        return Some(workspace);
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("assets").join("fonts")))
}

/// Checks whether the caller can create and delete files under `root` without UAC.
#[must_use]
pub fn fonts_dir_writable(root: &Path) -> bool {
    let probe_dir = if root.is_dir() {
        root.to_path_buf()
    } else {
        let Some(existing) = root.ancestors().find(|ancestor| ancestor.is_dir()) else {
            return false;
        };
        existing.to_path_buf()
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let probe = probe_dir.join(format!(".glide-write-probe-{}-{nanos}", std::process::id()));
    let created = OpenOptions::new().write(true).create_new(true).open(&probe);
    if let Ok(file) = created {
        drop(file);
        let _ = std::fs::remove_file(&probe);
        true
    } else {
        false
    }
}

/// Loads `assets/fonts/catalog.json` (or embedded fallback) and marks which fonts exist on disk.
#[must_use]
pub fn load_font_catalog() -> Vec<FontCatalogEntry> {
    match fonts_root() {
        Some(root) => load_font_catalog_from(&root),
        None => builtin_font_catalog(),
    }
}

/// Loads and validates a font catalog from an explicit `assets/fonts` directory.
#[must_use]
pub fn load_font_catalog_from(root: &Path) -> Vec<FontCatalogEntry> {
    let mut entries = std::fs::read(root.join("catalog.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<FontCatalogEntry>>(&bytes).ok())
        .unwrap_or_else(builtin_font_catalog);

    for entry in &mut entries {
        entry.id = normalize_font_id(&entry.id);
        let dir = root.join(&entry.dir);
        if !dir.is_dir() {
            entry.installed = false;
            entry.total_bytes = 0;
            continue;
        }
        let mut total_bytes = 0u64;
        let mut existing_files = Vec::new();
        for file in &entry.files {
            let full = dir.join(file);
            if let Ok(meta) = std::fs::metadata(&full)
                && meta.is_file()
            {
                total_bytes = total_bytes.saturating_add(meta.len());
                existing_files.push(file.clone());
            }
        }
        if existing_files.is_empty() {
            entry.installed = false;
            entry.total_bytes = 0;
        } else {
            entry.installed = true;
            entry.files = existing_files;
            entry.total_bytes = total_bytes;
        }
    }
    entries
}

/// Resolves all existing `.ttf` / `.otf` file paths for a catalog entry.
#[must_use]
pub fn resolve_font_files(entry: &FontCatalogEntry) -> Vec<PathBuf> {
    let Some(root) = fonts_root() else {
        return Vec::new();
    };
    resolve_font_files_from(&root, entry)
}

/// Resolves font file paths for `entry` relative to `root`.
#[must_use]
pub fn resolve_font_files_from(root: &Path, entry: &FontCatalogEntry) -> Vec<PathBuf> {
    let dir = root.join(&entry.dir);
    entry
        .files
        .iter()
        .map(|name| dir.join(name))
        .filter(|path| path.is_file())
        .collect()
}

/// Looks up an installed catalog entry by normalized ID.
#[must_use]
pub fn find_font_by_id<'a>(
    catalog: &'a [FontCatalogEntry],
    id: &str,
) -> Option<&'a FontCatalogEntry> {
    find_catalog_entry(catalog, id).filter(|entry| entry.installed)
}

/// Looks up any catalog entry by normalized ID regardless of local installation status.
#[must_use]
pub fn find_catalog_entry<'a>(
    catalog: &'a [FontCatalogEntry],
    id: &str,
) -> Option<&'a FontCatalogEntry> {
    let normalized = normalize_font_id(id);
    catalog.iter().find(|entry| entry.id == normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_repository_font_catalog_with_valid_files() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
        let catalog = load_font_catalog_from(&root);
        assert!(catalog.len() >= 19, "expected all 19 organized fonts");
        let noto = find_font_by_id(&catalog, "noto-sans-sc").expect("noto-sans-sc present");
        assert_eq!(noto.family, "Noto Sans SC");
        assert!(noto.total_bytes > 10_000_000);
        assert!(resolve_font_files_from(&root, noto)[0].is_file());

        let dm = find_font_by_id(&catalog, "dm-sans").expect("dm-sans present");
        assert_eq!(dm.family, "DeepMind Sans");
        assert!(dm.bundled);
    }
}
