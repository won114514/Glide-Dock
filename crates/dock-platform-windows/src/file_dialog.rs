//! Native Windows file dialogs shared by font import and configuration export.
//!
//! These run in the settings process. A modal dialog on the Dock thread would
//! outlive the 1500 ms `WM_COPYDATA` send timeout and stall its message loop, so
//! the Dock only ever receives the path the user picked.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IBindCtx,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR,
    FOS_OVERWRITEPROMPT, FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog, IFileDialog,
    IFileOpenDialog, IFileSaveDialog, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::core::{PCWSTR, w};

use crate::window::wide;

/// HRESULT the shell returns when the user dismisses a common item dialog.
const ERROR_CANCELLED_HRESULT: i32 = 0x8007_04C7u32 as i32;

/// Opens a native file picker. An empty result means the user cancelled.
pub fn pick_files(
    owner: HWND,
    title_text: &str,
    filters: &[COMDLG_FILTERSPEC],
    multi: bool,
    initial_dir: Option<&Path>,
) -> Result<Vec<PathBuf>, String> {
    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| format!("无法打开系统文件选择对话框：{error}"))?;
    let title = wide(title_text);
    unsafe { dialog.SetTitle(PCWSTR::from_raw(title.as_ptr())) }
        .map_err(|error| format!("设置文件对话框标题失败：{error}"))?;
    unsafe { dialog.SetFileTypes(filters) }
        .map_err(|error| format!("设置文件筛选器失败：{error}"))?;

    let options = unsafe { dialog.GetOptions() }
        .map_err(|error| format!("读取文件对话框选项失败：{error}"))?;
    let mut options = options | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR;
    if multi {
        options |= FOS_ALLOWMULTISELECT;
    }
    unsafe { dialog.SetOptions(options) }
        .map_err(|error| format!("配置文件对话框选项失败：{error}"))?;
    set_initial_folder(&dialog, initial_dir);

    let show_owner = (!owner.0.is_null()).then_some(owner);
    if let Err(error) = unsafe { dialog.Show(show_owner) } {
        if error.code().0 == ERROR_CANCELLED_HRESULT {
            return Ok(Vec::new());
        }
        return Err(format!("文件选择失败：{error}"));
    }

    let results =
        unsafe { dialog.GetResults() }.map_err(|error| format!("读取选中文件列表失败：{error}"))?;
    let count =
        unsafe { results.GetCount() }.map_err(|error| format!("读取选中文件数量失败：{error}"))?;
    let mut picked = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let item = unsafe { results.GetItemAt(idx) }
            .map_err(|error| format!("读取选中文件路径失败：{error}"))?;
        picked.push(item_path(&item)?);
    }
    Ok(picked)
}

/// Opens a native single-file picker. `Ok(None)` means the user cancelled.
pub fn pick_open_path(
    owner: HWND,
    title_text: &str,
    filters: &[COMDLG_FILTERSPEC],
    initial_dir: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    Ok(pick_files(owner, title_text, filters, false, initial_dir)?
        .into_iter()
        .next())
}

/// Opens a native folder picker. `Ok(None)` means the user cancelled.
pub fn pick_folder(
    owner: HWND,
    title_text: &str,
    initial_dir: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| format!("无法打开文件夹选择对话框：{error}"))?;
    let title = wide(title_text);
    unsafe { dialog.SetTitle(PCWSTR::from_raw(title.as_ptr())) }
        .map_err(|error| format!("设置文件夹对话框标题失败：{error}"))?;
    let options = unsafe { dialog.GetOptions() }
        .map_err(|error| format!("读取文件夹对话框选项失败：{error}"))?;
    unsafe {
        dialog.SetOptions(
            options | FOS_PICKFOLDERS | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR,
        )
    }
    .map_err(|error| format!("配置文件夹对话框选项失败：{error}"))?;
    set_initial_folder(&dialog, initial_dir);

    let show_owner = (!owner.0.is_null()).then_some(owner);
    if let Err(error) = unsafe { dialog.Show(show_owner) } {
        if error.code().0 == ERROR_CANCELLED_HRESULT {
            return Ok(None);
        }
        return Err(format!("文件夹选择失败：{error}"));
    }
    let item =
        unsafe { dialog.GetResult() }.map_err(|error| format!("读取选中文件夹失败：{error}"))?;
    Ok(Some(item_path(&item)?))
}

