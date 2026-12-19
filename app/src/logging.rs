//! Per-session bounded log writer and automatic rotation (latest 5 retained locally).

use std::fs::{self, File};
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use dock_storage::{MAX_LOG_SESSION_BYTES, MAX_RETAINED_LOG_SESSIONS, prune_session_logs};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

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
/// Pass `write_file = false` for lightweight helper modes such as `--guard`.
pub(crate) fn init_session_logging(write_file: bool) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let console = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_target(false)
        .with_ansi(false);

    let file_layer = write_file
        .then(|| {
            let log_dir = dock_storage::log_dir();
            fs::create_dir_all(&log_dir).ok().and_then(|()| {
                prune_session_logs(&log_dir, MAX_RETAINED_LOG_SESSIONS.saturating_sub(1));
                let stamp = format_utc_stamp(SystemTime::now());
                let pid = std::process::id();
                let path = log_dir.join(format!("glide-dock-{stamp}-{pid}.log"));
                File::create(path)
                    .ok()
                    .map(|file| SharedBoundedLogWriter::new(file, MAX_LOG_SESSION_BYTES))
            })
        })
        .flatten()
        .map(|w| {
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

#[cfg(test)]
mod tests {
    use std::path::Path;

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
}
