// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 Piotr Błażejewicz and contributors

use crate::summary::SummaryAccumulator;
use crate::{EdgePlatform, ProcessLifecycleEvent, TickContext};
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Drift-compensated cadence loop controller.
#[derive(Debug)]
pub struct NextTick {
    next_tick: Instant,
    interval: Duration,
}

impl NextTick {
    pub fn new(interval: Duration) -> Self {
        Self {
            next_tick: Instant::now(),
            interval,
        }
    }

    /// Sleep until scheduled next tick time (compensating for execution drift).
    pub fn wait_and_advance(&mut self) -> Duration {
        self.next_tick += self.interval;
        let now = Instant::now();
        if self.next_tick > now {
            let to_sleep = self.next_tick - now;
            std::thread::sleep(to_sleep);
            to_sleep
        } else {
            self.next_tick = now;
            Duration::ZERO
        }
    }
}

/// Reads and atomically truncates a `--mark-file`, returning joined non-empty lines.
pub fn consume_mark_file(mark_path: &Path) -> Option<String> {
    let resolved = crate::file_cache::resolve_sysfs_path(mark_path);
    if let Ok(content) = std::fs::read_to_string(&resolved) {
        let lines: Vec<&str> = content
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect();
        if !lines.is_empty() {
            let marker = lines.join(" | ");
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&resolved);
            return Some(marker);
        }
    }
    None
}

/// Process lifecycle event tracker emitting `started` and `exited` events.
#[derive(Debug, Default)]
pub struct ProcessTracker {
    prev_pids: HashMap<u32, String>,
    first_run: bool,
}

impl ProcessTracker {
    pub fn new() -> Self {
        Self {
            prev_pids: HashMap::new(),
            first_run: true,
        }
    }

    pub fn update(
        &mut self,
        curr_processes: &[(u32, String)],
        timestamp_unix_ms: u64,
    ) -> Vec<ProcessLifecycleEvent> {
        let mut curr_map = HashMap::with_capacity(curr_processes.len());
        for (pid, name) in curr_processes {
            curr_map.insert(*pid, name.clone());
        }

        let mut events = Vec::new();
        if !self.first_run {
            for (&pid, name) in &curr_map {
                if !self.prev_pids.contains_key(&pid) {
                    events.push(ProcessLifecycleEvent {
                        event: "started".into(),
                        pid,
                        name: name.clone(),
                        timestamp_unix_ms,
                    });
                }
            }
            for (&pid, name) in &self.prev_pids {
                if !curr_map.contains_key(&pid) {
                    events.push(ProcessLifecycleEvent {
                        event: "exited".into(),
                        pid,
                        name: name.clone(),
                        timestamp_unix_ms,
                    });
                }
            }
            events.sort_by(|a, b| (a.event.as_ref(), a.pid).cmp(&(b.event.as_ref(), b.pid)));
        } else {
            self.first_run = false;
        }

        self.prev_pids = curr_map;
        events
    }

    pub fn reset(&mut self) {
        self.prev_pids.clear();
        self.first_run = true;
    }
}

/// Raw CPU stats tick counters from `/proc/stat` or OS counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RawCpuStats {
    pub user: u64,
    pub nice: u64,
    pub system: u64,
    pub idle: u64,
    pub iowait: u64,
    pub irq: u64,
    pub softirq: u64,
}

/// Compute interval delta CPU percentages from current and previous tick counters.
/// Attributes hardware/software interrupts to `system_pct` so all components sum to 100.0%.
pub fn compute_cpu_pct_from_stats(
    curr: &RawCpuStats,
    prev: Option<&RawCpuStats>,
) -> (f64, f64, f64, f64) {
    let (d_user, d_nice, d_system, d_idle, d_iowait, d_irq, d_softirq) = match prev {
        Some(p) => (
            curr.user.saturating_sub(p.user),
            curr.nice.saturating_sub(p.nice),
            curr.system.saturating_sub(p.system),
            curr.idle.saturating_sub(p.idle),
            curr.iowait.saturating_sub(p.iowait),
            curr.irq.saturating_sub(p.irq),
            curr.softirq.saturating_sub(p.softirq),
        ),
        None => (
            curr.user,
            curr.nice,
            curr.system,
            curr.idle,
            curr.iowait,
            curr.irq,
            curr.softirq,
        ),
    };

    let total_delta = d_user + d_nice + d_system + d_idle + d_iowait + d_irq + d_softirq;
    if total_delta == 0 {
        return (0.0, 0.0, 0.0, 100.0);
    }

    let total = total_delta as f64;
    let user_pct = ((d_user + d_nice) as f64 / total) * 100.0;
    let system_pct = ((d_system + d_irq + d_softirq) as f64 / total) * 100.0;
    let iowait_pct = (d_iowait as f64 / total) * 100.0;
    let idle_pct = (d_idle as f64 / total) * 100.0;

    (user_pct, system_pct, iowait_pct, idle_pct)
}

