// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 Piotr Błażejewicz and contributors

use crate::{AcceleratorPhase, MarkerIntervalSummary, PlatformMetadata, SummarySample};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt::Write as _;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct StatSummary<T> {
    pub min: T,
    pub median: T,
    pub p90: T,
    pub max: T,
}

pub fn calc_f64_stats(mut values: Vec<f64>) -> Option<StatSummary<f64>> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = values.len();
    let min = values[0];
    let max = values[n - 1];
    let median = values[n * 50 / 100];
    let p90 = values[n * 90 / 100];
    Some(StatSummary {
        min,
        median,
        p90,
        max,
    })
}

pub fn calc_f32_stats(mut values: Vec<f32>) -> Option<StatSummary<f32>> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = values.len();
    let min = values[0];
    let max = values[n - 1];
    let median = values[n * 50 / 100];
    let p90 = values[n * 90 / 100];
    Some(StatSummary {
        min,
        median,
        p90,
        max,
    })
}

pub fn calc_u32_stats(mut values: Vec<u32>) -> Option<StatSummary<u32>> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let n = values.len();
    let min = values[0];
    let max = values[n - 1];
    let median = values[n * 50 / 100];
    let p90 = values[n * 90 / 100];
    Some(StatSummary {
        min,
        median,
        p90,
        max,
    })
}

/// Helper to identify terminal end-of-phase markers (e.g., gen-end, done, stop).
pub fn is_end_marker(label: &str) -> bool {
    let lower = label.to_ascii_lowercase();
    lower.ends_with("-end")
        || lower.ends_with("_end")
        || lower.ends_with(".end")
        || lower.ends_with(" end")
        || lower == "stop"
        || lower == "done"
        || lower == "finish"
        || lower == "exit"
        || lower == "complete"
}

/// The fields of one sample that the marker-interval report reads, without strings.
///
/// A long `--summary` run keeps one of these per tick after the first marker, so it holds only
/// numbers: the tracked process name is an index into
/// [`SummaryAccumulator::tracked_proc_names`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PhaseRecord {
    pub interval_secs: f64,
    pub power_w: Option<f64>,
    pub fan_rpm: Option<u32>,
    pub cpu_big_pct: f32,
    pub cpu_little_pct: f32,
    pub accelerator_phase: AcceleratorPhase,
    pub prompt_tokens_processed: u32,
    pub tokens_decoded: u32,
    pub prompt_tps: Option<f32>,
    pub decode_tps: Option<f32>,
    /// Index into [`SummaryAccumulator::tracked_proc_names`].
    pub tracked_proc: Option<u32>,
    pub tracked_proc_cpu_pct: Option<f32>,
    pub tracked_proc_big_cpu_pct: Option<f32>,
    pub tracked_proc_little_cpu_pct: Option<f32>,
    pub tracked_proc_big_threads: Option<u32>,
    pub tracked_proc_little_threads: Option<u32>,
    pub tracked_proc_rss_mb: Option<u64>,
    pub tracked_proc_eco_qos: Option<bool>,
}

impl PhaseRecord {
    fn from_sample(s: &SummarySample, tracked_proc: Option<u32>) -> Self {
        Self {
            interval_secs: s.interval_secs,
            power_w: s.power_w,
            fan_rpm: s.fan_rpm,
            cpu_big_pct: s.cpu_big_pct,
            cpu_little_pct: s.cpu_little_pct,
            accelerator_phase: s.accelerator_phase,
            prompt_tokens_processed: s.prompt_tokens_processed,
            tokens_decoded: s.tokens_decoded,
            prompt_tps: s.prompt_tps,
            decode_tps: s.decode_tps,
            tracked_proc,
            tracked_proc_cpu_pct: s.tracked_proc_cpu_pct,
            tracked_proc_big_cpu_pct: s.tracked_proc_big_cpu_pct,
            tracked_proc_little_cpu_pct: s.tracked_proc_little_cpu_pct,
            tracked_proc_big_threads: s.tracked_proc_big_threads,
            tracked_proc_little_threads: s.tracked_proc_little_threads,
            tracked_proc_rss_mb: s.tracked_proc_rss_mb,
            tracked_proc_eco_qos: s.tracked_proc_eco_qos,
        }
    }
}

/// Statistical accumulator computing min, median, p90, max percentiles across hardware metrics.
#[derive(Debug, Default)]
pub struct SummaryAccumulator {
    /// One [`PhaseRecord`] per sample from the first marker on, for
    /// [`SummaryAccumulator::compute_marker_intervals`]. Empty while no marker has arrived:
    /// the report never reads samples before the first marker.
    pub phase_records: Vec<PhaseRecord>,
    pub power_watts: Vec<f64>,
    pub fan_rpms: Vec<u32>,
    pub cpu_total: Vec<f32>,
    pub cpu_big: Vec<f32>,
    pub cpu_little: Vec<f32>,
    pub gpu_duty: Vec<f32>,
    pub ram_available_gb: Vec<f64>,
    pub disk_read_mb_s: Vec<f64>,
    pub disk_write_mb_s: Vec<f64>,
    pub disk_util_pct: Vec<f32>,
    pub net_rx_mb_s: Vec<f64>,
    pub net_tx_mb_s: Vec<f64>,
    pub temps: BTreeMap<String, Vec<f32>>,
    pub thermal_status: Option<String>,
    pub prompt_tps: Vec<f32>,
    pub decode_tps: Vec<f32>,
    pub markers: Vec<(String, usize)>,
    pub total_samples: usize,
    pub accelerator_active_samples: usize,
    pub accelerator_active_and_tracked_busy_samples: usize,
    /// Distinct tracked process names, in the order first seen ([`PhaseRecord::tracked_proc`]
    /// is an index into this list).
    pub tracked_proc_names: Vec<String>,
    pub proc_cpu_pcts: Vec<f32>,
    pub proc_big_cpu_pcts: Vec<f32>,
    pub proc_little_cpu_pcts: Vec<f32>,
    pub proc_big_threads: Vec<u32>,
    pub proc_little_threads: Vec<u32>,
    pub proc_rss_mbs: Vec<u64>,
    pub proc_eco_qos_flags: Vec<bool>,
}

