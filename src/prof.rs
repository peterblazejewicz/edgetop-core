// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 Piotr Błażejewicz and contributors

//! Optional per-section CPU-time profiling, switched on by the `EDGETOP_PROF` environment variable.
//!
//! ```
//! let _tick = edgetop_core::prof::section("tick");
//! let n = edgetop_core::prof::time("collect", || 2 + 2);
//! # assert_eq!(n, 4);
//! ```
//!
//! Off (the default, and always on targets other than Linux), a section costs one relaxed atomic
//! load: no clock read, no allocation, no lock. On, each section reads the thread CPU clock
//! (`CLOCK_THREAD_CPUTIME_ID`, a syscall) and the monotonic clock at its start and at its end,
//! and adds the differences to the totals of its path. Sections nest: the path of a section is
//! the names of the open sections of its thread, joined by `/` (`tick/collect/gpu`).
//!
//! - `EDGETOP_PROF=1` (or `stderr`) writes to stderr; `0`, `off` or an empty value is off; any
//!   other value is a file path, opened for append.
//! - `EDGETOP_PROF_EVERY=N` (default 10): dump after every `N` [`tick`]s. The stream loop ticks
//!   once per snapshot, the MCP servers once per request. [`flush`] dumps the rest at exit.
//!
//! Each dump is one JSON line with the totals of the window since the previous dump:
//!
//! ```text
//! {"edgetop_prof":1,"pid":4242,"seq":0,"ticks":10,"wall_us":10012345,"proc_cpu_us":120345,
//!  "sections":{"tick":{"depth":0,"n":10,"cpu_us":118000,"wall_us":131000},
//!              "tick/collect":{"depth":1,"n":10,"cpu_us":101000,"wall_us":112000}}}
//! ```
//!
//! `proc_cpu_us` is the CPU time of the whole process over the window (`CLOCK_PROCESS_CPUTIME_ID`);
//! the dump itself runs outside every section, so it shows there only.
//! `ventop-ai/docs/experiments/tools/profsum.py` turns the lines into per-tick medians and means.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU8, Ordering};

/// Environment variable that switches profiling on and names the output.
pub const ENV_VAR: &str = "EDGETOP_PROF";
/// Environment variable with the number of ticks per dump.
pub const ENV_EVERY: &str = "EDGETOP_PROF_EVERY";
/// Ticks per dump when [`ENV_EVERY`] is not set.
pub const DEFAULT_EVERY: u64 = 10;

const UNSET: u8 = 0;
const OFF: u8 = 1;
const ON: u8 = 2;

static STATE: AtomicU8 = AtomicU8::new(UNSET);

/// True when profiling is on. The environment is read once, at the first call.
#[inline]
pub fn enabled() -> bool {
    match STATE.load(Ordering::Relaxed) {
        OFF => false,
        ON => true,
        _ => init(),
    }
}

#[cold]
fn init() -> bool {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        #[cfg(target_os = "linux")]
        let on = imp::install_from_env();
        #[cfg(not(target_os = "linux"))]
        let on = false;
        STATE.store(if on { ON } else { OFF }, Ordering::Relaxed);
    });
    STATE.load(Ordering::Relaxed) == ON
}

/// A timed section; its time is recorded when it is dropped. Create it with [`section`].
#[must_use = "a section measures until it is dropped"]
pub struct Section {
    #[cfg(target_os = "linux")]
    start: Option<imp::Start>,
}

/// Start a section named `name` (a short identifier: no `/`). It ends when the guard is dropped.
#[inline]
pub fn section(name: &'static str) -> Section {
    #[cfg(target_os = "linux")]
    {
        Section {
            start: if enabled() {
                Some(imp::start(name))
            } else {
                None
            },
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = name;
        Section {}
    }
}

/// Run `f` inside a section named `name`.
#[inline]
pub fn time<R>(name: &'static str, f: impl FnOnce() -> R) -> R {
    let _section = section(name);
    f()
}

#[cfg(target_os = "linux")]
impl Drop for Section {
    #[inline]
    fn drop(&mut self) {
        if let Some(start) = self.start.take() {
            imp::finish(start);
        }
    }
}

/// One unit of work is done (a stream tick, an MCP request); dumps every [`ENV_EVERY`] ticks.
#[inline]
pub fn tick() {
    if enabled() {
        #[cfg(target_os = "linux")]
        imp::tick();
    }
}

/// Dump what was recorded since the last dump (call at exit).
pub fn flush() {
    if enabled() {
        #[cfg(target_os = "linux")]
        imp::flush();
    }
}

/// Totals of one section path.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SectionTotals {
    pub count: u64,
    pub cpu_ns: u64,
    pub wall_ns: u64,
}