/// Opens a native picker for custom icon images or executable/library containers.
pub fn pick_custom_icon_file(
    owner: HWND,
    initial_dir: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    let filters = [COMDLG_FILTERSPEC {
        pszName: w!("图标与图片 (*.png; *.ico; *.webp; *.jpg; *.jpeg; *.bmp; *.exe; *.dll)"),
        pszSpec: w!("*.png;*.ico;*.webp;*.jpg;*.jpeg;*.bmp;*.exe;*.dll"),
    }];
    pick_open_path(owner, "选择自定义图标", &filters, initial_dir)
}

/// Opens a native picker for an icon pack `.zip` archive.
pub fn pick_icon_pack_zip(
    owner: HWND,
    initial_dir: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    let filters = [COMDLG_FILTERSPEC {
        pszName: w!("图标包压缩包 (*.zip)"),
        pszSpec: w!("*.zip"),
    }];
    pick_open_path(owner, "导入图标包（ZIP）", &filters, initial_dir)
}

/// Opens a native save dialog, prompting before an overwrite.
///
/// `Ok(None)` means the user cancelled.
pub fn pick_save_path(
    owner: HWND,
    title_text: &str,
    default_name: &str,
    filters: &[COMDLG_FILTERSPEC],
    initial_dir: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    let dialog: IFileSaveDialog =
        unsafe { CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| format!("无法打开系统保存对话框：{error}"))?;
    let title = wide(title_text);
    unsafe { dialog.SetTitle(PCWSTR::from_raw(title.as_ptr())) }
        .map_err(|error| format!("设置保存对话框标题失败：{error}"))?;
    unsafe { dialog.SetFileTypes(filters) }
        .map_err(|error| format!("设置文件筛选器失败：{error}"))?;

    let options = unsafe { dialog.GetOptions() }
        .map_err(|error| format!("读取保存对话框选项失败：{error}"))?;
    // No FOS_FILEMUSTEXIST: the target is meant to be created.
    unsafe {
        dialog.SetOptions(options | FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR)
    }
    .map_err(|error| format!("配置保存对话框选项失败：{error}"))?;

    let name = wide(default_name);
    unsafe { dialog.SetFileName(PCWSTR::from_raw(name.as_ptr())) }
        .map_err(|error| format!("设置默认文件名失败：{error}"))?;
    unsafe { dialog.SetDefaultExtension(w!("json")) }
        .map_err(|error| format!("设置默认扩展名失败：{error}"))?;
    set_initial_folder(&dialog, initial_dir);

    let show_owner = (!owner.0.is_null()).then_some(owner);
    if let Err(error) = unsafe { dialog.Show(show_owner) } {
        if error.code().0 == ERROR_CANCELLED_HRESULT {
            return Ok(None);
        }
        return Err(format!("保存对话框失败：{error}"));
    }
    let item =
        unsafe { dialog.GetResult() }.map_err(|error| format!("读取保存路径失败：{error}"))?;
    Ok(Some(item_path(&item)?))
}

/// Points a dialog at `dir`. A folder the shell cannot parse is simply skipped.
fn set_initial_folder(dialog: &IFileDialog, dir: Option<&Path>) {
    let Some(dir) = dir else {
        return;
    };
    let wide_dir = wide(&dir.to_string_lossy());
    let Ok(item) = (unsafe {
        SHCreateItemFromParsingName::<_, _, IShellItem>(
            PCWSTR::from_raw(wide_dir.as_ptr()),
            None::<&IBindCtx>,
        )
    }) else {
        return;
    };
    unsafe {
        let _ = dialog.SetDefaultFolder(&item);
    }
}

fn item_path(item: &IShellItem) -> Result<PathBuf, String> {
    let raw = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }
        .map_err(|error| format!("解析文件路径失败：{error}"))?;
    let text = unsafe { raw.to_string() }.unwrap_or_default();
    unsafe {
        CoTaskMemFree(Some(raw.0.cast::<c_void>().cast_const()));
    }
    if text.is_empty() {
        return Err("文件路径为空".to_string());
    }
    Ok(PathBuf::from(text))
}
