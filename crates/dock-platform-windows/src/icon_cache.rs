//! Persistent binary disk cache for extracted application icons.
//!
//! Caching decoded premultiplied RGBA bitmaps per `(candidate paths, edge size)`
//! lets startup render real icons on the first frame without initializing COM
//! Shell image factories (`IShellItemImageFactory`) or pulling heavy Shell,
//! WIC, and thumbnail DLLs into the working set.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::icons::IconImage;

const MAGIC: [u8; 4] = *b"GDIC";
const FORMAT_VERSION: u32 = 2;
const HEADER_BYTES: usize = 48;
const MAX_ICON_EDGE: u32 = 512;
const FLAG_VIRTUAL: u32 = 1 << 0;
/// Packaged (`shell:AppsFolder\...`) items have no stat-able file mtime, so we
/// refresh them periodically in case a Store app updates its logo.
const PACKAGED_TTL_SECS: u64 = 7 * 24 * 3600;
const MAX_CACHE_ENTRIES: usize = 256;
const PRUNE_TARGET_ENTRIES: usize = 192;
const PRUNE_INTERVAL_WRITES: usize = 16;
/// Minimum age before refreshing a cache hit's mtime on disk.
const TOUCH_INTERVAL_SECS: u64 = 24 * 3600;
/// A live atomic write finishes in milliseconds, so any `.tmp` older than this
/// is an orphan left behind by a crashed process and can be removed.
const TMP_GRACE_SECS: u64 = 3600;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
static WRITE_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Disk-backed icon bitmap cache.
#[derive(Debug, Clone)]
pub struct IconCache {
    dir: PathBuf,
}

impl IconCache {
    /// Creates a cache handle rooted at `dir`. The directory is created lazily
    /// on the first cache write.
    #[must_use]
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Directory holding `.gdi` icon cache entries.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Loads a validated icon bitmap from disk when all candidate file stamps
    /// match and any virtual-item TTL has not expired.
    #[must_use]
    pub fn load(&self, paths: &[String], requested_size: u32) -> Option<IconImage> {
        let entry_path = cache_entry_path(&self.dir, paths, requested_size)?;
        let mut file = File::open(&entry_path).ok()?;
        let mut header_buf = [0u8; HEADER_BYTES];
        file.read_exact(&mut header_buf).ok()?;
        let header = Header::decode(&header_buf)?;
        if header.version != FORMAT_VERSION || header.requested_size != requested_size {
            return None;
        }
        if header.width == 0
            || header.height == 0
            || header.width > MAX_ICON_EDGE
            || header.height > MAX_ICON_EDGE
        {
            return None;
        }
        let expected_rgba_bytes = (header.width as usize)
            .checked_mul(header.height as usize)?
            .checked_mul(4)?;
        let expected_total_bytes = HEADER_BYTES.checked_add(expected_rgba_bytes)? as u64;
        let metadata = file.metadata().ok()?;
        let file_len = metadata.len();
        if file_len != expected_total_bytes {
            return None;
        }
        let modified_secs = metadata.modified().map(systemtime_secs).unwrap_or(0);

        let (current_stamps, current_flags) = compute_path_stamps(paths);
        if current_flags != header.flags || current_stamps != header.stamps_hash {
            return None;
        }
        if (header.flags & FLAG_VIRTUAL) != 0
            && unix_now_secs().saturating_sub(header.cached_at_secs) > PACKAGED_TTL_SECS
        {
            return None;
        }

        let mut rgba = vec![0u8; expected_rgba_bytes];
        file.read_exact(&mut rgba).ok()?;
        if fnv1a_64(&rgba) != header.rgba_checksum {
            return None;
        }

        // Refresh mtime lazily so hot cache hits do not incur a write open on
        // every startup while prune-by-mtime still behaves like LRU.
        if unix_now_secs().saturating_sub(modified_secs) >= TOUCH_INTERVAL_SECS {
            touch(&entry_path);
        }

        Some(IconImage {
            width: header.width,
            height: header.height,
            rgba,
        })
    }

