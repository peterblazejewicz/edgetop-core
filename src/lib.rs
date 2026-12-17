// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 Piotr Błażejewicz and contributors

pub mod cli;
pub mod file_cache;
pub mod inference;
pub mod mcp;
pub mod prof;
pub mod schema;
pub mod stream;
pub mod summary;
pub mod thermal_view;

pub use thermal_view::{
    RawThermalInputs, ThermalDisplayModel, ThermalTopology, ThermalZoneDisplay,
};

use serde::{Deserialize, Serialize};

/// Metadata identifying a target hardware platform and binary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformMetadata {
    pub binary_name: &'static str,
    pub board_name: &'static str,
    pub description: &'static str,
    pub version: &'static str,
    pub default_idle_baseline_w: f64,
    pub default_stream_interval_ms: u64,
    pub mcp_server_name: &'static str,
    pub mcp_scheme: &'static str,
    pub default_mark_file: &'static str,
    pub accelerator_name: &'static str,
}

/// Context provided to the platform collector on each tick.
#[derive(Debug, Clone, Default)]
pub struct TickContext {
    pub interval_ms: Option<f64>,
    pub marker: Option<String>,
    pub events: Vec<ProcessLifecycleEvent>,
    pub tracked_patterns: Vec<String>,
    pub include_threads: bool,
    pub tick_index: usize,
    pub elapsed_run_secs: f64,
}

/// Lifecycle event for tracked processes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessLifecycleEvent {
    pub event: std::borrow::Cow<'static, str>,
    pub pid: u32,
    pub name: String,
    pub timestamp_unix_ms: u64,
}

/// AI-focused diagnostic summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiDiagnostics {
    pub health_status: String,
    pub active_bottlenecks: Vec<String>,
    pub npu_status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thermal_headroom_c: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thermal_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub power_efficiency: Option<String>,
    pub summary: String,
    pub recommendations: Vec<String>,
}

/// Operational phase of hardware AI accelerator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AcceleratorPhase {
    #[default]
    Idle,
    PromptProcessing,
    TokenGeneration,
    OtherActive,
}

impl AcceleratorPhase {
    pub fn from_activity_status(status: &str) -> Self {
        if status.contains("Prompt") {
            AcceleratorPhase::PromptProcessing
        } else if status.contains("Token Generation") || status.contains("Generating") {
            AcceleratorPhase::TokenGeneration
        } else if status.starts_with("Idle") || status.starts_with("Offline") {
            AcceleratorPhase::Idle
        } else {
            AcceleratorPhase::OtherActive
        }
    }
}

/// Standardized telemetry sample extracted from platform snapshot for statistical accumulation.
#[derive(Debug, Clone, Default)]
pub struct SummarySample {
    pub interval_secs: f64,
    pub power_w: Option<f64>,
    pub fan_rpm: Option<u32>,
    pub cpu_total_pct: f32,
    pub cpu_big_pct: f32,
    pub cpu_little_pct: f32,
    pub gpu_duty_pct: Option<f32>,
    pub ram_available_gb: f64,
    pub disk_read_mb_s: f64,
    pub disk_write_mb_s: f64,
    pub disk_util_pct: f32,
    pub net_rx_mb_s: f64,
    pub net_tx_mb_s: f64,
    pub temps: Vec<(String, f32)>,
    pub thermal_status: Option<String>,
    pub accelerator_active: bool,
    pub accelerator_phase: AcceleratorPhase,
    pub is_heuristic: bool,
    pub prompt_tokens_processed: u32,
    pub tokens_decoded: u32,
    pub completed_task_tokens: Option<u32>,
    pub prompt_tps: Option<f32>,
    pub decode_tps: Option<f32>,
    pub tracked_proc_busy: bool,
    pub marker: Option<String>,
    pub tracked_proc_name: Option<String>,
    pub tracked_proc_cpu_pct: Option<f32>,
    pub tracked_proc_big_cpu_pct: Option<f32>,
    pub tracked_proc_little_cpu_pct: Option<f32>,
    pub tracked_proc_big_threads: Option<u32>,
    pub tracked_proc_little_threads: Option<u32>,
    pub tracked_proc_rss_mb: Option<u64>,
    pub tracked_proc_eco_qos: Option<bool>,
}

/// Field descriptor in self-describing schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaField {
    pub field: &'static str,
    pub field_type: &'static str,
    pub description: &'static str,
}

/// Summary of an interval between two markers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarkerIntervalSummary {
    pub start_marker: String,
    pub end_marker: String,
    pub duration_secs: f64,
    pub samples_count: usize,
    pub median_power_w: Option<f64>,
    pub accelerator_active_pct: f64,
    pub median_cpu_big_pct: f32,
    pub median_cpu_little_pct: f32,
    pub prompt_tokens: u32,
    pub decoded_tokens: u32,
    pub prompt_tps: Option<f32>,
    pub decode_tps: Option<f32>,
    pub tracked_proc_name: Option<String>,
    pub median_proc_cpu_pct: Option<f32>,
    pub median_proc_big_cpu_pct: Option<f32>,
    pub median_proc_little_cpu_pct: Option<f32>,
    pub median_proc_big_threads: Option<u32>,
    pub median_proc_little_threads: Option<u32>,
    pub median_proc_rss_mb: Option<u32>,
    pub proc_eco_qos_detected: bool,
    pub median_fan_rpm: Option<u32>,
    pub max_fan_rpm: Option<u32>,
}

