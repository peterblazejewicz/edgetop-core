// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 Piotr Błażejewicz and contributors

//! Cached sysfs/procfs reads.
//!
//! [`read_cached_bytes_with`] and the `read_cached_*` helpers keep each file they read open and
//! read it again from offset 0 on the next call (`pread64` for sysfs attributes, `seek` + `read`
//! for procfs/debugfs files, which are read until EOF). A handle is dropped and the file opened
//! again when a read on it fails.
//!
//! Limits, so a long-running process cannot run out of file descriptors or keep memory it no
//! longer needs:
//!
//! - **Open handles:** at most [`MAX_CACHED_FILES`] (768). Each entry records when it was last
//!   used; opening a new file at the cap closes the least recently used one (an O(n) scan, only
//!   at the cap). An evicted file is opened again on its next read and returns its current value.
//!   768 leaves room under the usual soft limit of 1024 descriptors: ventop-ai keeps about 88 open
//!   in `--stream` and about 475 in the TUI on an Arduino Ventuno Q.
//! - **Negative lookups:** on the default `/` root, a path that failed to open with `NotFound` or
//!   `PermissionDenied` is not tried again for 5 s. Each insert first removes entries older than
//!   5 s; at most [`MAX_NEGATIVE_ENTRIES`] (1024) are kept, the oldest is dropped beyond that.
//! - **Scratch buffer:** files longer than 4 KiB are read into a shared buffer. When a large file
//!   has grown it above 1 MiB, it is shrunk back to 64 KiB after the read.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Most file handles the cache keeps open at once; see the [module docs](self).
pub const MAX_CACHED_FILES: usize = 768;

/// Most negative lookups (failed opens) the cache remembers at once; see the [module docs](self).
pub const MAX_NEGATIVE_ENTRIES: usize = 1024;

/// How long a failed open is remembered before the path is tried again.
const NEGATIVE_TTL: Duration = Duration::from_secs(5);

/// The scratch buffer is shrunk after a read that left its capacity above this...
const SCRATCH_SHRINK_ABOVE: usize = 1024 * 1024;
/// ...to this capacity.
const SCRATCH_SHRINK_TO: usize = 64 * 1024;

struct CachedFile {
    file: File,
    /// Value of [`CacheState::clock`] at the last read through this handle.
    last_use: u64,
}

struct CacheState {
    files: HashMap<String, CachedFile>,
    scratch: Vec<u8>,
    /// Counts reads; gives each entry its last-use stamp.
    clock: u64,
    /// Cap on `files`; [`MAX_CACHED_FILES`] except in tests.
    max_files: usize,
}

impl CacheState {
    fn new() -> Self {
        Self {
            files: HashMap::new(),
            scratch: Vec::with_capacity(24 * 1024),
            clock: 0,
            max_files: MAX_CACHED_FILES,
        }
    }

    /// Store an open handle; at the cap, close the least recently used handle first.
    fn insert(&mut self, path: &str, file: File) {
        if !self.files.contains_key(path) && self.files.len() >= self.max_files.max(1) {
            let lru = self
                .files
                .iter()
                .min_by_key(|(_, entry)| entry.last_use)
                .map(|(key, _)| key.clone());
            if let Some(key) = lru {
                self.files.remove(&key);
            }
        }
        let last_use = self.clock;
        self.files
            .insert(path.to_string(), CachedFile { file, last_use });
    }

    fn shrink_scratch(&mut self) {
        if self.scratch.capacity() > SCRATCH_SHRINK_ABOVE {
            self.scratch.clear();
            self.scratch.shrink_to(SCRATCH_SHRINK_TO);
        }
    }
}

type NegativeMap = HashMap<String, (std::io::ErrorKind, Instant)>;

/// Remember a failed open: drop entries older than [`NEGATIVE_TTL`], and the oldest entry when
/// `cap` entries remain, then insert.
fn insert_negative(
    map: &mut NegativeMap,
    path: &str,
    kind: std::io::ErrorKind,
    now: Instant,
    cap: usize,
) {
    map.retain(|_, (_, ts)| now.saturating_duration_since(*ts) < NEGATIVE_TTL);
    if !map.contains_key(path) && map.len() >= cap.max(1) {
        let oldest = map
            .iter()
            .min_by_key(|(_, (_, ts))| *ts)
            .map(|(key, _)| key.clone());
        if let Some(key) = oldest {
            map.remove(&key);
        }
    }
    map.insert(path.to_string(), (kind, now));
}

