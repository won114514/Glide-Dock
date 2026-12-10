//! Read-only local Windows device, OS, GPU, and display inventory for diagnostics.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE};
use windows::Win32::System::SystemInformation::{
    ComputerNamePhysicalDnsHostname, GetComputerNameExW, GetSystemFirmwareTable, GetSystemInfo,
    GlobalMemoryStatusEx, MEMORYSTATUSEX, RSMB, SYSTEM_INFO,
};
use windows::core::{BOOL, PWSTR};

use crate::monitor::metrics_for_window;
use crate::registry::Key;
use crate::system::windows_build;

/// Snapshot of a single attached display monitor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplaySnapshot {
    /// Physical pixel width.
    pub width: u32,
    /// Physical pixel height.
    pub height: u32,
    /// Effective DPI scale factor (e.g. `1.5` for 150%).
    pub dpi_scale: f32,
    /// Nominal refresh rate in hertz.
    pub refresh_hz: u32,
    /// `true` when this monitor is the Windows primary display.
    pub is_primary: bool,
}

/// Local device and display snapshot used by the diagnostics page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceProfile {
    /// Local host / computer name.
    pub device_name: String,
    /// System manufacturer from SMBIOS/BIOS.
    pub manufacturer: String,
    /// System model / product name from SMBIOS/BIOS.
    pub device_model: String,
    /// Baseboard manufacturer & product summary.
    pub board_model: String,
    /// OS family name (e.g. `"Windows 11 Pro"`).
    pub os_name: String,
    /// Formatted OS version string (e.g. `"Windows 11 24H2 (Build 26100.2605)"`).
    pub os_version: String,
    /// CPU architecture (e.g. `"x86_64"`).
    pub arch: String,
    /// CPU brand string.
    pub cpu_model: String,
    /// Logical processor core count.
    pub cpu_cores: u32,
    /// Total installed physical RAM in MiB.
    pub memory_total_mb: u32,
    /// Primary non-software GPU description.
    pub gpu_name: String,
    /// Dedicated GPU VRAM in MiB.
    pub gpu_vram_mb: u32,
    /// Connected display monitors.
    pub displays: Vec<DisplaySnapshot>,
    /// Glide-Dock semantic version string.
    pub app_version: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct SmbiosInfo {
    system_manufacturer: String,
    system_product: String,
    board_manufacturer: String,
    board_product: String,
}

#[repr(C, packed)]
struct RawSmbiosHeader {
    used20_calling_method: u8,
    major_version: u8,
    minor_version: u8,
    dmi_revision: u8,
    length: u32,
}

fn read_smbios_info() -> SmbiosInfo {
    let size = unsafe { GetSystemFirmwareTable(RSMB, 0, None) };
    if size <= std::mem::size_of::<RawSmbiosHeader>() as u32 || size > 4 * 1024 * 1024 {
        return SmbiosInfo::default();
    }
    let mut buffer = vec![0u8; size as usize];
    let written = unsafe { GetSystemFirmwareTable(RSMB, 0, Some(&mut buffer)) };
    if written <= std::mem::size_of::<RawSmbiosHeader>() as u32 {
        return SmbiosInfo::default();
    }
    let table_len = (written as usize).min(buffer.len());
    parse_smbios_table(&buffer[std::mem::size_of::<RawSmbiosHeader>()..table_len])
}

fn parse_smbios_table(data: &[u8]) -> SmbiosInfo {
    let mut info = SmbiosInfo::default();
    let mut offset = 0usize;

    while offset + 4 <= data.len() {
        let kind = data[offset];
        let formatted_len = data[offset + 1] as usize;
        if formatted_len < 4 || offset + formatted_len > data.len() {
            break;
        }
        let formatted = &data[offset..offset + formatted_len];

        // Strings section follows the formatted block and ends with a double null (`\0\0`).
        let strings_start = offset + formatted_len;
        let mut cursor = strings_start;
        let mut strings: Vec<String> = Vec::new();
        while cursor < data.len() {
            if data[cursor] == 0 {
                if cursor == strings_start {
                    // Empty string table ends immediately after first/second null.
                    if cursor + 1 < data.len() && data[cursor + 1] == 0 {
                        cursor += 2;
                    } else {
                        cursor += 1;
                    }
                    break;
                }
                cursor += 1;
                if cursor < data.len() && data[cursor] == 0 {
                    cursor += 1;
                    break;
                }
                break;
            }
            let end = data[cursor..]
                .iter()
                .position(|&b| b == 0)
                .map_or(data.len(), |pos| cursor + pos);
            strings.push(
                String::from_utf8_lossy(&data[cursor..end])
                    .trim()
                    .to_string(),
            );
            cursor = (end + 1).min(data.len());
            if cursor < data.len() && data[cursor] == 0 {
                cursor += 1;
                break;
            }
        }

        let str_at = |idx_offset: usize| -> String {
            let idx = *formatted.get(idx_offset).unwrap_or(&0) as usize;
            if idx == 0 {
                String::new()
            } else {
                strings.get(idx - 1).cloned().unwrap_or_default()
            }
        };

        if kind == 1 && formatted_len >= 0x19 {
            if info.system_manufacturer.is_empty() {
                info.system_manufacturer = str_at(0x04);
            }
            if info.system_product.is_empty() {
                info.system_product = str_at(0x05);
            }
        } else if kind == 2 && formatted_len >= 0x08 {
            if info.board_manufacturer.is_empty() {
                info.board_manufacturer = str_at(0x04);
            }
            if info.board_product.is_empty() {
                info.board_product = str_at(0x05);
            }
        } else if kind == 127 {
            break;
        }

        if cursor <= offset {
            break;
        }
        offset = cursor;
    }

    info
}

