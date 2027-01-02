//! Native integration shared by all six GPUI windows.
use dock_core::{ConfigExportKind, settings_ipc::SettingsCommand as Command};
use dock_platform_windows as win;
pub use dock_ui::chrome::{Chrome, hwnd};
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::core::w;

#[derive(Clone, Copy)]
pub enum Picker {
    Export(ConfigExportKind),
    Import,
    Fonts,
    PackZip,
    PackFolder,
    Icon(u32),
}
impl Picker {
    pub fn choose(self, owner: HWND, dir: &str) -> Result<Option<Command>, String> {
        let initial = (!dir.is_empty()).then(|| PathBuf::from(dir));
        let string = |p: PathBuf| p.to_string_lossy().into_owned();
        Ok(match self {
            Self::Export(scope) => {
                let (name, title) = match scope {
                    ConfigExportKind::Full => {
                        ("glide-dock-full.json", "导出完整配置（含 Dock 应用）")
                    }
                    ConfigExportKind::Settings => ("glide-dock-settings.json", "导出设置"),
                };
                let filters = [COMDLG_FILTERSPEC {
                    pszName: w!("Glide-Dock 配置 (*.json)"),
                    pszSpec: w!("*.json"),
                }];
                win::pick_save_path(owner, title, name, &filters, initial.as_deref())?.map(|p| {
                    Command::ExportConfig {
                        path: string(p),
                        scope,
                    }
                })
            }
            Self::Import => {
                let filters = [COMDLG_FILTERSPEC {
                    pszName: w!("配置文件 (*.json; *.bak)"),
                    pszSpec: w!("*.json;*.bak"),
                }];
                win::pick_open_path(owner, "导入配置", &filters, initial.as_deref())?
                    .map(|p| Command::ImportConfig { path: string(p) })
            }
            Self::Fonts => {
                let paths = win::pick_local_font_files(owner)?;
                (!paths.is_empty())
                    .then(|| Command::ImportLocalFonts(paths.into_iter().map(string).collect()))
            }
            Self::PackZip => {
                win::pick_icon_pack_zip(owner, None)?.map(|p| Command::ImportIconPackZip(string(p)))
            }
            Self::PackFolder => win::pick_folder(owner, "导入图标包文件夹", None)?
                .map(|p| Command::ImportIconPackFolder(string(p))),
            Self::Icon(item_id) => {
                win::pick_custom_icon_file(owner, None)?.map(|p| Command::SetItemCustomIcon {
                    item_id,
                    source_path: string(p),
                })
            }
        })
    }
}
/// Bind packaged settings windows to the primary `GlideDock` AUMID before any
/// HWND is created so the taskbar resolves the unplated `Square44x44Logo`
/// without needing a separate `AppListEntry="none"` manifest entry.
pub fn bind_packaged_aumid() {
    use windows::ApplicationModel::Package;
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    use windows::core::HSTRING;

    let Ok(package) = Package::Current() else {
        return;
    };
    let Ok(id) = package.Id() else {
        return;
    };
    let Ok(family) = id.FamilyName() else {
        return;
    };
    let aumid = HSTRING::from(format!("{family}!GlideDock"));
    // SAFETY: `aumid` is a valid null-terminated HSTRING kept alive across the call.
    unsafe {
        let _ = SetCurrentProcessExplicitAppUserModelID(&aumid);
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    /// Windows paints an icon whose transparent area was lost on an opaque tile, so
    /// every size a legacy extractor may request has to stay an uncompressed 32bpp
    /// BMP frame. PNG frames are only reliable for the 256px entry.
    #[test]
    fn shipped_icon_keeps_bmp_frames_for_legacy_consumers() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../assets/brand/03-Windows-ICO/Glide-Dock-FullColor.ico");
        let bytes = std::fs::read(path).expect("the brand icon must ship in the repository");
        assert_eq!(
            &bytes[2..4],
            &[1, 0],
            "the file must be an icon, not a cursor"
        );
        let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
        assert_eq!(count, 10, "the icon carries one frame per brand size");
        for index in 0..count {
            let entry = 6 + index * 16;
            let size = match bytes[entry] {
                0 => 256,
                other => usize::from(other),
            };
            let offset =
                u32::from_le_bytes(bytes[entry + 12..entry + 16].try_into().unwrap()) as usize;
            let is_png = bytes[offset..offset + 4] == [0x89, b'P', b'N', b'G'];
            if size <= 64 {
                assert!(
                    !is_png,
                    "{size}px frame must be BMP so alpha survives extraction"
                );
                let height = i32::from_le_bytes(bytes[offset + 8..offset + 12].try_into().unwrap());
                assert_eq!(
                    height,
                    size as i32 * 2,
                    "{size}px frame is missing its AND mask"
                );
                let bits = u16::from_le_bytes(bytes[offset + 14..offset + 16].try_into().unwrap());
                assert_eq!(bits, 32, "{size}px frame must carry an alpha channel");
            } else {
                assert!(
                    is_png,
                    "{size}px frame should stay PNG to keep the payload small"
                );
            }
        }
    }

    /// A failed load is what left every Glide-Dock window without a taskbar icon.
    #[test]
    fn window_icon_loads_from_the_embedded_resource() {
        for size in [16, 24, 32, 48] {
            assert!(
                dock_platform_windows::icons::load_icon_resource(size, size).is_some(),
                "resource id 1 should provide a {size}px icon"
            );
        }
    }
}