    /// Atomically persists an extracted icon bitmap alongside the current
    /// candidate path metadata stamps. I/O failures are ignored because the cache
    /// is purely advisory.
    pub fn save(&self, paths: &[String], requested_size: u32, image: &IconImage) {
        if image.width == 0
            || image.height == 0
            || image.width > MAX_ICON_EDGE
            || image.height > MAX_ICON_EDGE
        {
            return;
        }
        let Some(expected_len) = (image.width as usize)
            .checked_mul(image.height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
        else {
            return;
        };
        if image.rgba.len() != expected_len {
            return;
        }
        let Some(dest_path) = cache_entry_path(&self.dir, paths, requested_size) else {
            return;
        };
        if fs::create_dir_all(&self.dir).is_err() {
            return;
        }

        let (stamps_hash, flags) = compute_path_stamps(paths);
        let header = Header {
            version: FORMAT_VERSION,
            requested_size,
            width: image.width,
            height: image.height,
            flags,
            stamps_hash,
            cached_at_secs: unix_now_secs(),
            rgba_checksum: fnv1a_64(&image.rgba),
        };

        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let temp_name = format!(
            "{}.{}-{seq}.tmp",
            dest_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("icon"),
            std::process::id(),
        );
        let temp_path = self.dir.join(temp_name);
        let write_result = (|| -> std::io::Result<()> {
            let mut file = File::create(&temp_path)?;
            file.write_all(&header.encode())?;
            file.write_all(&image.rgba)?;
            file.flush()?;
            Ok(())
        })();
        if let Err(error) = write_result {
            tracing::debug!(path = %temp_path.display(), %error, "failed to write icon cache");
            let _ = fs::remove_file(&temp_path);
            return;
        }

        if let Err(error) = fs::rename(&temp_path, &dest_path) {
            tracing::debug!(path = %dest_path.display(), %error, "failed to commit icon cache");
            let _ = fs::remove_file(&temp_path);
            return;
        }

        let writes = WRITE_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        if writes.is_multiple_of(PRUNE_INTERVAL_WRITES) {
            prune_stale_entries(&self.dir, MAX_CACHE_ENTRIES, PRUNE_TARGET_ENTRIES);
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Header {
    version: u32,
    requested_size: u32,
    width: u32,
    height: u32,
    flags: u32,
    stamps_hash: u64,
    cached_at_secs: u64,
    rgba_checksum: u64,
}

impl Header {
    fn encode(self) -> [u8; HEADER_BYTES] {
        let mut out = [0u8; HEADER_BYTES];
        out[0..4].copy_from_slice(&MAGIC);
        out[4..8].copy_from_slice(&self.version.to_le_bytes());
        out[8..12].copy_from_slice(&self.requested_size.to_le_bytes());
        out[12..16].copy_from_slice(&self.width.to_le_bytes());
        out[16..20].copy_from_slice(&self.height.to_le_bytes());
        out[20..24].copy_from_slice(&self.flags.to_le_bytes());
        out[24..32].copy_from_slice(&self.stamps_hash.to_le_bytes());
        out[32..40].copy_from_slice(&self.cached_at_secs.to_le_bytes());
        out[40..48].copy_from_slice(&self.rgba_checksum.to_le_bytes());
        out
    }

    fn decode(bytes: &[u8; HEADER_BYTES]) -> Option<Self> {
        if bytes[0..4] != MAGIC {
            return None;
        }
        Some(Self {
            version: u32::from_le_bytes(bytes[4..8].try_into().ok()?),
            requested_size: u32::from_le_bytes(bytes[8..12].try_into().ok()?),
            width: u32::from_le_bytes(bytes[12..16].try_into().ok()?),
            height: u32::from_le_bytes(bytes[16..20].try_into().ok()?),
            flags: u32::from_le_bytes(bytes[20..24].try_into().ok()?),
            stamps_hash: u64::from_le_bytes(bytes[24..32].try_into().ok()?),
            cached_at_secs: u64::from_le_bytes(bytes[32..40].try_into().ok()?),
            rgba_checksum: u64::from_le_bytes(bytes[40..48].try_into().ok()?),
        })
    }
}

fn cache_entry_path(dir: &Path, paths: &[String], requested_size: u32) -> Option<PathBuf> {
    let mut hasher = Sha256::new();
    hasher.update(MAGIC);
    hasher.update(FORMAT_VERSION.to_le_bytes());
    hasher.update(requested_size.to_le_bytes());
    let mut non_empty = 0u32;
    for path in paths {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_lowercase();
        hasher.update((lower.len() as u32).to_le_bytes());
        hasher.update(lower.as_bytes());
        non_empty += 1;
    }
    if non_empty == 0 {
        return None;
    }
    hasher.update(non_empty.to_le_bytes());
    let digest = hasher.finalize();
    let mut name = String::with_capacity(36);
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut name, "{byte:02x}");
    }
    name.push_str(".gdi");
    Some(dir.join(name))
}

pub(crate) fn is_virtual_shell_path(path: &str) -> bool {
    path.len() >= 6
        && path
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("shell:"))
}

/// Splits an `icon_location` value into its container file and resource index.
///
/// Only splits when the whole string is not an existing path and the suffix
/// looks like `,[-]digits`, so a real path containing a comma is never mangled.
pub(crate) fn split_icon_location(path: &str) -> Option<(&str, i32)> {
    let (file, index) = path.rsplit_once(',')?;
    let index = index.trim();
    let digits = index.strip_prefix('-').unwrap_or(index);
    if file.is_empty() || digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if Path::new(path).exists() {
        return None;
    }
    index.parse::<i32>().ok().map(|index| (file, index))
}

fn compute_path_stamps(paths: &[String]) -> (u64, u32) {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut flags = 0u32;
    for raw in paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_lowercase();
        fnv_feed(&mut hash, &(lower.len() as u32).to_le_bytes());
        fnv_feed(&mut hash, lower.as_bytes());
        if is_virtual_shell_path(trimmed) {
            flags |= FLAG_VIRTUAL;
            fnv_feed(&mut hash, b"V");
            continue;
        }
        // An `icon_location` names a container plus an index; only the container
        // exists on disk, so stat that. The full string stays in the hash above
        // so different indices remain distinct cache keys.
        let stat_path = split_icon_location(trimmed).map_or(trimmed, |(file, _)| file);
        match fs::metadata(stat_path) {
            Ok(meta) if meta.is_dir() => {
                // Directory mtime changes whenever child files change (e.g.
                // pinned Downloads), which rarely changes the folder icon. Only
                // custom `desktop.ini` stamps need to trigger invalidation.
                fnv_feed(&mut hash, b"D");
                let desktop_ini = Path::new(stat_path).join("desktop.ini");
                if let Ok(ini) = fs::metadata(desktop_ini) {
                    fnv_feed(&mut hash, b"I");
                    feed_file_metadata(&mut hash, &ini);
                }
            }
            Ok(meta) => {
                fnv_feed(&mut hash, b"F");
                feed_file_metadata(&mut hash, &meta);
            }
            Err(_) => {
                fnv_feed(&mut hash, b"M");
            }
        }
    }
    (hash, flags)
}