impl SummaryAccumulator {
    pub fn record_sample(&mut self, s: &SummarySample) {
        let sample_idx = self.total_samples;
        self.total_samples += 1;

        if let Some(ref m) = s.marker {
            self.markers.push((m.clone(), sample_idx));
        }

        let tracked_proc = s
            .tracked_proc_name
            .as_deref()
            .map(|name| self.tracked_proc_index(name));
        if !self.markers.is_empty() {
            self.phase_records
                .push(PhaseRecord::from_sample(s, tracked_proc));
        }

        if let Some(w) = s.power_w {
            self.power_watts.push(w);
        }
        if let Some(rpm) = s.fan_rpm {
            self.fan_rpms.push(rpm);
        }
        self.cpu_total.push(s.cpu_total_pct);
        self.cpu_big.push(s.cpu_big_pct);
        self.cpu_little.push(s.cpu_little_pct);
        if let Some(duty) = s.gpu_duty_pct {
            self.gpu_duty.push(duty);
        }
        self.ram_available_gb.push(s.ram_available_gb);
        self.disk_read_mb_s.push(s.disk_read_mb_s);
        self.disk_write_mb_s.push(s.disk_write_mb_s);
        self.disk_util_pct.push(s.disk_util_pct);
        self.net_rx_mb_s.push(s.net_rx_mb_s);
        self.net_tx_mb_s.push(s.net_tx_mb_s);

        for (zone, temp) in &s.temps {
            self.temps.entry(zone.clone()).or_default().push(*temp);
        }

        if s.thermal_status.is_some() && self.thermal_status.is_none() {
            self.thermal_status = s.thermal_status.clone();
        }

        if let Some(tps) = s.prompt_tps {
            if tps > 0.0 {
                self.prompt_tps.push(tps);
            }
        }
        if let Some(tps) = s.decode_tps {
            if tps > 0.0 {
                self.decode_tps.push(tps);
            }
        }

        if s.accelerator_active {
            self.accelerator_active_samples += 1;
            if s.tracked_proc_busy {
                self.accelerator_active_and_tracked_busy_samples += 1;
            }
        }

        if let Some(v) = s.tracked_proc_cpu_pct {
            self.proc_cpu_pcts.push(v);
        }
        if let Some(v) = s.tracked_proc_big_cpu_pct {
            self.proc_big_cpu_pcts.push(v);
        }
        if let Some(v) = s.tracked_proc_little_cpu_pct {
            self.proc_little_cpu_pcts.push(v);
        }
        if let Some(v) = s.tracked_proc_big_threads {
            self.proc_big_threads.push(v);
        }
        if let Some(v) = s.tracked_proc_little_threads {
            self.proc_little_threads.push(v);
        }
        if let Some(v) = s.tracked_proc_rss_mb {
            self.proc_rss_mbs.push(v);
        }
        if let Some(v) = s.tracked_proc_eco_qos {
            self.proc_eco_qos_flags.push(v);
        }
    }

    /// Position of `name` in `tracked_proc_names`, added on first sight.
    fn tracked_proc_index(&mut self, name: &str) -> u32 {
        match self.tracked_proc_names.iter().position(|n| n == name) {
            Some(i) => i as u32,
            None => {
                self.tracked_proc_names.push(name.to_string());
                (self.tracked_proc_names.len() - 1) as u32
            }
        }
    }

    pub fn active_accelerator_share_pct(&self) -> f64 {
        if self.total_samples == 0 {
            0.0
        } else {
            (self.accelerator_active_samples as f64 / self.total_samples as f64) * 100.0
        }
    }

    pub fn coactive_share_pct(&self) -> f64 {
        if self.total_samples == 0 {
            0.0
        } else {
            (self.accelerator_active_and_tracked_busy_samples as f64 / self.total_samples as f64)
                * 100.0
        }
    }

