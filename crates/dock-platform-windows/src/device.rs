//! Read-only Windows hardware fingerprint (HWID) and full device/display inventory.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::Storage::FileSystem::GetVolumeInformationW;
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE};
use windows::Win32::System::SystemInformation::{
    ComputerNamePhysicalDnsHostname, GetComputerNameExW, GetSystemFirmwareTable, GetSystemInfo,
    GlobalMemoryStatusEx, MEMORYSTATUSEX, RSMB, SYSTEM_INFO,
};
use windows::core::{BOOL, PWSTR};

use crate::monitor::metrics_for_window;
use crate::registry::Key;
use crate::system::windows_build;
use crate::wide;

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

/// Complete deterministic device profile & HWID payload shared with the server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceProfile {
    /// Deterministic 64-character lowercase SHA-256 hardware fingerprint.
    pub hwid: String,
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
    /// `"installed"` or `"portable"`.
    pub install_mode: String,
}

/// Returns an uppercase 12-hex grouped short identifier like `"A3F9-8C21-D4E0"`.
#[must_use]
pub fn short_hwid(hwid: &str) -> String {
    let clean: String = hwid
        .trim()
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(12)
        .collect();
    let upper = clean.to_ascii_uppercase();
    if upper.len() <= 4 {
        upper
    } else if upper.len() <= 8 {
        format!("{}-{}", &upper[..4], &upper[4..])
    } else {
        format!("{}-{}-{}", &upper[..4], &upper[4..8], &upper[8..])
    }
}

/// Computes a deterministic 64-char hex HWID from normalized hardware factors.
#[must_use]
pub fn compute_hwid_sha256(
    machine_guid: &str,
    smbios_uuid: &str,
    board_serial: &str,
    board_product: &str,
    cpu_model: &str,
    volume_serial: &str,
) -> String {
    let mut parts = [
        normalize_factor(machine_guid),
        normalize_factor(smbios_uuid),
        normalize_factor(board_serial),
        normalize_factor(board_product),
        normalize_factor(cpu_model),
        normalize_factor(volume_serial),
    ];
    // Ensure non-empty canonical delimiter structure so identical components always hash identically.
    if parts.iter().all(String::is_empty) {
        parts[0] = "fallback-unknown-host".to_string();
    }
    let canonical = format!("glide-dock-hwid-v1:{}", parts.join("|"));
    let digest = Sha256::digest(canonical.as_bytes());
    hex_lower(&digest)
}