/// Header fields of one dump line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DumpHeader {
    pub pid: u32,
    pub seq: u64,
    pub ticks: u64,
    pub wall_ns: u64,
    pub proc_cpu_ns: u64,
}

#[derive(Debug, Clone)]
struct Entry {
    path: Vec<&'static str>,
    totals: SectionTotals,
}

/// Per-path totals of a window: count, CPU and wall time.
#[derive(Debug, Clone, Default)]
pub struct Profile {
    entries: Vec<Entry>,
}

impl Profile {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one run of the section at `path` (outermost name first).
    pub fn record(&mut self, path: &[&'static str], cpu_ns: u64, wall_ns: u64) {
        let idx = match self.entries.iter().position(|e| e.path == path) {
            Some(i) => i,
            None => {
                self.entries.push(Entry {
                    path: path.to_vec(),
                    totals: SectionTotals::default(),
                });
                self.entries.len() - 1
            }
        };
        let totals = &mut self.entries[idx].totals;
        totals.count += 1;
        totals.cpu_ns = totals.cpu_ns.saturating_add(cpu_ns);
        totals.wall_ns = totals.wall_ns.saturating_add(wall_ns);
    }

    /// Totals of the path written as `a/b/c`; `None` if it never ran in this window.
    pub fn get(&self, path: &str) -> Option<SectionTotals> {
        self.entries
            .iter()
            .find(|e| e.totals.count > 0 && e.path.iter().copied().eq(path.split('/')))
            .map(|e| e.totals)
    }

    /// True when no section ran in this window.
    pub fn is_empty(&self) -> bool {
        self.entries.iter().all(|e| e.totals.count == 0)
    }

    /// Start a new window. The paths are kept, so a steady loop does not allocate again.
    pub fn reset(&mut self) {
        for e in &mut self.entries {
            e.totals = SectionTotals::default();
        }
    }

    /// Append one dump line (no trailing newline): the header, then the sections that ran,
    /// sorted by path so that a parent comes before its children.
    pub fn write_json_line(&mut self, out: &mut String, header: &DumpHeader) {
        self.entries.sort_by(|a, b| a.path.cmp(&b.path));
        let _ = write!(
            out,
            "{{\"edgetop_prof\":1,\"pid\":{},\"seq\":{},\"ticks\":{},\"wall_us\":{},\"proc_cpu_us\":{},\"sections\":{{",
            header.pid,
            header.seq,
            header.ticks,
            header.wall_ns / 1000,
            header.proc_cpu_ns / 1000
        );
        let mut first = true;
        for e in self.entries.iter().filter(|e| e.totals.count > 0) {
            if !first {
                out.push(',');
            }
            first = false;
            out.push('"');
            for (i, name) in e.path.iter().enumerate() {
                if i > 0 {
                    out.push('/');
                }
                push_json_escaped(out, name);
            }
            let _ = write!(
                out,
                "\":{{\"depth\":{},\"n\":{},\"cpu_us\":{},\"wall_us\":{}}}",
                e.path.len() - 1,
                e.totals.count,
                e.totals.cpu_ns / 1000,
                e.totals.wall_ns / 1000
            );
        }
        out.push_str("}}");
    }
}

fn push_json_escaped(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
}

/// Where the dumps go, from the value of [`ENV_VAR`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    Off,
    Stderr,
    File(std::path::PathBuf),
}

impl Output {
    /// Parse the value of [`ENV_VAR`] (`None` when it is not set).
    pub fn parse(value: Option<&std::ffi::OsStr>) -> Self {
        let Some(value) = value else {
            return Output::Off;
        };
        match value.to_str().map(str::trim) {
            Some("" | "0" | "off" | "false" | "no") => Output::Off,
            Some("1" | "on" | "true" | "yes" | "stderr") => Output::Stderr,
            _ => Output::File(std::path::PathBuf::from(value)),
        }
    }
}