fn reg_text(path: &str, name: &str) -> String {
    Key::open(HKEY_LOCAL_MACHINE, path, KEY_QUERY_VALUE)
        .ok()
        .flatten()
        .and_then(|key| key.text(name).ok().flatten())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn reg_dword(path: &str, name: &str) -> Option<u32> {
    Key::open(HKEY_LOCAL_MACHINE, path, KEY_QUERY_VALUE)
        .ok()
        .flatten()
        .and_then(|key| key.dword(name).ok().flatten())
}

fn read_computer_name() -> String {
    let mut len = 0u32;
    let _ = unsafe { GetComputerNameExW(ComputerNamePhysicalDnsHostname, None, &mut len) };
    if len == 0 || len > 512 {
        return std::env::var("COMPUTERNAME").unwrap_or_default();
    }
    let mut buf = vec![0u16; len as usize];
    if unsafe {
        GetComputerNameExW(
            ComputerNamePhysicalDnsHostname,
            Some(PWSTR::from_raw(buf.as_mut_ptr())),
            &mut len,
        )
    }
    .is_ok()
    {
        OsString::from_wide(&buf[..len as usize])
            .to_string_lossy()
            .trim()
            .to_string()
    } else {
        std::env::var("COMPUTERNAME").unwrap_or_default()
    }
}

fn read_cpu_cores_and_memory_mb() -> (u32, u32) {
    let mut sys_info = SYSTEM_INFO::default();
    unsafe { GetSystemInfo(&mut sys_info) };
    let cores = sys_info.dwNumberOfProcessors.max(1);

    let mut mem = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    let memory_mb = if unsafe { GlobalMemoryStatusEx(&mut mem) }.is_ok() {
        (mem.ullTotalPhys / (1024 * 1024)) as u32
    } else {
        0
    };
    (cores, memory_mb)
}

fn format_os_info() -> (String, String) {
    const CV_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let raw_product = reg_text(CV_KEY, "ProductName");
    let display_version = reg_text(CV_KEY, "DisplayVersion");
    let build = windows_build();
    let ubr = reg_dword(CV_KEY, "UBR");
    normalize_windows_labels(&raw_product, &display_version, build, ubr)
}

fn normalize_windows_labels(
    raw_product: &str,
    display_version: &str,
    build: u32,
    ubr: Option<u32>,
) -> (String, String) {
    let mut os_name = if raw_product.is_empty() {
        "Windows".to_string()
    } else {
        raw_product.to_string()
    };
    if build >= 22000 && os_name.contains("Windows 10") {
        os_name = os_name.replace("Windows 10", "Windows 11");
    }

    let build_str = match (build, ubr) {
        (0, _) => String::new(),
        (b, Some(u)) => format!("Build {b}.{u}"),
        (b, None) => format!("Build {b}"),
    };

    let mut version_parts = Vec::new();
    version_parts.push(os_name.as_str());
    if !display_version.is_empty() {
        version_parts.push(display_version);
    }
    let full = match (version_parts.join(" "), build_str.is_empty()) {
        (head, true) => head,
        (head, false) => format!("{head} ({build_str})"),
    };
    (os_name, full)
}

fn read_primary_gpu() -> (String, u32) {
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return (String::new(), 0);
    };
    let mut index = 0u32;
    let mut fallback: Option<(String, u32)> = None;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(index) } {
        index += 1;
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        let end = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end])
            .trim()
            .to_string();
        let vram_mb = (desc.DedicatedVideoMemory / (1024 * 1024)) as u32;
        let is_software = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
        if !is_software && !name.is_empty() {
            return (name, vram_mb);
        }
        if fallback.is_none() && !name.is_empty() {
            fallback = Some((name, vram_mb));
        }
    }
    fallback.unwrap_or_default()
}