fn normalize_factor(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("to be filled by o.e.m.")
        || trimmed.eq_ignore_ascii_case("default string")
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("00000000-0000-0000-0000-000000000000")
        || trimmed.eq_ignore_ascii_case("ffffffff-ffff-ffff-ffff-ffffffffffff")
    {
        return String::new();
    }
    trimmed.to_ascii_lowercase()
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

#[derive(Debug, Default, PartialEq, Eq)]
struct SmbiosInfo {
    system_manufacturer: String,
    system_product: String,
    system_uuid: String,
    board_manufacturer: String,
    board_product: String,
    board_serial: String,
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
            if info.system_uuid.is_empty() {
                info.system_uuid = format_smbios_uuid(&formatted[0x08..0x18]);
            }
        } else if kind == 2 && formatted_len >= 0x08 {
            if info.board_manufacturer.is_empty() {
                info.board_manufacturer = str_at(0x04);
            }
            if info.board_product.is_empty() {
                info.board_product = str_at(0x05);
            }
            if info.board_serial.is_empty() {
                info.board_serial = str_at(0x07);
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

fn format_smbios_uuid(bytes: &[u8]) -> String {
    if bytes.len() < 16 {
        return String::new();
    }
    if bytes.iter().all(|&b| b == 0) || bytes.iter().all(|&b| b == 0xff) {
        return String::new();
    }
    // SMBIOS 2.6+ encodes time_low/mid/hi in little-endian.
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[3],
        bytes[2],
        bytes[1],
        bytes[0],
        bytes[5],
        bytes[4],
        bytes[7],
        bytes[6],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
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

fn read_system_volume_serial() -> String {
    let sys_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let root = format!("{}\\", sys_drive.trim_end_matches('\\'));
    let root_wide = wide(&root);
    let mut serial = 0u32;
    let ok = unsafe {
        GetVolumeInformationW(
            windows::core::PCWSTR::from_raw(root_wide.as_ptr()),
            None,
            Some(&mut serial),
            None,
            None,
            None,
        )
    };
    if ok.is_ok() && serial != 0 {
        format!("{serial:08x}")
    } else {
        String::new()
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

/// Collects a full local hardware fingerprint (`HWID`) and OS/GPU/display snapshot.
#[must_use]
pub fn collect_device_profile(install_mode: &str) -> DeviceProfile {
    let machine_guid = reg_text(r"SOFTWARE\Microsoft\Cryptography", "MachineGuid");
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
    let volume_serial = read_system_volume_serial();
    let hwid = compute_hwid_sha256(
        &machine_guid,
        &smbios.system_uuid,
        &smbios.board_serial,
        &board_product,
        &cpu_model,
        &volume_serial,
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
        hwid,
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
        install_mode: install_mode.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hwid_is_deterministic_and_normalizes_placeholder_strings() {
        let a = compute_hwid_sha256(
            "1111-2222",
            "To Be Filled By O.E.M.",
            "SN1234",
            "B650M",
            "AMD Ryzen 7",
            "ABCD1234",
        );
        let b = compute_hwid_sha256(
            " 1111-2222 ",
            "Default string",
            "sn1234",
            "b650m",
            "amd ryzen 7",
            "abcd1234",
        );
        assert_eq!(a.len(), 64);
        assert_eq!(a, b);
        assert_eq!(short_hwid(&a).len(), 14);
    }

    #[test]
    fn windows_11_label_upgrades_reported_win10_product_name() {
        let (name, full) = normalize_windows_labels("Windows 10 Pro", "24H2", 26100, Some(2605));
        assert_eq!(name, "Windows 11 Pro");
        assert_eq!(full, "Windows 11 Pro 24H2 (Build 26100.2605)");
    }

    #[test]
    fn parses_smbios_type_1_and_type_2_records() {
        let mut blob = Vec::new();
        // Type 1: formatted length 0x19 (25 bytes), Manufacturer=1, Product=2, UUID at 0x08..0x18
        let mut t1 = vec![0u8; 0x19];
        t1[0] = 1;
        t1[1] = 0x19;
        t1[4] = 1;
        t1[5] = 2;
        t1[0x08..0x18].copy_from_slice(&[
            0x78, 0x56, 0x34, 0x12, 0xcd, 0xab, 0xef, 0xbe, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06,
            0x07, 0x08,
        ]);
        blob.extend_from_slice(&t1);
        blob.extend_from_slice(b"ASUS\0ROG Strix\0\0");

        // Type 2: formatted length 8, Manufacturer=1, Product=2, Serial=3
        let mut t2 = vec![0u8; 8];
        t2[0] = 2;
        t2[1] = 8;
        t2[4] = 1;
        t2[5] = 2;
        t2[7] = 3;
        blob.extend_from_slice(&t2);
        blob.extend_from_slice(b"ASUSTeK\0B650M-PLUS\0BSN-9988\0\0");

        // Type 127 End-of-table
        blob.extend_from_slice(&[127, 4, 0, 0, 0, 0]);

        let parsed = parse_smbios_table(&blob);
        assert_eq!(parsed.system_manufacturer, "ASUS");
        assert_eq!(parsed.system_product, "ROG Strix");
        assert_eq!(parsed.system_uuid, "12345678-abcd-beef-0102-030405060708");
        assert_eq!(parsed.board_manufacturer, "ASUSTeK");
        assert_eq!(parsed.board_product, "B650M-PLUS");
        assert_eq!(parsed.board_serial, "BSN-9988");
    }

    #[test]
    fn collects_live_windows_device_profile() {
        let profile = collect_device_profile("installed");
        assert_eq!(profile.hwid.len(), 64);
        assert!(profile.cpu_cores >= 1);
        assert!(profile.memory_total_mb > 0);
        assert!(!profile.os_version.is_empty());
    }
}