/// Global thread-safe sysfs file handle cache with error eviction and rebind recovery.
static CACHE: Mutex<Option<CacheState>> = Mutex::new(None);

/// Negative lookup cache (ENOENT / EACCES) when running against default `/` root.
static NEGATIVE_CACHE: Mutex<Option<NegativeMap>> = Mutex::new(None);

/// Returns true when running against the real system root (neither `EDGETOP_SYSFS_ROOT` nor `VENTOP_SYSFS_ROOT` is set).
pub fn is_default_sysfs_root() -> bool {
    let edge_val = std::env::var_os("EDGETOP_SYSFS_ROOT");
    let vent_val = std::env::var_os("VENTOP_SYSFS_ROOT");
    let edge_empty = edge_val.as_ref().map(|v| v.is_empty()).unwrap_or(true);
    let vent_empty = vent_val.as_ref().map(|v| v.is_empty()).unwrap_or(true);
    edge_empty && vent_empty
}

/// Get the active root path for sysfs/procfs/devfs resolution.
pub fn sysfs_root() -> PathBuf {
    if let Ok(val) = std::env::var("EDGETOP_SYSFS_ROOT") {
        if !val.is_empty() {
            return PathBuf::from(val);
        }
    }
    if let Ok(val) = std::env::var("VENTOP_SYSFS_ROOT") {
        if !val.is_empty() {
            return PathBuf::from(val);
        }
    }
    PathBuf::from("/")
}

/// Resolve a sysfs, procfs, or devfs path relative to the active root.
pub fn resolve_sysfs_path<P: AsRef<Path>>(path: P) -> PathBuf {
    let root = sysfs_root();
    resolve_path_with_root(&root, path.as_ref())
}

/// Helper to resolve a path relative to an arbitrary root directory.
pub fn resolve_path_with_root(root: &Path, path: &Path) -> PathBuf {
    if root == Path::new("/") || path.starts_with(root) {
        path.to_path_buf()
    } else {
        let is_target = path.starts_with("/sys")
            || path.starts_with("/proc")
            || path.starts_with("/dev")
            || path.starts_with("/var")
            || path.starts_with("/run")
            || path.starts_with("sys")
            || path.starts_with("proc")
            || path.starts_with("dev")
            || path.starts_with("var")
            || path.starts_with("run");

        if is_target {
            let path_str = path.to_string_lossy();
            let stripped = path_str.trim_start_matches(['/', '\\']);
            root.join(stripped)
        } else {
            path.to_path_buf()
        }
    }
}

/// Resolve a sysfs, procfs, or devfs path as a borrowed `&str` on the default `/` root,
/// avoiding `PathBuf` and `String` allocations on live hardware ticks.
pub fn resolve_sysfs_cow(path: &str) -> Cow<'_, str> {
    if is_default_sysfs_root() {
        Cow::Borrowed(path)
    } else {
        let root = sysfs_root();
        Cow::Owned(
            resolve_path_with_root(&root, Path::new(path))
                .to_string_lossy()
                .into_owned(),
        )
    }
}

/// Reset cached file handles and negative lookups.
pub fn reset_file_cache() {
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    *guard = None;
    let mut neg_guard = NEGATIVE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    *neg_guard = None;
}

pub static TEST_ENV_LOCK: Mutex<()> = Mutex::new(());

pub struct EnvGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl EnvGuard {
    pub fn set_root(path: &std::path::Path) -> Self {
        let lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_file_cache();
        std::env::set_var("EDGETOP_SYSFS_ROOT", path);
        std::env::set_var("VENTOP_SYSFS_ROOT", path);
        Self { _lock: lock }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        std::env::remove_var("EDGETOP_SYSFS_ROOT");
        std::env::remove_var("VENTOP_SYSFS_ROOT");
        reset_file_cache();
    }
}