fn feed_file_metadata(hash: &mut u64, meta: &fs::Metadata) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        fnv_feed(hash, &meta.file_size().to_le_bytes());
        fnv_feed(hash, &meta.last_write_time().to_le_bytes());
    }
    #[cfg(not(windows))]
    {
        fnv_feed(hash, &meta.len().to_le_bytes());
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    fnv_feed(&mut hash, bytes);
    hash
}

fn fnv_feed(hash: &mut u64, bytes: &[u8]) {
    const PRIME: u64 = 0x0000_0100_0000_01B3;
    for &byte in bytes {
        *hash ^= u64::from(byte);
        *hash = hash.wrapping_mul(PRIME);
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn prune_stale_entries(dir: &Path, max_entries: usize, target_entries: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let now = unix_now_secs();
    let mut cached = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let modified = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .unwrap_or(UNIX_EPOCH);
        match path.extension().and_then(|s| s.to_str()) {
            // Orphaned temp from a crashed write; sweep regardless of count.
            Some("tmp") => {
                if now.saturating_sub(systemtime_secs(modified)) > TMP_GRACE_SECS {
                    let _ = fs::remove_file(&path);
                }
            }
            Some("gdi") => {
                // Old-format or corrupt entries are unreachable; drop them now
                // instead of waiting for the count-based eviction below.
                if is_current_version(&path) {
                    cached.push((modified, path));
                } else {
                    let _ = fs::remove_file(&path);
                }
            }
            _ => {}
        }
    }
    if cached.len() <= max_entries {
        return;
    }
    cached.sort_by_key(|(modified, _)| *modified);
    let to_remove = cached.len().saturating_sub(target_entries);
    for (_, path) in cached.into_iter().take(to_remove) {
        let _ = fs::remove_file(path);
    }
}

/// Best-effort mtime refresh on a cache hit; failures (e.g. read-only dir) are
/// ignored because pruning is purely advisory.
fn touch(path: &Path) {
    if let Ok(file) = fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

fn is_current_version(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut header = [0u8; HEADER_BYTES];
    if file.read_exact(&mut header).is_err() {
        return false;
    }
    Header::decode(&header).is_some_and(|header| header.version == FORMAT_VERSION)
}

fn systemtime_secs(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(label: &str) -> PathBuf {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            crate::test_data_dir().join(format!("icon-cache-{label}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create test cache dir");
        dir
    }

    fn sample_image(edge: u32, seed: u8) -> IconImage {
        let len = (edge as usize) * (edge as usize) * 4;
        let rgba = (0..len)
            .map(|i| seed.wrapping_add((i % 251) as u8))
            .collect();
        IconImage {
            width: edge,
            height: edge,
            rgba,
        }
    }

    #[test]
    fn saves_and_loads_matching_icon_for_existing_file() {
        let dir = test_dir("roundtrip");
        let target = dir.join("sample.exe");
        fs::write(&target, b"binary-v1").expect("write target");
        let cache = IconCache::new(dir.join("cache"));
        let paths = vec![target.to_string_lossy().into_owned()];
        let image = sample_image(4, 17);

        cache.save(&paths, 96, &image);
        assert_eq!(cache.load(&paths, 96), Some(image));
        assert_eq!(cache.load(&paths, 128), None);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn invalidates_when_target_file_changes_or_missing_shortcut_appears() {
        let dir = test_dir("invalidate");
        let shortcut = dir.join("App.lnk");
        let target = dir.join("app.exe");
        fs::write(&target, b"exe-v1").expect("write target");
        let cache = IconCache::new(dir.join("cache"));
        let paths = vec![
            shortcut.to_string_lossy().into_owned(),
            target.to_string_lossy().into_owned(),
        ];
        let image = sample_image(2, 9);
        cache.save(&paths, 96, &image);
        assert_eq!(cache.load(&paths, 96).as_ref(), Some(&image));

        // Target update (size change) invalidates cached entry.
        fs::write(&target, b"exe-v2-longer").expect("update target");
        assert_eq!(cache.load(&paths, 96), None);

        // Saving under updated target succeeds, then restoring missing shortcut
        // invalidates so shortcut icon overrides target icon.
        cache.save(&paths, 96, &image);
        assert_eq!(cache.load(&paths, 96).as_ref(), Some(&image));
        fs::write(&shortcut, b"lnk-restored").expect("create shortcut");
        assert_eq!(cache.load(&paths, 96), None);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn icon_location_stats_the_container_not_the_indexed_string() {
        let dir = test_dir("icon-location");
        let container = dir.join("icons.dll");
        fs::write(&container, b"icons-v1").expect("write container");
        let cache = IconCache::new(dir.join("cache"));
        let indexed = format!("{},3", container.to_string_lossy());
        let paths = vec![indexed];
        let image = sample_image(4, 21);

        cache.save(&paths, 96, &image);
        assert_eq!(
            cache.load(&paths, 96),
            Some(image.clone()),
            "an existing container must not be treated as a missing path"
        );

        // Updating the container must invalidate, which only happens when the
        // `,3` suffix is stripped before stat.
        fs::write(&container, b"icons-v2-longer").expect("update container");
        assert_eq!(cache.load(&paths, 96), None);

        // A different index is a distinct cache key.
        let other = vec![format!("{},4", container.to_string_lossy())];
        cache.save(&paths, 96, &image);
        assert_eq!(cache.load(&other, 96), None);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn splits_icon_location_only_when_it_looks_like_one() {
        assert_eq!(
            split_icon_location("C:\\icons\\app.ico,0"),
            Some(("C:\\icons\\app.ico", 0))
        );
        assert_eq!(
            split_icon_location("C:\\icons\\app.dll,-21764"),
            Some(("C:\\icons\\app.dll", -21764))
        );
        assert_eq!(split_icon_location("C:\\icons\\app.ico"), None);
        assert_eq!(split_icon_location("C:\\icons\\app.ico,x"), None);
        assert_eq!(split_icon_location("C:\\icons\\app.ico,"), None);
        assert_eq!(split_icon_location(",3"), None);
    }

    #[test]
    fn folder_cache_ignores_plain_child_file_changes_unless_desktop_ini_changes() {
        let dir = test_dir("folder");
        let folder = dir.join("Downloads");
        fs::create_dir_all(&folder).expect("mkdir folder");
        let cache = IconCache::new(dir.join("cache"));
        let paths = vec![folder.to_string_lossy().into_owned()];
        let image = sample_image(2, 42);
        cache.save(&paths, 96, &image);

        fs::write(folder.join("download.zip"), b"payload").expect("write child file");
        assert_eq!(cache.load(&paths, 96).as_ref(), Some(&image));

        fs::write(folder.join("desktop.ini"), b"[.ShellClassInfo]\r\n").expect("write desktop.ini");
        assert_eq!(cache.load(&paths, 96), None);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_corrupt_header_and_payload_checksum() {
        let dir = test_dir("corrupt");
        let target = dir.join("app.exe");
        fs::write(&target, b"v1").expect("write target");
        let cache = IconCache::new(dir.join("cache"));
        let paths = vec![target.to_string_lossy().into_owned()];
        cache.save(&paths, 96, &sample_image(2, 5));

        let entry = cache_entry_path(cache.dir(), &paths, 96).expect("entry path");
        let mut bytes = fs::read(&entry).expect("read entry");
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        fs::write(&entry, &bytes).expect("write corrupted payload");
        assert_eq!(cache.load(&paths, 96), None);

        bytes[0] = b'X';
        fs::write(&entry, &bytes).expect("write bad magic");
        assert_eq!(cache.load(&paths, 96), None);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn virtual_packaged_app_uses_ttl_and_prunes_oldest_entries() {
        let dir = test_dir("virtual-prune");
        let cache_dir = dir.join("cache");
        let cache = IconCache::new(cache_dir.clone());
        let paths = vec!["shell:AppsFolder\\Example.App_123!App".to_string()];
        let image = sample_image(2, 88);
        cache.save(&paths, 96, &image);
        assert_eq!(cache.load(&paths, 96).as_ref(), Some(&image));

        // Age cached_at_secs beyond PACKAGED_TTL_SECS.
        let entry = cache_entry_path(cache.dir(), &paths, 96).expect("entry");
        let mut bytes = fs::read(&entry).expect("read");
        bytes[32..40].copy_from_slice(&1u64.to_le_bytes());
        fs::write(&entry, &bytes).expect("rewrite expired");
        assert_eq!(cache.load(&paths, 96), None);

        for i in 0..5 {
            let p = vec![format!("shell:AppsFolder\\App.{i}!App")];
            cache.save(&p, 96, &image);
        }
        prune_stale_entries(&cache_dir, 3, 2);
        let remaining = fs::read_dir(&cache_dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("gdi"))
            .count();
        assert_eq!(remaining, 2);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn prune_sweeps_orphaned_tmp_and_old_version_entries() {
        use std::time::Duration;
        let dir = test_dir("sweep");
        let cache = IconCache::new(dir.clone());
        let target = dir.join("app.exe");
        fs::write(&target, b"v1").expect("write target");
        let paths = vec![target.to_string_lossy().into_owned()];
        cache.save(&paths, 96, &sample_image(2, 3));
        let current = cache_entry_path(&dir, &paths, 96).expect("entry");

        // An unreachable old-format entry.
        let mut bytes = fs::read(&current).expect("read current");
        bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
        let orphan = dir.join("oldversion.gdi");
        fs::write(&orphan, &bytes).expect("write orphan");

        // A crashed-write temp (old) and an in-flight temp (fresh).
        let old_tmp = dir.join("stale.1-0.tmp");
        fs::write(&old_tmp, b"partial").expect("write old tmp");
        let old = SystemTime::now() - Duration::from_secs(TMP_GRACE_SECS + 60);
        fs::OpenOptions::new()
            .write(true)
            .open(&old_tmp)
            .expect("open old tmp")
            .set_modified(old)
            .expect("age old tmp");
        let fresh_tmp = dir.join("live.2-0.tmp");
        fs::write(&fresh_tmp, b"partial").expect("write fresh tmp");

        prune_stale_entries(&dir, 256, 192);

        assert!(current.exists());
        assert!(fresh_tmp.exists());
        assert!(!orphan.exists());
        assert!(!old_tmp.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cache_hit_keeps_hot_entry_alive_under_prune() {
        use std::time::Duration;
        let dir = test_dir("lru");
        let cache = IconCache::new(dir.clone());
        let a = dir.join("a.exe");
        let b = dir.join("b.exe");
        fs::write(&a, b"a").expect("write a");
        fs::write(&b, b"b").expect("write b");
        let pa = vec![a.to_string_lossy().into_owned()];
        let pb = vec![b.to_string_lossy().into_owned()];
        cache.save(&pa, 96, &sample_image(2, 1));
        cache.save(&pb, 96, &sample_image(2, 2));
        let ea = cache_entry_path(&dir, &pa, 96).expect("entry a");
        let eb = cache_entry_path(&dir, &pb, 96).expect("entry b");

        // Age both equally past TOUCH_INTERVAL_SECS, then a cache hit on `a`
        // must refresh only `a`.
        let old = SystemTime::now() - Duration::from_secs(TOUCH_INTERVAL_SECS + 1000);
        for entry in [&ea, &eb] {
            fs::OpenOptions::new()
                .write(true)
                .open(entry)
                .expect("open entry")
                .set_modified(old)
                .expect("age entry");
        }
        assert!(cache.load(&pa, 96).is_some());

        prune_stale_entries(&dir, 1, 1);
        assert!(ea.exists(), "hot entry survives");
        assert!(!eb.exists(), "cold entry evicted");
        let _ = fs::remove_dir_all(dir);
    }
}
