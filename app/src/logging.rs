//! Per-session bounded log writer, automatic rotation (latest 5 retained locally),
//! and recent-session ZIP bundler for feedback uploads (latest 3 sessions).

use std::fs::{self, File};
use std::io::{self, Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use dock_storage::{
    MAX_LOG_SESSION_BYTES, MAX_RETAINED_LOG_SESSIONS, MAX_UPLOAD_LOG_SESSIONS,
    list_session_log_files, prune_session_logs,
};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

const MAX_SINGLE_UPLOAD_LOG_BYTES: usize = 1_572_864; // 1.5 MiB
const HEAD_SLICE_BYTES: usize = 16 * 1024;
const TAIL_SLICE_BYTES: usize = 1_400 * 1024;

#[derive(Clone)]
struct SharedBoundedLogWriter {
    inner: Arc<Mutex<BoundedLogState>>,
}

struct BoundedLogState {
    file: File,
    written: usize,
    max_bytes: usize,
    truncated: bool,
}

impl SharedBoundedLogWriter {
    fn new(file: File, max_bytes: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(BoundedLogState {
                file,
                written: 0,
                max_bytes,
                truncated: false,
            })),
        }
    }
}

struct BoundedGuard<'a> {
    guard: std::sync::MutexGuard<'a, BoundedLogState>,
}

impl Write for BoundedGuard<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.guard.truncated {
            return Ok(buf.len());
        }
        let remaining = self.guard.max_bytes.saturating_sub(self.guard.written);
        if buf.len() <= remaining {
            self.guard.file.write_all(buf)?;
            self.guard.written += buf.len();
            return Ok(buf.len());
        }
        if remaining > 0 {
            let end = remaining.min(buf.len());
            self.guard.file.write_all(&buf[..end])?;
            self.guard.written += end;
        }
        let _ = self.guard.file.write_all(
            "\n[Glide-Dock] 已达到单次会话日志 2 MiB 上限，后续日志不再继续写入。\n".as_bytes(),
        );
        let _ = self.guard.file.flush();
        self.guard.truncated = true;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.guard.file.flush()
    }
}

impl<'a> MakeWriter<'a> for SharedBoundedLogWriter {
    type Writer = BoundedGuard<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        let guard = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        BoundedGuard { guard }
    }
}

fn format_utc_stamp(now: SystemTime) -> String {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

/// Howard Hinnant's civil-from-days conversion (proleptic Gregorian calendar).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

/// Initializes per-session tracing logging (pruning old logs to keep at most 5 sessions).
pub(crate) fn init_session_logging() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let console = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_target(false)
        .with_ansi(false);

    let log_dir = dock_storage::log_dir();
    let writer = fs::create_dir_all(&log_dir).ok().and_then(|()| {
        prune_session_logs(&log_dir, MAX_RETAINED_LOG_SESSIONS.saturating_sub(1));
        let stamp = format_utc_stamp(SystemTime::now());
        let pid = std::process::id();
        let path = log_dir.join(format!("glide-dock-{stamp}-{pid}.log"));
        File::create(path)
            .ok()
            .map(|file| SharedBoundedLogWriter::new(file, MAX_LOG_SESSION_BYTES))
    });

    let file_layer = writer.map(|w| {
        tracing_subscriber::fmt::layer()
            .with_writer(w)
            .with_target(false)
            .with_ansi(false)
    });

    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(console)
        .with(file_layer)
        .try_init();
}

/// Returns `(count, total_bytes, human_summary)` for the latest `MAX_UPLOAD_LOG_SESSIONS` logs.
pub(crate) fn recent_logs_summary(dir: &Path) -> (usize, u64, String) {
    let files = collect_recent_upload_files(dir, MAX_UPLOAD_LOG_SESSIONS);
    let total_bytes: u64 = files
        .iter()
        .filter_map(|p| fs::metadata(p).ok().map(|m| m.len()))
        .sum();
    let count = files.len();
    let label = if count == 0 {
        "暂无本地运行日志（仅附带实时诊断快照）".to_string()
    } else if total_bytes < 1024 {
        format!("最近 {count} 次运行日志（{total_bytes} B）")
    } else if total_bytes < 1024 * 1024 {
        format!(
            "最近 {count} 次运行日志（{:.1} KB）",
            total_bytes as f64 / 1024.0
        )
    } else {
        format!(
            "最近 {count} 次运行日志（{:.2} MB）",
            total_bytes as f64 / (1024.0 * 1024.0)
        )
    };
    (count, total_bytes, label)
}