fn read_displays() -> Vec<DisplaySnapshot> {
    unsafe extern "system" fn enum_monitor(
        monitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let out = unsafe { &mut *(lparam.0 as *mut Vec<DisplaySnapshot>) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let is_primary =
            unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() && (info.dwFlags & 1) != 0;
        let m = metrics_for_window(windows::Win32::Foundation::HWND::default());
        let _ = m;
        // Read exact monitor metrics via MonitorFromPoint center inside rcMonitor.
        let center = windows::Win32::Foundation::POINT {
            x: (info.rcMonitor.left + info.rcMonitor.right) / 2,
            y: (info.rcMonitor.top + info.rcMonitor.bottom) / 2,
        };
        let metrics = crate::monitor::metrics_for_point(center);
        let width = u32::try_from(metrics.screen.width().max(1)).unwrap_or(1920);
        let height = u32::try_from(metrics.screen.height().max(1)).unwrap_or(1080);
        out.push(DisplaySnapshot {
            width,
            height,
            dpi_scale: (metrics.dpi_scale * 100.0).round() / 100.0,
            refresh_hz: metrics.refresh_hz.max(1),
            is_primary,
        });
        BOOL(1)
    }

    let mut list = Vec::new();
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor),
            LPARAM((&raw mut list) as isize),
        )
    };
    list
}

/// Collects local OS/CPU/GPU/display snapshot for the diagnostics view.
#[must_use]
pub fn collect_device_profile() -> DeviceProfile {
    let smbios = read_smbios_info();
    let bios_manufacturer = if smbios.system_manufacturer.is_empty() {
        reg_text(r"HARDWARE\DESCRIPTION\System\BIOS", "SystemManufacturer")
    } else {
        smbios.system_manufacturer
    };
    let bios_product = if smbios.system_product.is_empty() {
        reg_text(r"HARDWARE\DESCRIPTION\System\BIOS", "SystemProductName")
    } else {
        smbios.system_product
    };
    let board_manufacturer = if smbios.board_manufacturer.is_empty() {
        reg_text(r"HARDWARE\DESCRIPTION\System\BIOS", "BaseBoardManufacturer")
    } else {
        smbios.board_manufacturer
    };
    let board_product = if smbios.board_product.is_empty() {
        reg_text(r"HARDWARE\DESCRIPTION\System\BIOS", "BaseBoardProduct")
    } else {
        smbios.board_product
    };

    let cpu_model = reg_text(
        r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
        "ProcessorNameString",
    );

    let device_name = read_computer_name();
    let device_model = [bios_manufacturer.trim(), bios_product.trim()]
        .into_iter()
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("to be filled by o.e.m."))
        .collect::<Vec<_>>()
        .join(" ");
    let board_model = [board_manufacturer.trim(), board_product.trim()]
        .into_iter()
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("to be filled by o.e.m."))
        .collect::<Vec<_>>()
        .join(" ");
    let (os_name, os_version) = format_os_info();
    let (cpu_cores, memory_total_mb) = read_cpu_cores_and_memory_mb();
    let (gpu_name, gpu_vram_mb) = read_primary_gpu();
    let displays = read_displays();

    DeviceProfile {
        device_name,
        manufacturer: bios_manufacturer,
        device_model,
        board_model,
        os_name,
        os_version,
        arch: std::env::consts::ARCH.to_string(),
        cpu_model,
        cpu_cores,
        memory_total_mb,
        gpu_name,
        gpu_vram_mb,
        displays,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_11_label_upgrades_reported_win10_product_name() {
        let (name, full) = normalize_windows_labels("Windows 10 Pro", "24H2", 26100, Some(2605));
        assert_eq!(name, "Windows 11 Pro");
        assert_eq!(full, "Windows 11 Pro 24H2 (Build 26100.2605)");
    }

    #[test]
    fn parses_smbios_type_1_and_type_2_records() {
        let mut blob = Vec::new();
        // Type 1: formatted length 0x19 (25 bytes), Manufacturer=1, Product=2
        let mut t1 = vec![0u8; 0x19];
        t1[0] = 1;
        t1[1] = 0x19;
        t1[4] = 1;
        t1[5] = 2;
        blob.extend_from_slice(&t1);
        blob.extend_from_slice(b"ASUS\0ROG Strix\0\0");

        // Type 2: formatted length 8, Manufacturer=1, Product=2
        let mut t2 = vec![0u8; 8];
        t2[0] = 2;
        t2[1] = 8;
        t2[4] = 1;
        t2[5] = 2;
        blob.extend_from_slice(&t2);
        blob.extend_from_slice(b"ASUSTeK\0B650M-PLUS\0\0");

        // Type 127 End-of-table
        blob.extend_from_slice(&[127, 4, 0, 0, 0, 0]);

        let parsed = parse_smbios_table(&blob);
        assert_eq!(parsed.system_manufacturer, "ASUS");
        assert_eq!(parsed.system_product, "ROG Strix");
        assert_eq!(parsed.board_manufacturer, "ASUSTeK");
        assert_eq!(parsed.board_product, "B650M-PLUS");
    }

    #[test]
    fn collects_live_windows_device_profile() {
        let profile = collect_device_profile();
        assert!(profile.cpu_cores >= 1);
        assert!(profile.memory_total_mb > 0);
        assert!(!profile.os_version.is_empty());
    }
}