    pub fn compute_marker_intervals(&self) -> Vec<MarkerIntervalSummary> {
        let mut intervals = Vec::new();
        if self.markers.is_empty() {
            return intervals;
        }

        // Sample indices are absolute; phase_records[0] is the sample of the first marker.
        let base = self.markers[0].1;
        let records = &self.phase_records;
        let n = base + records.len();
        let phase_at = |idx: usize| records[idx - base].accelerator_phase;

        let mut cur_start = base;

        for i in 0..self.markers.len() {
            let (m_curr_label, _) = &self.markers[i];
            let (next_label, next_idx, is_next_end) = if i + 1 < self.markers.len() {
                let (next_l, next_s) = &self.markers[i + 1];
                (next_l.as_str(), *next_s, is_end_marker(next_l))
            } else {
                ("STREAM_END", n, false)
            };

            let start_idx = cur_start.min(n);
            let end_idx = if is_next_end
                || (next_idx < n
                    && phase_at(next_idx) == AcceleratorPhase::TokenGeneration
                    && (next_idx + 1 >= n
                        || phase_at(next_idx + 1) != AcceleratorPhase::TokenGeneration))
            {
                (next_idx + 1).min(n)
            } else {
                next_idx.min(n)
            };

            cur_start = end_idx;

            let slice = if start_idx < n && end_idx > start_idx {
                &records[start_idx - base..end_idx - base]
            } else {
                &[]
            };

            if slice.is_empty() {
                continue;
            }

            let active_count = slice
                .iter()
                .filter(|s| s.accelerator_phase != AcceleratorPhase::Idle)
                .count();

            if next_label == "STREAM_END" && is_end_marker(m_curr_label) && active_count == 0 {
                continue;
            }

            let duration_secs: f64 = slice.iter().map(|s| s.interval_secs).sum();
            let slice_len = slice.len();

            let slice_power: Vec<f64> = slice.iter().filter_map(|s| s.power_w).collect();
            let median_power_w = calc_f64_stats(slice_power).map(|st| st.median);

            let accelerator_active_pct = if slice_len > 0 {
                (active_count as f64 / slice_len as f64) * 100.0
            } else {
                0.0
            };

            let slice_big: Vec<f32> = slice.iter().map(|s| s.cpu_big_pct).collect();
            let median_cpu_big_pct = calc_f32_stats(slice_big).map(|st| st.median).unwrap_or(0.0);

            let slice_little: Vec<f32> = slice.iter().map(|s| s.cpu_little_pct).collect();
            let median_cpu_little_pct = calc_f32_stats(slice_little)
                .map(|st| st.median)
                .unwrap_or(0.0);

            let prompt_tokens = slice
                .iter()
                .map(|s| s.prompt_tokens_processed)
                .max()
                .unwrap_or(0);
            let decoded_tokens = slice.iter().map(|s| s.tokens_decoded).max().unwrap_or(0);
            let prompt_tps = slice
                .iter()
                .filter_map(|s| s.prompt_tps)
                .max_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let decode_tps = slice
                .iter()
                .filter_map(|s| s.decode_tps)
                .max_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

            let tracked_proc_name = slice
                .iter()
                .find_map(|s| s.tracked_proc)
                .and_then(|i| self.tracked_proc_names.get(i as usize).cloned());

            let slice_proc_cpu: Vec<f32> = slice
                .iter()
                .filter_map(|s| s.tracked_proc_cpu_pct)
                .collect();
            let median_proc_cpu_pct = calc_f32_stats(slice_proc_cpu).map(|st| st.median);

            let slice_proc_big_cpu: Vec<f32> = slice
                .iter()
                .filter_map(|s| s.tracked_proc_big_cpu_pct)
                .collect();
            let median_proc_big_cpu_pct = calc_f32_stats(slice_proc_big_cpu).map(|st| st.median);

            let slice_proc_little_cpu: Vec<f32> = slice
                .iter()
                .filter_map(|s| s.tracked_proc_little_cpu_pct)
                .collect();
            let median_proc_little_cpu_pct =
                calc_f32_stats(slice_proc_little_cpu).map(|st| st.median);

            let slice_proc_big_th: Vec<u32> = slice
                .iter()
                .filter_map(|s| s.tracked_proc_big_threads)
                .collect();
            let median_proc_big_threads = calc_u32_stats(slice_proc_big_th).map(|st| st.median);

            let slice_proc_little_th: Vec<u32> = slice
                .iter()
                .filter_map(|s| s.tracked_proc_little_threads)
                .collect();
            let median_proc_little_threads =
                calc_u32_stats(slice_proc_little_th).map(|st| st.median);

            let slice_proc_rss: Vec<u32> = slice
                .iter()
                .filter_map(|s| s.tracked_proc_rss_mb.map(|m| m as u32))
                .collect();
            let median_proc_rss_mb = calc_u32_stats(slice_proc_rss).map(|st| st.median);

            let proc_eco_qos_detected = slice
                .iter()
                .any(|s| s.tracked_proc_eco_qos.unwrap_or(false));

            let slice_fan: Vec<u32> = slice.iter().filter_map(|s| s.fan_rpm).collect();
            let fan_stats = calc_u32_stats(slice_fan);
            let median_fan_rpm = fan_stats.as_ref().map(|st| st.median);
            let max_fan_rpm = fan_stats.as_ref().map(|st| st.max);

            intervals.push(MarkerIntervalSummary {
                start_marker: m_curr_label.clone(),
                end_marker: next_label.to_string(),
                duration_secs,
                samples_count: slice_len,
                median_power_w,
                accelerator_active_pct,
                median_cpu_big_pct,
                median_cpu_little_pct,
                prompt_tokens,
                decoded_tokens,
                prompt_tps,
                decode_tps,
                tracked_proc_name,
                median_proc_cpu_pct,
                median_proc_big_cpu_pct,
                median_proc_little_cpu_pct,
                median_proc_big_threads,
                median_proc_little_threads,
                median_proc_rss_mb,
                proc_eco_qos_detected,
                median_fan_rpm,
                max_fan_rpm,
            });
        }

        intervals
    }