/// Configuration options for continuous NDJSON streaming.
#[derive(Debug, Clone)]
pub struct StreamOptions {
    pub interval_ms: u64,
    pub tracked_patterns: Vec<String>,
    pub include_threads: bool,
    pub duration_secs: Option<u64>,
    pub summary: bool,
    pub mark_file: Option<String>,
    pub active_threshold_pct: f32,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self {
            interval_ms: 200,
            tracked_patterns: Vec::new(),
            include_threads: false,
            duration_secs: None,
            summary: false,
            mark_file: None,
            active_threshold_pct: 50.0,
        }
    }
}

/// Run continuous NDJSON telemetry streaming for an `EdgePlatform`.
pub fn run_stream<P: EdgePlatform, W: Write, F: FnMut() -> bool>(
    platform: &mut P,
    opts: &StreamOptions,
    mut out: W,
    mut should_terminate: F,
) -> SummaryAccumulator {
    let interval = Duration::from_millis(opts.interval_ms.max(20));
    let mut next_tick = NextTick::new(interval);
    let mut last_tick_time = Instant::now();
    let start_run_time = Instant::now();
    let mut tracker = ProcessTracker::new();
    let mut accumulator = SummaryAccumulator::default();

    let mut first_iteration = true;
    let mut tick_index = 0usize;
    let mut json_buf = Vec::with_capacity(8192);

    loop {
        if should_terminate() {
            break;
        }

        if let Some(dur) = opts.duration_secs {
            if start_run_time.elapsed().as_secs() >= dur {
                break;
            }
        }

        let tick_section = crate::prof::section("tick");
        let now = Instant::now();
        let elapsed_ms = if first_iteration {
            opts.interval_ms.max(20) as f64
        } else {
            now.duration_since(last_tick_time).as_secs_f64() * 1000.0
        };
        last_tick_time = now;

        let marker = opts
            .mark_file
            .as_ref()
            .and_then(|p| consume_mark_file(Path::new(p)));

        if marker
            .as_deref()
            .map(|m| m.trim() == "STREAM_END" || m.contains("STREAM_END"))
            .unwrap_or(false)
        {
            break;
        }

        let mut ctx = TickContext {
            interval_ms: Some((elapsed_ms * 10.0).round() / 10.0),
            marker,
            events: Vec::new(),
            tracked_patterns: opts.tracked_patterns.clone(),
            include_threads: opts.include_threads,
            tick_index,
            elapsed_run_secs: start_run_time.elapsed().as_secs_f64(),
        };

        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let now_unix_ms = now_unix.as_millis() as u64;

        let mut snapshot = crate::prof::time("collect", || platform.collect_snapshot(&ctx));
        {
            let _s = crate::prof::section("events");
            let curr_procs = platform.current_tracked_processes(&snapshot);
            ctx.events = tracker.update(&curr_procs, now_unix_ms);
            if !ctx.events.is_empty() {
                platform.attach_events(&mut snapshot, std::mem::take(&mut ctx.events));
            }
        }

        if opts.summary {
            let _s = crate::prof::section("summary");
            let sample = platform.extract_summary_sample(&snapshot, opts.active_threshold_pct);
            accumulator.record_sample(&sample);
        }

        {
            let _s = crate::prof::section("emit");
            json_buf.clear();
            if serde_json::to_writer(&mut json_buf, &snapshot).is_ok() {
                json_buf.push(b'\n');
                let _ = out.write_all(&json_buf);
                let _ = out.flush();
            }
        }
        drop(tick_section);
        crate::prof::tick();

        first_iteration = false;
        tick_index += 1;
        next_tick.wait_and_advance();
    }

    crate::prof::flush();
    accumulator
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_cpu_pct_from_stats_sums_to_100() {
        let t1 = RawCpuStats {
            user: 10000,
            nice: 500,
            system: 2000,
            idle: 80000,
            iowait: 100,
            irq: 50,
            softirq: 20,
        };
        let (u1, s1, io1, id1) = compute_cpu_pct_from_stats(&t1, None);
        let sum1 = u1 + s1 + io1 + id1;
        assert!(
            (sum1 - 100.0).abs() < 1e-4,
            "Initial tick must sum to 100.0%: {}",
            sum1
        );

        let t2 = RawCpuStats {
            user: 10600,
            nice: 500,
            system: 2300,
            idle: 80800,
            iowait: 150,
            irq: 90,
            softirq: 40,
        };
        let (u2, s2, io2, id2) = compute_cpu_pct_from_stats(&t2, Some(&t1));
        let sum2 = u2 + s2 + io2 + id2;
        assert!(
            (sum2 - 100.0).abs() < 1e-4,
            "Interval delta must sum to 100.0%: {}",
            sum2
        );

        let (u0, s0, io0, id0) = compute_cpu_pct_from_stats(&t2, Some(&t2));
        assert_eq!((u0, s0, io0, id0), (0.0, 0.0, 0.0, 100.0));
    }

    #[test]
    fn test_process_tracker_lifecycle() {
        let mut tracker = ProcessTracker::new();

        // Tick 1: Initial baseline
        let procs1 = vec![(100, "daemon".to_string()), (101, "worker".to_string())];
        let events1 = tracker.update(&procs1, 1000);
        assert!(events1.is_empty(), "First tick should not emit events");

        // Tick 2: worker exited, server started
        let procs2 = vec![(100, "daemon".to_string()), (102, "server".to_string())];
        let events2 = tracker.update(&procs2, 2000);
        assert_eq!(events2.len(), 2);
        assert_eq!(events2[0].event, "exited");
        assert_eq!(events2[0].pid, 101);
        assert_eq!(events2[1].event, "started");
        assert_eq!(events2[1].pid, 102);

        // Tick 3: No change
        let events3 = tracker.update(&procs2, 3000);
        assert!(events3.is_empty());
    }

    #[test]
    fn test_consume_mark_file() {
        let tmp = tempfile::tempdir().unwrap();
        let mark_path = tmp.path().join("test.mark");

        // Non-existent mark file returns None
        assert_eq!(consume_mark_file(&mark_path), None);

        // Written mark file returns content and truncates atomically
        std::fs::write(&mark_path, "prefill_start\nsecond_label\n").unwrap();
        let consumed = consume_mark_file(&mark_path);
        assert_eq!(consumed, Some("prefill_start | second_label".to_string()));

        // Subsequent read returns None because file was truncated
        assert_eq!(consume_mark_file(&mark_path), None);
    }

    #[test]
    fn test_next_tick_cadence() {
        let mut cadence = NextTick::new(Duration::from_millis(10));
        let slept = cadence.wait_and_advance();
        assert!(slept <= Duration::from_millis(50));
    }

    #[test]
    fn test_process_tracker_reset() {
        let mut tracker = ProcessTracker::new();
        let procs = vec![(10, "app".to_string())];
        assert!(tracker.update(&procs, 100).is_empty());
        tracker.reset();
        // After reset, next update is again treated as first run
        assert!(tracker.update(&procs, 200).is_empty());
    }

    #[test]
    fn test_consume_mark_file_whitespace_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let mark_path = tmp.path().join("whitespace.mark");
        std::fs::write(&mark_path, "   \n\n\t  \n").unwrap();
        assert_eq!(consume_mark_file(&mark_path), None);
    }

    #[test]
    fn test_run_stream_with_mock_platform() {
        use crate::{AiDiagnostics, PlatformMetadata, SchemaField, SummarySample};
        use serde::{Deserialize, Serialize};

        #[derive(Debug, Clone, Serialize, Deserialize)]
        struct TestSnap {
            pub tick: usize,
        }

        struct StreamTestPlatform {
            meta: PlatformMetadata,
            count: usize,
        }

        impl EdgePlatform for StreamTestPlatform {
            type Snapshot = TestSnap;
            fn metadata(&self) -> &PlatformMetadata {
                &self.meta
            }
            fn collect_snapshot(&mut self, ctx: &TickContext) -> Self::Snapshot {
                self.count += 1;
                TestSnap {
                    tick: ctx.tick_index,
                }
            }
            fn extract_summary_sample(&self, _s: &Self::Snapshot, _t: f32) -> SummarySample {
                SummarySample::default()
            }
            fn extract_diagnostics(&self, _s: &Self::Snapshot) -> AiDiagnostics {
                AiDiagnostics::default()
            }
            fn schema_json(&self) -> &'static str {
                "{}"
            }
            fn schema_fields(&self) -> &'static [SchemaField] {
                &[]
            }
            fn format_oneshot(&self, _s: &Self::Snapshot) -> String {
                String::new()
            }
        }

        let mut platform = StreamTestPlatform {
            meta: PlatformMetadata {
                binary_name: "test",
                board_name: "test",
                description: "test",
                version: "0.1",
                default_idle_baseline_w: 10.0,
                default_stream_interval_ms: 20,
                mcp_server_name: "test",
                mcp_scheme: "test",
                default_mark_file: "/tmp/test",
                accelerator_name: "test",
            },
            count: 0,
        };

        let opts = StreamOptions {
            interval_ms: 20,
            tracked_patterns: vec![],
            include_threads: false,
            duration_secs: None,
            summary: true,
            mark_file: None,
            active_threshold_pct: 50.0,
        };

        let mut out = Vec::new();
        let mut loop_count = 0;
        let accumulator = run_stream(&mut platform, &opts, &mut out, || {
            loop_count += 1;
            loop_count > 3
        });

        assert_eq!(accumulator.total_samples, 3);
        assert_eq!(platform.count, 3);
        let out_str = String::from_utf8(out).unwrap();
        assert!(out_str.contains("\"tick\":0"));
        assert!(out_str.contains("\"tick\":1"));
        assert!(out_str.contains("\"tick\":2"));
    }

    /// A platform whose tracked process list is scripted per tick.
    struct ScriptedPlatform {
        meta: crate::PlatformMetadata,
        ticks: Vec<Vec<(u32, String)>>,
        tick: usize,
    }

    #[derive(serde::Serialize, serde::Deserialize)]
    struct ScriptedSnapshot {
        procs: Vec<(u32, String)>,
        events: Vec<crate::ProcessLifecycleEvent>,
    }

    impl crate::EdgePlatform for ScriptedPlatform {
        type Snapshot = ScriptedSnapshot;
        fn metadata(&self) -> &crate::PlatformMetadata {
            &self.meta
        }
        fn collect_snapshot(&mut self, _ctx: &crate::TickContext) -> ScriptedSnapshot {
            let procs = self.ticks.get(self.tick).cloned().unwrap_or_default();
            self.tick += 1;
            ScriptedSnapshot {
                procs,
                events: Vec::new(),
            }
        }
        fn extract_summary_sample(&self, _s: &ScriptedSnapshot, _t: f32) -> crate::SummarySample {
            crate::SummarySample::default()
        }
        fn extract_diagnostics(&self, _s: &ScriptedSnapshot) -> crate::AiDiagnostics {
            crate::AiDiagnostics::default()
        }
        fn schema_json(&self) -> &'static str {
            "{}"
        }
        fn schema_fields(&self) -> &'static [crate::SchemaField] {
            &[]
        }
        fn format_oneshot(&self, _s: &ScriptedSnapshot) -> String {
            String::new()
        }
        fn current_tracked_processes(&self, s: &ScriptedSnapshot) -> Vec<(u32, String)> {
            s.procs.clone()
        }
        fn attach_events(
            &self,
            s: &mut ScriptedSnapshot,
            events: Vec<crate::ProcessLifecycleEvent>,
        ) {
            s.events = events;
        }
    }

    #[test]
    fn test_run_stream_writes_lifecycle_events() {
        let llama = (42, "llama-server".to_string());
        let mut platform = ScriptedPlatform {
            meta: crate::PlatformMetadata {
                binary_name: "testtop",
                board_name: "Mock Board",
                description: "Mock Monitor",
                version: "0.1.0",
                default_idle_baseline_w: 10.0,
                default_stream_interval_ms: 20,
                mcp_server_name: "testtop-mcp",
                mcp_scheme: "testtop",
                default_mark_file: "/tmp/mock.mark",
                accelerator_name: "Mock NPU",
            },
            ticks: vec![vec![], vec![llama.clone()], vec![llama], vec![]],
            tick: 0,
        };
        let opts = StreamOptions {
            interval_ms: 20,
            ..StreamOptions::default()
        };
        let mut out = Vec::new();
        let mut ticks = 0;
        run_stream(&mut platform, &opts, &mut out, || {
            ticks += 1;
            ticks > 4
        });
        let lines: Vec<serde_json::Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let events: Vec<String> = lines
            .iter()
            .map(|l| {
                l["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|e| format!("{}:{}", e["event"].as_str().unwrap(), e["pid"]))
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .collect();
        assert_eq!(events, vec!["", "started:42", "", "exited:42"]);
    }
}