/// Reads a sysfs or procfs file using a cached file descriptor and passes its raw bytes to `f`
/// without allocating an intermediate `String` on cache hits.
///
/// Note: for multi-KB files requiring EOF reads (`/proc/`, `/sys/kernel/debug/`), the cache
/// mutex is held while `f` inspects the shared scratch buffer; `f` must not re-enter `file_cache`.
pub fn read_cached_bytes_with<T>(path: &str, f: impl FnOnce(&[u8]) -> T) -> std::io::Result<T> {
    let resolved = resolve_sysfs_cow(path);
    let until_eof = needs_read_until_eof(resolved.as_ref());
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(CacheState::new);
    state.clock += 1;
    let clock = state.clock;

    let mut stack_buf = [0u8; 4096];
    let stack_len = if let Some(entry) = state.files.get_mut(resolved.as_ref()) {
        entry.last_use = clock;
        match read_cached_handle(
            &mut entry.file,
            until_eof,
            &mut stack_buf,
            &mut state.scratch,
        ) {
            Ok(len) => len,
            Err(_) => {
                state.files.remove(resolved.as_ref());
                open_fresh_and_cache(state, resolved.as_ref(), until_eof, &mut stack_buf)?
            }
        }
    } else {
        open_fresh_and_cache(state, resolved.as_ref(), until_eof, &mut stack_buf)?
    };

    match stack_len {
        Some(n) => {
            drop(guard);
            Ok(f(&stack_buf[..n]))
        }
        None => {
            let out = f(&state.scratch);
            state.shrink_scratch();
            Ok(out)
        }
    }
}

/// Reads a sysfs or procfs file using a cached file descriptor, rewinding to offset 0 on each read.
pub fn read_cached_file(path: &str) -> std::io::Result<String> {
    read_cached_bytes_with(path, |bytes| String::from_utf8_lossy(bytes).into_owned())
}

fn read_cached_handle(
    file: &mut File,
    until_eof: bool,
    buf: &mut [u8; 4096],
    scratch: &mut Vec<u8>,
) -> std::io::Result<Option<usize>> {
    #[cfg(unix)]
    if !until_eof {
        use std::os::unix::fs::FileExt;
        let n = file.read_at(buf, 0)?;
        if n < buf.len() {
            return Ok(Some(n));
        }
        scratch.clear();
        scratch.extend_from_slice(&buf[..n]);
        let mut offset = n as u64;
        loop {
            let m = file.read_at(buf, offset)?;
            if m == 0 {
                break;
            }
            scratch.extend_from_slice(&buf[..m]);
            offset += m as u64;
            if m < buf.len() {
                break;
            }
        }
        return Ok(None);
    }

    file.seek(SeekFrom::Start(0))?;
    read_from_current_offset(file, until_eof, buf, scratch)
}

/// Read directly from offset 0 of a freshly opened descriptor without calling `seek` or `pread`,
/// preserving support for unseekable kernel nodes (`nonseekable_open`, pipes/FIFOs).
fn read_fresh_handle(
    file: &mut File,
    until_eof: bool,
    buf: &mut [u8; 4096],
    scratch: &mut Vec<u8>,
) -> std::io::Result<Option<usize>> {
    read_from_current_offset(file, until_eof, buf, scratch)
}

fn read_from_current_offset(
    file: &mut File,
    until_eof: bool,
    buf: &mut [u8; 4096],
    scratch: &mut Vec<u8>,
) -> std::io::Result<Option<usize>> {
    let n = file.read(buf)?;
    if n == 0 || (n < buf.len() && !until_eof) {
        return Ok(Some(n));
    }
    scratch.clear();
    scratch.extend_from_slice(&buf[..n]);
    loop {
        let m = file.read(buf)?;
        if m == 0 {
            break;
        }
        scratch.extend_from_slice(&buf[..m]);
        if m < buf.len() && !until_eof {
            break;
        }
    }
    Ok(None)
}

/// Fast single-buffer read avoiding `File::read_to_string`'s internal `statx` syscalls.
///
/// Stops at the first short read, which is right for a sysfs attribute (one value, at most a
/// page) but cuts procfs files: see [`read_cached_file`], which reads procfs paths to EOF.
pub fn read_into_string_fast(file: &mut File) -> std::io::Result<String> {
    read_string(file, false)
}