fn collect_recent_upload_files(dir: &Path, max_sessions: usize) -> Vec<PathBuf> {
    let mut files = list_session_log_files(dir);
    files.truncate(max_sessions);
    if files.is_empty() {
        let legacy = dir.join("glide-dock.log");
        if legacy.is_file() {
            files.push(legacy);
        }
    }
    files
}

fn trim_oversized_log_for_upload(raw: &[u8]) -> Vec<u8> {
    if raw.len() <= MAX_SINGLE_UPLOAD_LOG_BYTES {
        return raw.to_vec();
    }
    let head_len = HEAD_SLICE_BYTES.min(raw.len());
    let tail_len = TAIL_SLICE_BYTES.min(raw.len().saturating_sub(head_len));
    let tail_start = raw.len().saturating_sub(tail_len);
    let mut out = Vec::with_capacity(head_len + tail_len + 128);
    out.extend_from_slice(&raw[..head_len]);
    out.extend_from_slice(
        format!(
            "\n\n... [Glide-Dock: 日志过大，已省略中间 {} 字节以控制上传体积] ...\n\n",
            raw.len().saturating_sub(head_len + tail_len)
        )
        .as_bytes(),
    );
    out.extend_from_slice(&raw[tail_start..]);
    out
}

/// Packages up to `max_sessions` recent session logs plus `runtime-diagnostics.json` into a ZIP archive.
pub(crate) fn build_recent_logs_zip(
    dir: &Path,
    runtime_json_bytes: &[u8],
    max_sessions: usize,
) -> Result<Vec<u8>, String> {
    let files = collect_recent_upload_files(dir, max_sessions);
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        writer
            .start_file("runtime-diagnostics.json", options)
            .map_err(|e| format!("写入诊断 ZIP 失败：{e}"))?;
        writer
            .write_all(runtime_json_bytes)
            .map_err(|e| format!("写入诊断 ZIP 失败：{e}"))?;

        for path in files {
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Ok(raw) = fs::read(&path) else {
                continue;
            };
            let payload = trim_oversized_log_for_upload(&raw);
            writer
                .start_file(file_name, options)
                .map_err(|e| format!("打包日志文件失败：{e}"))?;
            writer
                .write_all(&payload)
                .map_err(|e| format!("打包日志文件失败：{e}"))?;
        }

        writer
            .finish()
            .map_err(|e| format!("完成日志压缩包失败：{e}"))?;
    }
    Ok(cursor.into_inner())
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    #[test]
    fn bounded_log_writer_stops_at_max_bytes() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/test-data/log-cap-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let log_path = dir.join("test.log");
        let file = File::create(&log_path).expect("create");
        let writer = SharedBoundedLogWriter::new(file, 256);

        {
            let mut guard = writer.make_writer();
            guard.write_all(&[b'A'; 200]).unwrap();
            guard.write_all(&[b'B'; 500]).unwrap();
            guard.write_all(&[b'C'; 500]).unwrap();
        }

        let written = fs::read_to_string(&log_path).expect("read");
        assert!(written.len() < 450);
        assert!(written.contains("2 MiB"));
        assert!(!written.contains('C'));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_recent_logs_zip_bundles_at_most_three_latest_sessions_plus_runtime_json() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/test-data/log-zip-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        for i in 1..=5 {
            let path = dir.join(format!("glide-dock-20261210-12000{i}-10{i}.log"));
            fs::write(path, format!("session {i}")).expect("write");
            std::thread::sleep(std::time::Duration::from_millis(15));
        }

        let zip_bytes = build_recent_logs_zip(
            &dir,
            br#"{"rendererActive":"cpu"}"#,
            MAX_UPLOAD_LOG_SESSIONS,
        )
        .expect("zip");
        let mut archive = zip::ZipArchive::new(Cursor::new(zip_bytes)).expect("read zip");
        assert_eq!(archive.len(), 4);

        let mut names = Vec::new();
        for idx in 0..archive.len() {
            let mut file = archive.by_index(idx).unwrap();
            names.push(file.name().to_string());
            if file.name() == "runtime-diagnostics.json" {
                let mut text = String::new();
                file.read_to_string(&mut text).unwrap();
                assert!(text.contains("cpu"));
            }
        }
        assert!(names.iter().any(|n| n.contains("120005")));
        assert!(names.iter().any(|n| n.contains("120004")));
        assert!(names.iter().any(|n| n.contains("120003")));
        assert!(!names.iter().any(|n| n.contains("120001")));
        let _ = fs::remove_dir_all(&dir);
    }
}