    pub fn format_report(
        &self,
        meta: &PlatformMetadata,
        active_threshold_pct: f32,
        elapsed_secs: f64,
    ) -> String {
        if self.total_samples == 0 {
            return "No telemetry samples collected for summary.\n".to_string();
        }

        let mut out = String::new();
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "================================================================================"
        );
        let _ = writeln!(
            out,
            "                       {} RUN SUMMARY REPORT",
            meta.binary_name.to_uppercase()
        );
        let _ = writeln!(
            out,
            "================================================================================"
        );
        let _ = writeln!(
            out,
            "Duration / Samples : {} samples (~{:.1}s)",
            self.total_samples, elapsed_secs
        );
        let _ = writeln!(
            out,
            "Active {} Share: {:.1}% ({}/{} samples)",
            meta.accelerator_name,
            self.active_accelerator_share_pct(),
            self.accelerator_active_samples,
            self.total_samples
        );
        let _ = writeln!(
            out,
            "Co-Activity Share  : {:.1}% ({} active while tracked proc >= {:.1}% CPU)",
            self.coactive_share_pct(),
            meta.accelerator_name,
            active_threshold_pct
        );
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "{:<28} {:>10} {:>10} {:>10} {:>10}",
            "METRIC", "MIN", "MEDIAN", "P90", "MAX"
        );
        let _ = writeln!(
            out,
            "--------------------------------------------------------------------------------"
        );

        let print_f64_row = |out: &mut String, name: &str, data: &[f64], unit: &str| {
            if let Some(st) = calc_f64_stats(data.to_vec()) {
                let label = if unit.is_empty() {
                    name.to_string()
                } else {
                    format!("{} ({})", name, unit)
                };
                let _ = writeln!(
                    out,
                    "{:<28} {:>10.2} {:>10.2} {:>10.2} {:>10.2}",
                    label, st.min, st.median, st.p90, st.max
                );
            }
        };

        let print_f32_row = |out: &mut String, name: &str, data: &[f32], unit: &str| {
            if let Some(st) = calc_f32_stats(data.to_vec()) {
                let label = if unit.is_empty() {
                    name.to_string()
                } else {
                    format!("{} ({})", name, unit)
                };
                let _ = writeln!(
                    out,
                    "{:<28} {:>10.1} {:>10.1} {:>10.1} {:>10.1}",
                    label, st.min, st.median, st.p90, st.max
                );
            }
        };

        let print_u32_row = |out: &mut String, name: &str, data: &[u32], unit: &str| {
            if let Some(st) = calc_u32_stats(data.to_vec()) {
                let label = if unit.is_empty() {
                    name.to_string()
                } else {
                    format!("{} ({})", name, unit)
                };
                let _ = writeln!(
                    out,
                    "{:<28} {:>10} {:>10} {:>10} {:>10}",
                    label, st.min, st.median, st.p90, st.max
                );
            }
        };

        print_f64_row(&mut out, "Board Power", &self.power_watts, "W");
        print_u32_row(&mut out, "Fan Speed", &self.fan_rpms, "RPM");
        print_f32_row(&mut out, "CPU Total Load", &self.cpu_total, "%");
        print_f32_row(&mut out, "  Big Cores Load", &self.cpu_big, "%");
        print_f32_row(&mut out, "  Little Cores Load", &self.cpu_little, "%");

        if !self.proc_cpu_pcts.is_empty() {
            print_f32_row(&mut out, "Tracked Proc CPU", &self.proc_cpu_pcts, "%");
            print_f32_row(
                &mut out,
                "  Proc P/Big Core CPU",
                &self.proc_big_cpu_pcts,
                "%",
            );
            print_f32_row(
                &mut out,
                "  Proc LP-E/Little CPU",
                &self.proc_little_cpu_pcts,
                "%",
            );
            print_u32_row(
                &mut out,
                "  Proc P/Big Threads",
                &self.proc_big_threads,
                "count",
            );
            print_u32_row(
                &mut out,
                "  Proc LP-E/Little Threads",
                &self.proc_little_threads,
                "",
            );
            let rss_u32: Vec<u32> = self.proc_rss_mbs.iter().map(|m| *m as u32).collect();
            print_u32_row(&mut out, "  Proc Working Set", &rss_u32, "MB");
        }

        print_f32_row(&mut out, "GPU Active Duty", &self.gpu_duty, "%");
        print_f64_row(&mut out, "RAM Available", &self.ram_available_gb, "GB");
        print_f64_row(&mut out, "Disk Read", &self.disk_read_mb_s, "MB/s");
        print_f64_row(&mut out, "Disk Write", &self.disk_write_mb_s, "MB/s");
        print_f32_row(&mut out, "Disk Active Util", &self.disk_util_pct, "%");
        print_f64_row(&mut out, "Network RX", &self.net_rx_mb_s, "MB/s");
        print_f64_row(&mut out, "Network TX", &self.net_tx_mb_s, "MB/s");
        print_f32_row(&mut out, "Token Generation TPS", &self.decode_tps, "tok/s");

        if !self.temps.is_empty() {
            let _ = writeln!(out, "Thermals:");
            for (zone, vals) in &self.temps {
                print_f32_row(&mut out, &format!("  {}", zone), vals, "C");
            }
            if let Some(ref status) = self.thermal_status {
                let _ = writeln!(out, "  status           : {}", status);
            }
        } else if let Some(ref status) = self.thermal_status {
            let _ = writeln!(out, "Thermals           : {}", status);
        }

        let intervals = self.compute_marker_intervals();
        if !intervals.is_empty() {
            let _ = writeln!(out);
            let _ = writeln!(out, "MARKER PHASES & INTERVAL PROFILING:");
            let _ = writeln!(
                out,
                "--------------------------------------------------------------------------------"
            );
            for inv in intervals {
                let power_str = inv
                    .median_power_w
                    .map(|p| format!("{:.2} W", p))
                    .unwrap_or_else(|| "N/A".to_string());
                let fan_str = match (inv.median_fan_rpm, inv.max_fan_rpm) {
                    (Some(med), Some(max)) if med == max => format!(" | Fan max {} RPM", max),
                    (Some(med), Some(max)) => format!(" | Fan med {} / max {} RPM", med, max),
                    (None, Some(max)) => format!(" | Fan max {} RPM", max),
                    (Some(med), None) => format!(" | Fan med {} RPM", med),
                    _ => String::new(),
                };
                let _ = writeln!(
                    out,
                    "  \"{}\" -> \"{}\" ({:.1}s, {} samples):",
                    inv.start_marker, inv.end_marker, inv.duration_secs, inv.samples_count
                );
                let _ = writeln!(
                    out,
                    "    Overall : Power: median {} | {} Active: {:5.1}% | CPU: Big {:4.1}%, Little {:4.1}%{}",
                    power_str,
                    meta.accelerator_name,
                    inv.accelerator_active_pct,
                    inv.median_cpu_big_pct,
                    inv.median_cpu_little_pct,
                    fan_str
                );
                if inv.median_proc_cpu_pct.is_some() || inv.median_proc_big_threads.is_some() {
                    let name = inv.tracked_proc_name.as_deref().unwrap_or("process");
                    let cpu_med = inv.median_proc_cpu_pct.unwrap_or(0.0);
                    let big_cpu = inv.median_proc_big_cpu_pct.unwrap_or(0.0);
                    let little_cpu = inv.median_proc_little_cpu_pct.unwrap_or(0.0);
                    let big_th = inv.median_proc_big_threads.unwrap_or(0);
                    let little_th = inv.median_proc_little_threads.unwrap_or(0);
                    let ws_mb = inv.median_proc_rss_mb.unwrap_or(0);
                    let eco_tag = if inv.proc_eco_qos_detected {
                        " [EcoQoS]"
                    } else {
                        ""
                    };
                    let _ = writeln!(
                        out,
                        "    Process : {} CPU: median {:4.1}% (P/Big: {:4.1}%, LP-E/Little: {:4.1}%) | Threads: P/Big:{} LP-E/Little:{} | WS: {} MB{}",
                        name, cpu_med, big_cpu, little_cpu, big_th, little_th, ws_mb, eco_tag
                    );
                }
                if inv.decoded_tokens > 0 {
                    let tps_str = inv
                        .decode_tps
                        .map(|t| format!("{:.1} tok/s", t))
                        .unwrap_or_else(|| "-".to_string());
                    let _ = writeln!(
                        out,
                        "    Tokens  : Decoded: {} tokens (speed: {})",
                        inv.decoded_tokens, tps_str
                    );
                }
            }
        }

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AiDiagnostics;

    static TEST_META: PlatformMetadata = PlatformMetadata {
        binary_name: "test-ai",
        board_name: "Test Board",
        description: "Test",
        version: "1.0.0",
        default_idle_baseline_w: 10.0,
        default_stream_interval_ms: 200,
        mcp_server_name: "test-ai",
        mcp_scheme: "test",
        default_mark_file: "/tmp/test.mark",
        accelerator_name: "NPU",
    };

    #[test]
    fn test_calc_stats_functions() {
        let f64_vals = vec![1.0, 5.0, 10.0, 20.0, 100.0];
        let st_f64 = calc_f64_stats(f64_vals).unwrap();
        assert_eq!(st_f64.min, 1.0);
        assert_eq!(st_f64.median, 10.0);
        assert_eq!(st_f64.p90, 100.0);
        assert_eq!(st_f64.max, 100.0);

        let f32_vals = vec![10.0, 20.0, 30.0];
        let st_f32 = calc_f32_stats(f32_vals).unwrap();
        assert_eq!(st_f32.min, 10.0);
        assert_eq!(st_f32.median, 20.0);
        assert_eq!(st_f32.max, 30.0);

        let u32_vals = vec![100, 200, 300, 400];
        let st_u32 = calc_u32_stats(u32_vals).unwrap();
        assert_eq!(st_u32.min, 100);
        assert_eq!(st_u32.median, 300);
        assert_eq!(st_u32.max, 400);

        assert_eq!(calc_f64_stats(vec![]), None);
    }

    #[test]
    fn test_is_end_marker() {
        assert!(is_end_marker("gen-end"));
        assert!(is_end_marker("task_end"));
        assert!(is_end_marker("step.end"));
        assert!(is_end_marker("phase end"));
        assert!(is_end_marker("stop"));
        assert!(is_end_marker("done"));
        assert!(is_end_marker("finish"));
        assert!(is_end_marker("exit"));
        assert!(is_end_marker("complete"));

        assert!(!is_end_marker("gen-start"));
        assert!(!is_end_marker("running"));
        assert!(!is_end_marker("prefill"));
    }

    #[test]
    fn test_summary_accumulator_recording_and_report() {
        let mut acc = SummaryAccumulator::default();

        let s1 = SummarySample {
            interval_secs: 0.2,
            power_w: Some(12.5),
            fan_rpm: Some(2500),
            cpu_total_pct: 45.0,
            cpu_big_pct: 60.0,
            cpu_little_pct: 30.0,
            gpu_duty_pct: Some(15.0),
            ram_available_gb: 12.0,
            disk_read_mb_s: 1.5,
            disk_write_mb_s: 0.5,
            disk_util_pct: 10.0,
            net_rx_mb_s: 0.2,
            net_tx_mb_s: 0.1,
            temps: vec![("Core".to_string(), 42.0)],
            accelerator_active: true,
            accelerator_phase: AcceleratorPhase::PromptProcessing,
            is_heuristic: false,
            prompt_tokens_processed: 100,
            tokens_decoded: 0,
            completed_task_tokens: None,
            prompt_tps: Some(120.0),
            decode_tps: None,
            tracked_proc_busy: true,
            marker: Some("prefill_start".to_string()),
            ..Default::default()
        };

        let s2 = SummarySample {
            interval_secs: 0.2,
            power_w: Some(14.0),
            fan_rpm: Some(2600),
            cpu_total_pct: 55.0,
            cpu_big_pct: 70.0,
            cpu_little_pct: 40.0,
            gpu_duty_pct: Some(20.0),
            ram_available_gb: 11.8,
            disk_read_mb_s: 0.1,
            disk_write_mb_s: 0.1,
            disk_util_pct: 2.0,
            net_rx_mb_s: 0.1,
            net_tx_mb_s: 0.1,
            temps: vec![("Core".to_string(), 45.0)],
            accelerator_active: true,
            accelerator_phase: AcceleratorPhase::TokenGeneration,
            is_heuristic: false,
            prompt_tokens_processed: 100,
            tokens_decoded: 30,
            completed_task_tokens: None,
            prompt_tps: None,
            decode_tps: Some(25.0),
            tracked_proc_busy: true,
            marker: Some("gen_start".to_string()),
            ..Default::default()
        };

        let s3 = SummarySample {
            interval_secs: 0.2,
            power_w: Some(11.0),
            fan_rpm: Some(2400),
            cpu_total_pct: 5.0,
            cpu_big_pct: 5.0,
            cpu_little_pct: 5.0,
            gpu_duty_pct: Some(0.0),
            ram_available_gb: 12.5,
            disk_read_mb_s: 0.0,
            disk_write_mb_s: 0.0,
            disk_util_pct: 0.0,
            net_rx_mb_s: 0.0,
            net_tx_mb_s: 0.0,
            temps: vec![("Core".to_string(), 38.0)],
            accelerator_active: false,
            accelerator_phase: AcceleratorPhase::Idle,
            is_heuristic: false,
            prompt_tokens_processed: 100,
            tokens_decoded: 30,
            completed_task_tokens: Some(30),
            prompt_tps: None,
            decode_tps: None,
            tracked_proc_busy: false,
            marker: Some("done".to_string()),
            ..Default::default()
        };

        acc.record_sample(&s1);
        acc.record_sample(&s2);
        acc.record_sample(&s3);

        assert_eq!(acc.total_samples, 3);
        assert_eq!(acc.accelerator_active_samples, 2);
        assert!((acc.active_accelerator_share_pct() - 66.666).abs() < 0.1);
        assert!((acc.coactive_share_pct() - 66.666).abs() < 0.1);

        let report = acc.format_report(&TEST_META, 50.0, 0.6);
        assert!(report.contains("TEST-AI RUN SUMMARY REPORT"));
        assert!(report.contains("Board Power (W)"));
        assert!(report.contains("Fan Speed (RPM)"));
        assert!(report.contains("CPU Total Load (%)"));
        assert!(report.contains("Active NPU Share"));
        assert!(report.contains("MARKER PHASES & INTERVAL PROFILING"));
    }

    #[test]
    fn test_no_phase_records_before_the_first_marker() {
        let mut acc = SummaryAccumulator::default();
        let tick = SummarySample {
            temps: vec![("CPU".to_string(), 41.0)],
            tracked_proc_name: Some("llama-server".to_string()),
            ..Default::default()
        };
        for _ in 0..3 {
            acc.record_sample(&tick);
        }
        assert!(
            acc.phase_records.is_empty(),
            "nothing to report before a marker"
        );
        assert_eq!(acc.tracked_proc_names, vec!["llama-server".to_string()]);
        assert_eq!(acc.temps["CPU"].len(), 3);
        assert_eq!(acc.total_samples, 3);

        acc.record_sample(&SummarySample {
            marker: Some("start".to_string()),
            tracked_proc_name: Some("whisper".to_string()),
            ..Default::default()
        });
        acc.record_sample(&tick);
        assert_eq!(acc.phase_records.len(), 2);
        assert_eq!(acc.phase_records[0].tracked_proc, Some(1));
        assert_eq!(acc.phase_records[1].tracked_proc, Some(0));
        assert_eq!(
            acc.tracked_proc_names,
            vec!["llama-server".to_string(), "whisper".to_string()]
        );
    }

    #[test]
    fn test_marker_intervals_after_unmarked_samples() {
        let mut acc = SummaryAccumulator::default();
        for _ in 0..5 {
            acc.record_sample(&SummarySample {
                interval_secs: 1.0,
                cpu_big_pct: 99.0,
                tokens_decoded: 9999,
                ..Default::default()
            });
        }
        acc.record_sample(&SummarySample {
            interval_secs: 0.1,
            cpu_big_pct: 80.0,
            accelerator_phase: AcceleratorPhase::PromptProcessing,
            prompt_tokens_processed: 512,
            tracked_proc_name: Some("llama-server".to_string()),
            marker: Some("req_start".to_string()),
            ..Default::default()
        });
        acc.record_sample(&SummarySample {
            interval_secs: 0.2,
            cpu_big_pct: 70.0,
            accelerator_phase: AcceleratorPhase::TokenGeneration,
            prompt_tokens_processed: 512,
            tokens_decoded: 128,
            decode_tps: Some(30.0),
            marker: Some("req_end".to_string()),
            ..Default::default()
        });
        acc.record_sample(&SummarySample {
            interval_secs: 1.0,
            cpu_big_pct: 5.0,
            ..Default::default()
        });

        assert_eq!(acc.phase_records.len(), 3);
        let intervals = acc.compute_marker_intervals();
        assert_eq!(intervals.len(), 1);
        let iv = &intervals[0];
        assert_eq!(
            (iv.start_marker.as_str(), iv.end_marker.as_str()),
            ("req_start", "req_end")
        );
        assert_eq!(iv.samples_count, 2);
        assert!((iv.duration_secs - 0.3).abs() < 1e-9);
        assert_eq!(iv.prompt_tokens, 512);
        assert_eq!(iv.decoded_tokens, 128, "samples before the marker stay out");
        assert_eq!(iv.decode_tps, Some(30.0));
        assert_eq!(
            iv.median_cpu_big_pct, 80.0,
            "upper median of [70, 80], as before"
        );
        assert_eq!(iv.tracked_proc_name.as_deref(), Some("llama-server"));
    }

    #[test]
    fn test_summary_empty_report() {
        let acc = SummaryAccumulator::default();
        let report = acc.format_report(&TEST_META, 50.0, 0.0);
        assert!(report.contains("No telemetry samples collected"));
        assert_eq!(acc.active_accelerator_share_pct(), 0.0);
        assert_eq!(acc.coactive_share_pct(), 0.0);
        assert!(acc.compute_marker_intervals().is_empty());
    }

    #[test]
    fn test_summary_marker_intervals_computation() {
        let mut acc = SummaryAccumulator::default();
        let s1 = SummarySample {
            interval_secs: 0.1,
            power_w: Some(15.0),
            cpu_big_pct: 80.0,
            cpu_little_pct: 40.0,
            accelerator_active: true,
            accelerator_phase: AcceleratorPhase::PromptProcessing,
            prompt_tokens_processed: 512,
            tokens_decoded: 0,
            marker: Some("req_start".to_string()),
            ..Default::default()
        };
        let s2 = SummarySample {
            interval_secs: 0.2,
            power_w: Some(16.0),
            cpu_big_pct: 70.0,
            cpu_little_pct: 35.0,
            accelerator_active: true,
            accelerator_phase: AcceleratorPhase::TokenGeneration,
            prompt_tokens_processed: 512,
            tokens_decoded: 128,
            decode_tps: Some(30.0),
            marker: Some("req_end".to_string()),
            ..Default::default()
        };
        acc.record_sample(&s1);
        acc.record_sample(&s2);

        let intervals = acc.compute_marker_intervals();
        assert_eq!(intervals.len(), 1);
        assert_eq!(intervals[0].start_marker, "req_start");
        assert_eq!(intervals[0].end_marker, "req_end");
        assert_eq!(intervals[0].samples_count, 2);
        assert_eq!(intervals[0].prompt_tokens, 512);
        assert_eq!(intervals[0].decoded_tokens, 128);
        assert_eq!(intervals[0].decode_tps, Some(30.0));
    }

    #[test]
    fn test_summary_pure_ascii_and_tracked_process_reporting() {
        let mut acc = SummaryAccumulator::default();

        let s1 = SummarySample {
            interval_secs: 0.2,
            power_w: Some(14.5),
            fan_rpm: Some(2800),
            cpu_total_pct: 68.0,
            cpu_big_pct: 55.0,
            cpu_little_pct: 13.0,
            gpu_duty_pct: Some(0.0),
            ram_available_gb: 8.5,
            disk_read_mb_s: 0.0,
            disk_write_mb_s: 0.0,
            disk_util_pct: 0.0,
            net_rx_mb_s: 0.0,
            net_tx_mb_s: 0.0,
            temps: vec![("CPU P-Core".to_string(), 48.0)],
            accelerator_active: true,
            accelerator_phase: AcceleratorPhase::TokenGeneration,
            is_heuristic: false,
            prompt_tokens_processed: 256,
            tokens_decoded: 64,
            completed_task_tokens: None,
            prompt_tps: None,
            decode_tps: Some(28.5),
            tracked_proc_busy: true,
            marker: Some("prompt_end".to_string()),
            tracked_proc_name: Some("llama-server".to_string()),
            tracked_proc_cpu_pct: Some(65.0),
            tracked_proc_big_cpu_pct: Some(55.0),
            tracked_proc_little_cpu_pct: Some(10.0),
            tracked_proc_big_threads: Some(4),
            tracked_proc_little_threads: Some(2),
            tracked_proc_rss_mb: Some(4096),
            tracked_proc_eco_qos: Some(true),
            thermal_status: None,
        };

        let s2 = SummarySample {
            interval_secs: 0.2,
            power_w: Some(14.8),
            fan_rpm: Some(2800),
            cpu_total_pct: 70.0,
            cpu_big_pct: 58.0,
            cpu_little_pct: 12.0,
            gpu_duty_pct: Some(0.0),
            ram_available_gb: 8.5,
            disk_read_mb_s: 0.0,
            disk_write_mb_s: 0.0,
            disk_util_pct: 0.0,
            net_rx_mb_s: 0.0,
            net_tx_mb_s: 0.0,
            temps: vec![("CPU P-Core".to_string(), 50.0)],
            accelerator_active: true,
            accelerator_phase: AcceleratorPhase::TokenGeneration,
            is_heuristic: false,
            prompt_tokens_processed: 256,
            tokens_decoded: 128,
            completed_task_tokens: None,
            prompt_tps: None,
            decode_tps: Some(30.0),
            tracked_proc_busy: true,
            marker: Some("token_gen_end".to_string()),
            tracked_proc_name: Some("llama-server".to_string()),
            tracked_proc_cpu_pct: Some(67.0),
            tracked_proc_big_cpu_pct: Some(57.0),
            tracked_proc_little_cpu_pct: Some(10.0),
            tracked_proc_big_threads: Some(4),
            tracked_proc_little_threads: Some(2),
            tracked_proc_rss_mb: Some(4096),
            tracked_proc_eco_qos: Some(true),
            thermal_status: None,
        };

        acc.record_sample(&s1);
        acc.record_sample(&s2);

        let report = acc.format_report(&TEST_META, 50.0, 0.4);

        // Verify pure 7-bit ASCII (zero mojibake)
        assert!(
            !report.contains('─'),
            "Report must not contain box-drawing character U+2500"
        );
        assert!(
            !report.contains('→'),
            "Report must not contain unicode arrow U+2192"
        );
        assert!(
            !report.contains('°'),
            "Report must not contain degree sign U+00B0"
        );
        assert!(report.is_ascii(), "Report must be 100% 7-bit ASCII");

        // Verify tracked process summary rows
        assert!(report.contains("Tracked Proc CPU (%)"));
        assert!(report.contains("Proc P/Big Core CPU (%)"));
        assert!(report.contains("Proc LP-E/Little CPU (%)"));
        assert!(report.contains("Proc P/Big Threads (count)"));
        assert!(report.contains("Proc LP-E/Little Threads"));
        assert!(report.contains("Proc Working Set (MB)"));

        // Verify marker interval output
        assert!(report.contains("\"prompt_end\" -> \"token_gen_end\""));
        assert!(report.contains("Fan max 2800 RPM"));
        assert!(report.contains("Process : llama-server CPU: median"));
        assert!(report.contains("(P/Big:"));
        assert!(report.contains("Threads: P/Big:4 LP-E/Little:2"));
        assert!(report.contains("WS: 4096 MB"));
        assert!(report.contains("[EcoQoS]"));
    }

    #[test]
    fn test_thermal_status_propagation_and_formatting() {
        let mut acc = SummaryAccumulator::default();
        let s = SummarySample {
            interval_secs: 0.2,
            thermal_status: Some("temperature not available (not elevated)".to_string()),
            temps: Vec::new(),
            ..Default::default()
        };
        acc.record_sample(&s);
        assert_eq!(
            acc.thermal_status.as_deref(),
            Some("temperature not available (not elevated)")
        );

        let report = acc.format_report(&TEST_META, 50.0, 0.2);
        assert!(report.contains("Thermals           : temperature not available (not elevated)"));

        // Verify AiDiagnostics serialization: omits thermal_headroom_c when None, serializes thermal_status
        let diag = AiDiagnostics {
            health_status: "Healthy".to_string(),
            active_bottlenecks: vec![],
            npu_status: "Intel AI Boost: nominal".to_string(),
            thermal_headroom_c: None,
            thermal_status: Some("temperature not available (not elevated)".to_string()),
            power_efficiency: None,
            summary: "All systems nominal".to_string(),
            recommendations: vec![],
        };
        let json_val = serde_json::to_value(&diag).unwrap();
        assert!(json_val.get("thermal_headroom_c").is_none());
        assert_eq!(
            json_val.get("thermal_status").and_then(|v| v.as_str()),
            Some("temperature not available (not elevated)")
        );
    }
}