/// A short read ends the file only for sysfs attributes. procfs seq_files return whole lines per
/// `read`, so a short read does not mean EOF: `/proc/interrupts` (about 20 KB on a Ventuno Q)
/// comes back in about 4 KB pieces. With `until_eof`, read on until `read` returns 0.
fn read_string<R: Read>(file: &mut R, until_eof: bool) -> std::io::Result<String> {
    let mut buf = [0u8; 4096];
    let n = file.read(&mut buf)?;
    if n == 0 || (n < buf.len() && !until_eof) {
        return Ok(String::from_utf8_lossy(&buf[..n]).into_owned());
    }
    let mut vec = Vec::with_capacity(8192);
    vec.extend_from_slice(&buf[..n]);
    loop {
        let m = file.read(&mut buf)?;
        if m == 0 {
            break;
        }
        vec.extend_from_slice(&buf[..m]);
        if m < buf.len() && !until_eof {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&vec).into_owned())
}

/// procfs and debugfs seq_files must be read until EOF; see [`read_string`].
fn needs_read_until_eof(path: &str) -> bool {
    path.starts_with("/proc/")
        || path.contains("/proc/")
        || path.starts_with("/sys/kernel/debug/")
        || path.contains("/sys/kernel/debug/")
}

/// Helper function to open a file fresh, read its contents, and store the descriptor in cache upon success.
fn open_fresh_and_cache(
    state: &mut CacheState,
    path: &str,
    until_eof: bool,
    stack_buf: &mut [u8; 4096],
) -> std::io::Result<Option<usize>> {
    let use_neg_cache = is_default_sysfs_root();
    if use_neg_cache {
        if let Ok(neg_guard) = NEGATIVE_CACHE.lock() {
            if let Some(ref neg_map) = *neg_guard {
                if let Some(&(kind, ts)) = neg_map.get(path) {
                    if ts.elapsed() < NEGATIVE_TTL {
                        return Err(std::io::Error::new(kind, "cached negative lookup"));
                    }
                }
            }
        }
    }

    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) => {
            if use_neg_cache
                && matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                )
            {
                if let Ok(mut neg_guard) = NEGATIVE_CACHE.lock() {
                    let neg_map = neg_guard.get_or_insert_with(HashMap::new);
                    insert_negative(
                        neg_map,
                        path,
                        e.kind(),
                        Instant::now(),
                        MAX_NEGATIVE_ENTRIES,
                    );
                }
            }
            return Err(e);
        }
    };
    let stack_len = read_fresh_handle(&mut file, until_eof, stack_buf, &mut state.scratch)?;
    state.insert(path, file);
    Ok(stack_len)
}

