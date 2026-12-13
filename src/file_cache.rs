// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 Piotr Błażejewicz and contributors

use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

/// Global thread-safe sysfs file handle cache with error eviction and rebind recovery.
static CACHE: Mutex<Option<HashMap<String, File>>> = Mutex::new(None);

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

/// Reads a sysfs or procfs file using a cached file descriptor, rewinding to offset 0 on each read.
pub fn read_cached_file(path: &str) -> std::io::Result<String> {
    let resolved = resolve_sysfs_path(path);
    let resolved_str = resolved.to_string_lossy().to_string();
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);

    match map.entry(resolved_str.clone()) {
        Entry::Occupied(mut entry) => {
            let file = entry.get_mut();
            if file.seek(SeekFrom::Start(0)).is_err() {
                entry.remove();
                return read_fresh_and_cache(map, &resolved_str);
            }
            match read_string(file, needs_read_until_eof(&resolved_str)) {
                Ok(content) => Ok(content),
                Err(_) => {
                    entry.remove();
                    read_fresh_and_cache(map, &resolved_str)
                }
            }
        }
        Entry::Vacant(_) => read_fresh_and_cache(map, &resolved_str),
    }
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

/// procfs files (seq_file) must be read until EOF; see [`read_string`].
fn needs_read_until_eof(path: &str) -> bool {
    path.starts_with("/proc/") || path.contains("/proc/")
}

/// Helper function to open a file fresh, read its contents, and store the descriptor in cache upon success.
fn read_fresh_and_cache(map: &mut HashMap<String, File>, path: &str) -> std::io::Result<String> {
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
    let content = read_string(&mut file, needs_read_until_eof(path))?;
    map.insert(path.to_string(), file);
    Ok(content)
}

/// Reads a sysfs file using cached descriptor and parses as u32.
pub fn read_cached_u32(path: &str) -> Option<u32> {
    read_cached_file(path)
        .ok()
        .and_then(|s| s.trim().parse().ok())
}

/// Reads a sysfs file using cached descriptor and parses as i32.
pub fn read_cached_i32(path: &str) -> Option<i32> {
    read_cached_file(path)
        .ok()
        .and_then(|s| s.trim().parse().ok())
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
                .contains_key(missing_path.to_str().unwrap()));
        }

        let broken_handle = std::fs::OpenOptions::new()
            .write(true)
            .open(&file_path)
            .unwrap();
        {
            let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let map = guard.get_or_insert_with(HashMap::new);
            map.insert(path_str.to_string(), broken_handle);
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
}
