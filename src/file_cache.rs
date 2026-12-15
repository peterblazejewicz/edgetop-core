// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 Piotr Błażejewicz and contributors

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

struct CacheState {
    files: HashMap<String, File>,
    scratch: Vec<u8>,
}

/// Global thread-safe sysfs file handle cache with error eviction and rebind recovery.
static CACHE: Mutex<Option<CacheState>> = Mutex::new(None);

/// Negative lookup cache (ENOENT / EACCES) when running against default `/` root.
static NEGATIVE_CACHE: Mutex<Option<HashMap<String, (std::io::ErrorKind, Instant)>>> =
    Mutex::new(None);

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
pub fn read_cached_bytes_with<T>(
    path: &str,
    f: impl FnOnce(&[u8]) -> T,
) -> std::io::Result<T> {
    let resolved = resolve_sysfs_cow(path);
    let until_eof = needs_read_until_eof(resolved.as_ref());
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(|| CacheState {
        files: HashMap::new(),
        scratch: Vec::with_capacity(24 * 1024),
    });

    let mut stack_buf = [0u8; 4096];
    let stack_len = if let Some(file) = state.files.get_mut(resolved.as_ref()) {
        match read_cached_handle(file, until_eof, &mut stack_buf, &mut state.scratch) {
            Ok(len) => len,
            Err(_) => {
                state.files.remove(resolved.as_ref());
                open_fresh_and_cache(
                    state,
                    resolved.as_ref(),
                    until_eof,
                    &mut stack_buf,
                )?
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
        None => Ok(f(&state.scratch)),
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
                    if ts.elapsed().as_millis() < 5000 {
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
                    neg_map.insert(path.to_string(), (e.kind(), Instant::now()));
                }
            }
            return Err(e);
        }
    };
    let stack_len = read_fresh_handle(&mut file, until_eof, stack_buf, &mut state.scratch)?;
    state.files.insert(path.to_string(), file);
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
            let state = guard.get_or_insert_with(|| CacheState {
                files: HashMap::new(),
                scratch: Vec::new(),
            });
            state.files.insert(path_str.to_string(), broken_handle);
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
}