fn trim_ascii_bytes(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = bytes.split_last() {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

/// Reads a sysfs file using cached descriptor and parses as u32 without allocating a `String`.
pub fn read_cached_u32(path: &str) -> Option<u32> {
    read_cached_bytes_with(path, |bytes| {
        std::str::from_utf8(trim_ascii_bytes(bytes))
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
    })
    .ok()
    .flatten()
}

/// Reads a sysfs file using cached descriptor and parses as i32 without allocating a `String`.
pub fn read_cached_i32(path: &str) -> Option<i32> {
    read_cached_bytes_with(path, |bytes| {
        std::str::from_utf8(trim_ascii_bytes(bytes))
            .ok()
            .and_then(|s| s.parse::<i32>().ok())
    })
    .ok()
    .flatten()
}

/// Reads a sysfs file using cached descriptor and parses as u64 without allocating a `String`.
pub fn read_cached_u64(path: &str) -> Option<u64> {
    read_cached_bytes_with(path, |bytes| {
        std::str::from_utf8(trim_ascii_bytes(bytes))
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
    })
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reset_cache() -> std::sync::MutexGuard<'static, ()> {
        let lock = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_file_cache();
        lock
    }

    /// A reader that returns at most `chunk` bytes per call, like a procfs seq_file.
    struct ShortReader {
        data: Vec<u8>,
        pos: usize,
        chunk: usize,
    }

    impl Read for ShortReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.chunk.min(buf.len()).min(self.data.len() - self.pos);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn test_read_until_eof_survives_short_reads() {
        let text: String = (0..400)
            .map(|i| format!("{:3}: line of an interrupts table\n", i))
            .collect();
        let mut seq = ShortReader {
            data: text.clone().into_bytes(),
            pos: 0,
            chunk: 4083,
        };
        assert_eq!(read_string(&mut seq, true).unwrap(), text);

        // The sysfs fast path stops at the first short read.
        let mut seq = ShortReader {
            data: text.clone().into_bytes(),
            pos: 0,
            chunk: 4083,
        };
        assert_eq!(read_string(&mut seq, false).unwrap().len(), 4083);

        assert!(needs_read_until_eof("/proc/interrupts"));
        assert!(needs_read_until_eof("/tmp/fixture/proc/interrupts"));
        assert!(!needs_read_until_eof(
            "/sys/class/hwmon/hwmon5/power1_input"
        ));
    }

    #[test]
    fn test_read_cached_file_basic() {
        let _lock = reset_cache();
        let test_dir = tempfile::tempdir().unwrap();
        let file_path = test_dir.path().join("test_node");
        std::fs::write(&file_path, "hello cached world\n").unwrap();

        let path_str = file_path.to_str().unwrap();
        let content1 = read_cached_file(path_str).unwrap();
        assert_eq!(content1.trim(), "hello cached world");

        let content2 = read_cached_file(path_str).unwrap();
        assert_eq!(content2.trim(), "hello cached world");
    }

    #[test]
    fn test_read_cached_numbers() {
        let _lock = reset_cache();
        let test_dir = tempfile::tempdir().unwrap();
        let path_u = test_dir.path().join("num_u");
        let path_i = test_dir.path().join("num_i");
        std::fs::write(&path_u, "42000\n").unwrap();
        std::fs::write(&path_i, "-1500\n").unwrap();

        assert_eq!(read_cached_u32(path_u.to_str().unwrap()), Some(42000));
        assert_eq!(read_cached_i32(path_i.to_str().unwrap()), Some(-1500));
    }

    #[test]
    fn test_error_eviction_and_recovery() {
        let _lock = reset_cache();
        let test_dir = tempfile::tempdir().unwrap();
        let file_path = test_dir.path().join("sensor_node");
        std::fs::write(&file_path, "200\n").unwrap();
        let path_str = file_path.to_str().unwrap();

        let missing_path = test_dir.path().join("non_existent");
        assert!(read_cached_file(missing_path.to_str().unwrap()).is_err());
        {
            let guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            assert!(!guard
                .as_ref()
                .unwrap()
                .files
                .contains_key(missing_path.to_str().unwrap()));
        }

        let broken_handle = std::fs::OpenOptions::new()
            .write(true)
            .open(&file_path)
            .unwrap();
        {
            let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let state = guard.get_or_insert_with(CacheState::new);
            state.insert(path_str, broken_handle);
        }

        let recovered =
            read_cached_file(path_str).expect("should recover via eviction and re-open");
        assert_eq!(recovered.trim(), "200");
        assert_eq!(read_cached_u32(path_str), Some(200));
    }

    #[test]
    fn test_root_path_resolution() {
        let root = Path::new("/custom/sysfs/root");
        assert_eq!(
            resolve_path_with_root(root, Path::new("/sys/class/thermal")),
            root.join("sys/class/thermal")
        );
        assert_eq!(
            resolve_path_with_root(root, Path::new("sys/class/thermal")),
            root.join("sys/class/thermal")
        );
        assert_eq!(
            resolve_path_with_root(root, &root.join("sys/devices/system/cpu")),
            root.join("sys/devices/system/cpu")
        );

        let default_root = Path::new("/");
        assert_eq!(
            resolve_path_with_root(default_root, Path::new("/sys/class/hwmon")),
            PathBuf::from("/sys/class/hwmon")
        );
    }

    #[test]
    fn test_env_guard_and_is_default_sysfs_root() {
        {
            let _lock = reset_cache();
            std::env::remove_var("EDGETOP_SYSFS_ROOT");
            std::env::remove_var("VENTOP_SYSFS_ROOT");
            assert!(is_default_sysfs_root());
        }

        {
            let tmp = tempfile::tempdir().unwrap();
            let _guard = EnvGuard::set_root(tmp.path());
            assert!(!is_default_sysfs_root());
            assert_eq!(sysfs_root(), tmp.path());
        }

        let _lock = reset_cache();
        assert!(is_default_sysfs_root());
    }

    #[test]
    fn test_negative_lookup_cache() {
        let _lock = reset_cache();
        // With default root, negative lookup cache should prevent repeated openat
        let test_dir = tempfile::tempdir().unwrap();
        let missing = test_dir.path().join("missing_negative_test");
        let missing_str = missing.to_str().unwrap();

        let err1 = read_cached_file(missing_str);
        assert!(err1.is_err());

        // Second read should return cached negative lookup
        let err2 = read_cached_file(missing_str);
        assert!(err2.is_err());
        assert_eq!(err2.unwrap_err().to_string(), "cached negative lookup");
    }

    #[test]
    fn test_read_cached_bytes_with_and_mutation() {
        let _lock = reset_cache();
        let test_dir = tempfile::tempdir().unwrap();
        let file_path = test_dir.path().join("counter");
        std::fs::write(&file_path, "123456789012\n").unwrap();
        let path_str = file_path.to_str().unwrap();

        assert_eq!(read_cached_u64(path_str), Some(123_456_789_012));

        // Update file contents; cached handle read must reflect updated value
        std::fs::write(&file_path, "987654321098\n").unwrap();
        assert_eq!(read_cached_u64(path_str), Some(987_654_321_098));

        let byte_len = read_cached_bytes_with(path_str, |b| b.len()).unwrap();
        assert_eq!(byte_len, "987654321098\n".len());
    }

    #[test]
    fn test_read_cached_bytes_with_proc_multichunk() {
        let _lock = reset_cache();
        let test_dir = tempfile::tempdir().unwrap();
        let proc_dir = test_dir.path().join("proc");
        std::fs::create_dir_all(&proc_dir).unwrap();
        let file_path = proc_dir.join("interrupts");
        let big: String = (0..300)
            .map(|i| format!("{:3}: 10 20 30 40 ipcc 393216 glink\n", i))
            .collect();
        std::fs::write(&file_path, &big).unwrap();
        let path_str = file_path.to_str().unwrap();

        let len1 = read_cached_bytes_with(path_str, |b| b.len()).unwrap();
        assert_eq!(len1, big.len());
        let len2 = read_cached_bytes_with(path_str, |b| b.len()).unwrap();
        assert_eq!(len2, big.len());
    }

    fn cached_keys() -> Vec<String> {
        let guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let mut keys: Vec<String> = guard
            .as_ref()
            .map(|state| state.files.keys().cloned().collect())
            .unwrap_or_default();
        keys.sort();
        keys
    }

    fn set_max_files(max: usize) {
        let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        guard.get_or_insert_with(CacheState::new).max_files = max;
    }

    fn write_nodes(dir: &Path, names: &[&str]) -> Vec<String> {
        names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let path = dir.join(name);
                std::fs::write(&path, format!("{}\n", i + 1)).unwrap();
                path.to_str().unwrap().to_string()
            })
            .collect()
    }

    #[test]
    fn test_open_handles_capped_at_max_cached_files() {
        let _lock = reset_cache();
        let test_dir = tempfile::tempdir().unwrap();
        let total = MAX_CACHED_FILES + 5;
        for i in 0..total {
            let path = test_dir.path().join(format!("node{i}"));
            std::fs::write(&path, format!("{i}\n")).unwrap();
            assert_eq!(read_cached_u32(path.to_str().unwrap()), Some(i as u32));
        }
        let keys = cached_keys();
        assert_eq!(keys.len(), MAX_CACHED_FILES);
        // The 5 least recently used (the first 5 read) were closed.
        for i in 0..5 {
            let path = test_dir.path().join(format!("node{i}"));
            assert!(!keys.contains(&path.to_str().unwrap().to_string()));
        }
        reset_file_cache();
    }

    #[test]
    fn test_eviction_closes_least_recently_used() {
        let _lock = reset_cache();
        set_max_files(3);
        let test_dir = tempfile::tempdir().unwrap();
        let p = write_nodes(test_dir.path(), &["a", "b", "c", "d"]);

        assert_eq!(read_cached_u32(&p[0]), Some(1));
        assert_eq!(read_cached_u32(&p[1]), Some(2));
        assert_eq!(read_cached_u32(&p[2]), Some(3));
        // Use `a` again: `b` is now the least recently used.
        assert_eq!(read_cached_u32(&p[0]), Some(1));
        assert_eq!(read_cached_u32(&p[3]), Some(4));

        let mut expected = vec![p[0].clone(), p[2].clone(), p[3].clone()];
        expected.sort();
        assert_eq!(cached_keys(), expected);
    }

    #[test]
    fn test_reopen_after_eviction_reads_current_value() {
        let _lock = reset_cache();
        set_max_files(2);
        let test_dir = tempfile::tempdir().unwrap();
        let p = write_nodes(test_dir.path(), &["a", "b", "c"]);

        assert_eq!(read_cached_u32(&p[0]), Some(1));
        assert_eq!(read_cached_u32(&p[1]), Some(2));
        assert_eq!(read_cached_u32(&p[2]), Some(3));
        assert!(!cached_keys().contains(&p[0]));

        std::fs::write(&p[0], "41\n").unwrap();
        assert_eq!(read_cached_u32(&p[0]), Some(41));
        assert!(cached_keys().contains(&p[0]));
        // Re-opening `a` evicted `b`, the least recently used.
        assert!(!cached_keys().contains(&p[1]));
        assert_eq!(read_cached_u32(&p[1]), Some(2));
    }

    #[test]
    fn test_negative_entries_purged_after_ttl_and_capped() {
        let base = Instant::now();
        let kind = std::io::ErrorKind::NotFound;
        let mut map = NegativeMap::new();

        insert_negative(&mut map, "/sys/old", kind, base, MAX_NEGATIVE_ENTRIES);
        insert_negative(
            &mut map,
            "/sys/recent",
            kind,
            base + Duration::from_secs(3),
            MAX_NEGATIVE_ENTRIES,
        );
        // 6 s after `old`, 3 s after `recent`: only `old` has expired.
        insert_negative(
            &mut map,
            "/sys/new",
            kind,
            base + Duration::from_secs(6),
            MAX_NEGATIVE_ENTRIES,
        );
        assert!(!map.contains_key("/sys/old"));
        assert!(map.contains_key("/sys/recent"));
        assert!(map.contains_key("/sys/new"));

        // At the cap the oldest entry is dropped.
        let mut map = NegativeMap::new();
        for i in 0..4u64 {
            let path = format!("/sys/missing{i}");
            insert_negative(&mut map, &path, kind, base + Duration::from_millis(i), 3);
        }
        assert_eq!(map.len(), 3);
        assert!(!map.contains_key("/sys/missing0"));
        assert!(map.contains_key("/sys/missing3"));

        // The real cap holds.
        let mut map = NegativeMap::new();
        for i in 0..(MAX_NEGATIVE_ENTRIES as u64 + 10) {
            let path = format!("/sys/missing{i}");
            insert_negative(
                &mut map,
                &path,
                kind,
                base + Duration::from_micros(i),
                MAX_NEGATIVE_ENTRIES,
            );
        }
        assert_eq!(map.len(), MAX_NEGATIVE_ENTRIES);
    }

    #[test]
    fn test_scratch_buffer_shrinks_after_large_read() {
        let _lock = reset_cache();
        let test_dir = tempfile::tempdir().unwrap();
        let proc_dir = test_dir.path().join("proc");
        std::fs::create_dir_all(&proc_dir).unwrap();
        let file_path = proc_dir.join("big");
        let big: Vec<u8> = (0..(1536 * 1024)).map(|i| b'a' + (i % 26) as u8).collect();
        std::fs::write(&file_path, &big).unwrap();
        let path_str = file_path.to_str().unwrap();

        let scratch_capacity = || {
            let guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().unwrap().scratch.capacity()
        };

        for _ in 0..2 {
            let same = read_cached_bytes_with(path_str, |b| b == big.as_slice()).unwrap();
            assert!(same);
            let cap = scratch_capacity();
            assert!(cap <= SCRATCH_SHRINK_ABOVE, "scratch kept {cap} B");
            assert!(cap >= SCRATCH_SHRINK_TO);
        }

        // A buffer below the threshold is kept as it is.
        let small_path = proc_dir.join("small");
        std::fs::write(&small_path, vec![b'x'; 200 * 1024]).unwrap();
        let len = read_cached_bytes_with(small_path.to_str().unwrap(), |b| b.len()).unwrap();
        assert_eq!(len, 200 * 1024);
        assert!(scratch_capacity() >= 200 * 1024);
    }
}