/// Core trait representing an edge hardware monitoring platform.
pub trait EdgePlatform: Send + Sync {
    /// Associated strongly typed platform snapshot.
    ///
    /// Only `Serialize` is needed: snapshots are written, never read back. (Up to 0.1.x this
    /// also required `Deserialize`, which a snapshot with `&'static` fields cannot implement.)
    type Snapshot: Serialize + Send + Sync + 'static;

    /// Platform identification and default configuration.
    fn metadata(&self) -> &PlatformMetadata;

    /// Collect a single telemetry snapshot given the current tick context.
    fn collect_snapshot(&mut self, ctx: &TickContext) -> Self::Snapshot;

    /// Extract a standardized sample from the snapshot for statistical summary tracking.
    fn extract_summary_sample(
        &self,
        snapshot: &Self::Snapshot,
        active_threshold_pct: f32,
    ) -> SummarySample;

    /// Extract high-level AI diagnostics from the snapshot.
    fn extract_diagnostics(&self, snapshot: &Self::Snapshot) -> AiDiagnostics;

    /// Return static JSON schema string for the snapshot type.
    fn schema_json(&self) -> &'static str;

    /// Return tabular schema field dictionary.
    fn schema_fields(&self) -> &'static [SchemaField];

    /// Format plaintext oneshot representation of the snapshot.
    fn format_oneshot(&self, snapshot: &Self::Snapshot) -> String;

    /// Return active tracked process PIDs and names for lifecycle event detection.
    fn current_tracked_processes(&self, _snapshot: &Self::Snapshot) -> Vec<(u32, String)> {
        Vec::new()
    }

    /// The text of the `get_ai_diagnostics` MCP tool, as JSON.
    ///
    /// The default sends the time, the board name and [`EdgePlatform::extract_diagnostics`].
    /// Override it to add board-specific headline metrics for the agent.
    fn mcp_diagnostics_payload(&self, snapshot: &Self::Snapshot) -> serde_json::Value {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        serde_json::json!({
            "timestamp_unix_ms": now_ms,
            "board": self.metadata().board_name,
            "ai_diagnostics": self.extract_diagnostics(snapshot),
        })
    }

    /// The snapshot sent by the `get_telemetry_snapshot` MCP tool and the
    /// `<scheme>://telemetry/snapshot` resource, as JSON.
    ///
    /// `include_raw_thermals` is the tool argument, `None` when the client did not give it and
    /// for the resource. The default sends the full snapshot; with `Some(false)` it drops
    /// `power_thermals.cpu_core_dts_c` and `thermals.zones`. Override it when the raw sensor
    /// fields have other names, or should be left out by default to keep agent payloads small.
    fn mcp_snapshot_payload(
        &self,
        snapshot: &Self::Snapshot,
        include_raw_thermals: Option<bool>,
    ) -> serde_json::Value {
        // Through text, not `to_value`: a `Value` widens f32 to f64 (63.8 -> 63.79999923706055).
        let mut val: serde_json::Value = serde_json::to_string(snapshot)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        if include_raw_thermals == Some(false) {
            if let Some(obj) = val.as_object_mut() {
                if let Some(pt) = obj
                    .get_mut("power_thermals")
                    .and_then(|v| v.as_object_mut())
                {
                    pt.remove("cpu_core_dts_c");
                }
                if let Some(th) = obj.get_mut("thermals").and_then(|v| v.as_object_mut()) {
                    th.remove("zones");
                }
            }
        }
        val
    }

    /// Serialized JSON string for `get_telemetry_snapshot` and `<scheme>://telemetry/snapshot`.
    ///
    /// Platforms can override this to serialize directly without going through `serde_json::Value`.
    fn mcp_snapshot_json(
        &self,
        snapshot: &Self::Snapshot,
        include_raw_thermals: Option<bool>,
    ) -> String {
        serde_json::to_string(&self.mcp_snapshot_payload(snapshot, include_raw_thermals))
            .unwrap_or_default()
    }

    /// Put the process lifecycle events of this tick into the snapshot.
    ///
    /// The stream loop knows the events only after the snapshot is collected (they come from
    /// [`EdgePlatform::current_tracked_processes`]), so it hands them over here before the
    /// snapshot is written. The default drops them.
    fn attach_events(&self, _snapshot: &mut Self::Snapshot, _events: Vec<ProcessLifecycleEvent>) {}

    /// Calibrate idle power baseline at startup.
    fn calibrate_idle_baseline(&mut self) {}

    /// Override idle power baseline in Watts.
    fn set_idle_baseline_w(&mut self, _w: f64) {}
}