/// Ticks per dump from the value of [`ENV_EVERY`]: a positive integer, else [`DEFAULT_EVERY`].
pub fn parse_every(value: Option<&std::ffi::OsStr>) -> u64 {
    value
        .and_then(|v| v.to_str())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_EVERY)
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{DumpHeader, Output, Profile};
    use std::cell::RefCell;
    use std::io::Write;
    use std::sync::Mutex;
    use std::time::Instant;

    pub(super) struct Start {
        depth: usize,
        cpu_ns: u64,
        wall: Instant,
    }

    enum Sink {
        Stderr,
        File(std::fs::File),
    }

    struct Recorder {
        profile: Profile,
        sink: Sink,
        every: u64,
        ticks: u64,
        seq: u64,
        window_wall: Instant,
        window_proc_cpu_ns: u64,
        line: String,
    }

    static RECORDER: Mutex<Option<Recorder>> = Mutex::new(None);

    thread_local! {
        static STACK: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
    }

    fn clock_ns(clock: libc::clockid_t) -> u64 {
        // SAFETY: `timespec` is a plain C struct; all-zero bytes are a valid value.
        let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
        // SAFETY: `ts` is a valid, writable `timespec`; `clock_gettime` only writes to it.
        if unsafe { libc::clock_gettime(clock, &mut ts) } != 0 {
            return 0;
        }
        (ts.tv_sec as u64)
            .wrapping_mul(1_000_000_000)
            .wrapping_add(ts.tv_nsec as u64)
    }

    fn thread_cpu_ns() -> u64 {
        clock_ns(libc::CLOCK_THREAD_CPUTIME_ID)
    }

    fn process_cpu_ns() -> u64 {
        clock_ns(libc::CLOCK_PROCESS_CPUTIME_ID)
    }

    /// Read the environment; on success the recorder is installed and `true` is returned.
    pub(super) fn install_from_env() -> bool {
        let output = Output::parse(std::env::var_os(super::ENV_VAR).as_deref());
        let sink = match output {
            Output::Off => return false,
            Output::Stderr => Sink::Stderr,
            Output::File(path) => match std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                Ok(f) => Sink::File(f),
                Err(e) => {
                    eprintln!(
                        "[edgetop-prof] cannot open {}: {e}; writing to stderr",
                        path.display()
                    );
                    Sink::Stderr
                }
            },
        };
        let every = super::parse_every(std::env::var_os(super::ENV_EVERY).as_deref());
        let mut guard = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(Recorder {
            profile: Profile::new(),
            sink,
            every,
            ticks: 0,
            seq: 0,
            window_wall: Instant::now(),
            window_proc_cpu_ns: process_cpu_ns(),
            line: String::with_capacity(4096),
        });
        true
    }

    pub(super) fn start(name: &'static str) -> Start {
        let depth = STACK.with_borrow_mut(|stack| {
            stack.push(name);
            stack.len() - 1
        });
        let wall = Instant::now();
        Start {
            depth,
            cpu_ns: thread_cpu_ns(),
            wall,
        }
    }

    pub(super) fn finish(start: Start) {
        let cpu_ns = thread_cpu_ns().saturating_sub(start.cpu_ns);
        let wall_ns = start.wall.elapsed().as_nanos() as u64;
        STACK.with_borrow_mut(|stack| {
            if stack.len() > start.depth {
                if let Some(r) = RECORDER.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                    r.profile.record(&stack[..=start.depth], cpu_ns, wall_ns);
                }
                // A guard dropped out of order also closes the sections opened after it.
                stack.truncate(start.depth);
            }
        });
    }

    pub(super) fn tick() {
        let mut guard = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = guard.as_mut() {
            r.ticks += 1;
            if r.ticks >= r.every {
                r.dump();
            }
        }
    }

    pub(super) fn flush() {
        let mut guard = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = guard.as_mut() {
            if r.ticks > 0 || !r.profile.is_empty() {
                r.dump();
            }
        }
    }

    impl Recorder {
        fn dump(&mut self) {
            let proc_cpu_now = process_cpu_ns();
            let header = DumpHeader {
                pid: std::process::id(),
                seq: self.seq,
                ticks: self.ticks,
                wall_ns: self.window_wall.elapsed().as_nanos() as u64,
                proc_cpu_ns: proc_cpu_now.saturating_sub(self.window_proc_cpu_ns),
            };
            self.line.clear();
            self.profile.write_json_line(&mut self.line, &header);
            self.line.push('\n');
            let _ = match &mut self.sink {
                Sink::Stderr => std::io::stderr().lock().write_all(self.line.as_bytes()),
                Sink::File(f) => f.write_all(self.line.as_bytes()),
            };
            self.profile.reset();
            self.ticks = 0;
            self.seq += 1;
            self.window_wall = Instant::now();
            self.window_proc_cpu_ns = proc_cpu_now;
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn test_clocks_advance() {
            let cpu0 = super::thread_cpu_ns();
            let mut x = 0u64;
            for i in 0..200_000u64 {
                x = x.wrapping_add(std::hint::black_box(i));
            }
            std::hint::black_box(x);
            assert!(super::thread_cpu_ns() > cpu0);
            assert!(super::process_cpu_ns() > 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn test_profile_aggregates_nested_paths() {
        let mut p = Profile::new();
        p.record(&["tick", "collect", "gpu"], 3_000, 5_000);
        p.record(&["tick", "collect"], 10_000, 20_000);
        p.record(&["tick"], 12_000, 30_000);
        p.record(&["tick", "collect", "gpu"], 1_000, 1_500);
        p.record(&["mcp.request", "collect", "gpu"], 7_000, 7_000);

        assert_eq!(
            p.get("tick/collect/gpu"),
            Some(SectionTotals {
                count: 2,
                cpu_ns: 4_000,
                wall_ns: 6_500
            })
        );
        assert_eq!(p.get("tick").unwrap().count, 1);
        assert_eq!(p.get("mcp.request/collect/gpu").unwrap().cpu_ns, 7_000);
        assert_eq!(p.get("collect/gpu"), None, "paths are full paths");
        assert!(!p.is_empty());

        let mut line = String::new();
        let header = DumpHeader {
            pid: 7,
            seq: 3,
            ticks: 2,
            wall_ns: 2_000_000,
            proc_cpu_ns: 40_000,
        };
        p.write_json_line(&mut line, &header);
        let v: serde_json::Value = serde_json::from_str(&line).expect("valid JSON");
        assert_eq!(v["edgetop_prof"], 1);
        assert_eq!(v["seq"], 3);
        assert_eq!(v["ticks"], 2);
        assert_eq!(v["wall_us"], 2_000);
        assert_eq!(v["proc_cpu_us"], 40);
        let gpu = &v["sections"]["tick/collect/gpu"];
        assert_eq!(gpu["depth"], 2);
        assert_eq!(gpu["n"], 2);
        assert_eq!(gpu["cpu_us"], 4);
        assert_eq!(gpu["wall_us"], 6);
        // Sorted by path: a parent comes before its children.
        let keys: Vec<&str> = v["sections"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let pos = |k: &str| line.find(&format!("\"{k}\"")).unwrap();
        assert!(pos("tick") < pos("tick/collect") && pos("tick/collect") < pos("tick/collect/gpu"));
        assert_eq!(keys.len(), 4);

        // A new window keeps the paths but reports only what ran in it.
        p.reset();
        assert!(p.is_empty());
        assert_eq!(p.get("tick"), None);
        p.record(&["tick"], 1_000, 2_000);
        let mut line = String::new();
        p.write_json_line(&mut line, &DumpHeader::default());
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["sections"].as_object().unwrap().len(), 1);
        assert_eq!(v["sections"]["tick"]["n"], 1);
    }

    #[test]
    fn test_profile_escapes_names() {
        let mut p = Profile::new();
        p.record(&["a\"b\\c"], 0, 0);
        let mut line = String::new();
        p.write_json_line(&mut line, &DumpHeader::default());
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert!(v["sections"].get("a\"b\\c").is_some(), "{line}");
    }

    #[test]
    fn test_output_and_every_parsing() {
        assert_eq!(Output::parse(None), Output::Off);
        for off in ["", "0", "off", " false "] {
            assert_eq!(Output::parse(Some(OsStr::new(off))), Output::Off, "{off:?}");
        }
        for on in ["1", "stderr", "on"] {
            assert_eq!(
                Output::parse(Some(OsStr::new(on))),
                Output::Stderr,
                "{on:?}"
            );
        }
        assert_eq!(
            Output::parse(Some(OsStr::new("/tmp/prof.ndjson"))),
            Output::File("/tmp/prof.ndjson".into())
        );
        assert_eq!(parse_every(None), DEFAULT_EVERY);
        assert_eq!(parse_every(Some(OsStr::new("1"))), 1);
        assert_eq!(parse_every(Some(OsStr::new("0"))), DEFAULT_EVERY);
        assert_eq!(parse_every(Some(OsStr::new("x"))), DEFAULT_EVERY);
    }

    #[test]
    fn test_section_off_records_nothing() {
        // The test process runs without EDGETOP_PROF unless a developer sets it.
        if std::env::var_os(ENV_VAR).is_some() {
            return;
        }
        assert!(!enabled());
        let r = time("off", || 41 + 1);
        assert_eq!(r, 42);
        let _s = section("off");
        tick();
        flush();
    }
}
