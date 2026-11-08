// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 Piotr Błażejewicz and contributors

use serde::{Deserialize, Serialize};

/// Architectural thermal domain classification of the SoC/system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThermalTopology {
    /// Monolithic SoC Compute Tile: CPU, GPU, and NPU reside on the same physical die
    /// and share a unified package thermal sensor (e.g., Intel Lunar Lake TSMC N3B).
    #[default]
    UnifiedComputeTile,
    /// Disjoint thermal domains: discrete CPU, GPU, NPU, or separate on-die TSENS zones
    /// (e.g., Qualcomm Dragonwing IQ-9075 / Ventuno Q, Rockchip RK3588, discrete PCIe GPUs).
    SplitDomains,
}

/// Raw thermal inputs gathered across platform collectors.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawThermalInputs {
    pub cpu_package_c: Option<f32>,
    pub acpi_thermal_c: Option<f32>,
    pub gpu_c: Option<f32>,
    pub npu_c: Option<f32>,
    pub nvme_composite_c: Option<f32>,
    pub fan_rpm: Option<u32>,
    pub is_unprivileged: bool,
    pub thermal_status: Option<String>,
    /// Additional platform-specific thermal zones `(label, short_label, temp_c)` for
    /// multi-cluster/multi-sensor boards (e.g. Gold/Silver clusters, RAM, PMIC on Dragonwing).
    pub extra_zones: Vec<(String, String, Option<f32>)>,
}

/// Single formatted thermal zone ready for layout presentation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThermalZoneDisplay {
    /// Full display label: e.g. "CPU/GPU/NPU", "CPU/NPU", "CPU", "GPU", "NPU", "NVMe"
    pub label: String,
    /// Compact label for narrow width layouts (< 56 cols): e.g. "SoC", "CPU", "GPU", "NPU", "NVMe"
    pub short_label: String,
    /// Formatted temperature reading for TUI: e.g. "53°C", "31°C", "- (not elevated)", "-"
    pub value_str: String,
    /// Rounded Celsius value if present (for threshold coloring)
    pub temp_c: Option<i32>,
    /// True if this zone represents a shared multi-accelerator compute die
    pub is_shared_domain: bool,
}

/// Consolidated presentation model for TUI layout, `--oneshot`, and diagnostics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThermalDisplayModel {
    /// Ordered list of thermal zones to display in the TUI thermal line
    pub zones: Vec<ThermalZoneDisplay>,
    /// Dedicated temperature string for the GPU accelerator card in TUI:
    /// e.g. "53°C (SoC)" on UnifiedComputeTile when gpu_c is None and primary_soc_c is Some,
    /// "44°C" when gpu_c is Some(44.0), or "-"
    pub gpu_card_temp_str: String,
    /// Formatted fan readout for TUI: e.g. "2320 RPM" (or "{:4} RPM") or "Auto"
    pub tui_fan_str: String,
    /// Separate component strings for `--oneshot`:
    /// - `oneshot_cpu_str`: "53.0C", "n/a (not elevated)", "n/a (<status>)", or "-"
    /// - `oneshot_gpu_str`: "44.0C" when gpu_c is Some, "shared (SoC PKG)" when gpu_c is None
    ///   and primary_soc_c is Some on UnifiedComputeTile, or "-"
    /// - `oneshot_nvme_str`: "31.0C" or "-"
    /// - `oneshot_fan_str`: "2320 RPM" or "Auto"
    pub oneshot_cpu_str: String,
    pub oneshot_gpu_str: String,
    pub oneshot_nvme_str: String,
    pub oneshot_fan_str: String,
    /// True peak temperature in Celsius across all active sensors (None if all sensors are None)
    pub peak_c: Option<f32>,
}

impl ThermalDisplayModel {
    /// Consolidate raw thermal sensor readings into standardized presentation models
    /// according to the platform's thermal topology.
    pub fn process(inputs: &RawThermalInputs, topology: ThermalTopology) -> Self {
        let primary_soc_c = inputs.cpu_package_c.or(inputs.acpi_thermal_c);
        let not_elevated = inputs.is_unprivileged
            || inputs
                .thermal_status
                .as_deref()
                .map(|s| s.contains("not elevated"))
                .unwrap_or(false);

        let mut zones = Vec::new();

        match topology {
            ThermalTopology::UnifiedComputeTile => {
                match inputs.gpu_c {
                    None => {
                        zones.push(ThermalZoneDisplay {
                            label: "CPU/GPU/NPU".to_string(),
                            short_label: "SoC".to_string(),
                            value_str: primary_soc_c
                                .map(|t| format!("{:.0}°C", t))
                                .unwrap_or_else(|| {
                                    if not_elevated {
                                        "- (not elevated)".to_string()
                                    } else {
                                        "-".to_string()
                                    }
                                }),
                            temp_c: primary_soc_c.map(|t| t.round() as i32),
                            is_shared_domain: true,
                        });
                    }
                    Some(g) => {
                        zones.push(ThermalZoneDisplay {
                            label: "CPU/NPU".to_string(),
                            short_label: "CPU".to_string(),
                            value_str: primary_soc_c
                                .map(|t| format!("{:.0}°C", t))
                                .unwrap_or_else(|| {
                                    if not_elevated {
                                        "- (not elevated)".to_string()
                                    } else {
                                        "-".to_string()
                                    }
                                }),
                            temp_c: primary_soc_c.map(|t| t.round() as i32),
                            is_shared_domain: true,
                        });
                        zones.push(ThermalZoneDisplay {
                            label: "GPU".to_string(),
                            short_label: "GPU".to_string(),
                            value_str: format!("{:.0}°C", g),
                            temp_c: Some(g.round() as i32),
                            is_shared_domain: false,
                        });
                    }
                }
                zones.push(ThermalZoneDisplay {
                    label: "NVMe".to_string(),
                    short_label: "NVMe".to_string(),
                    value_str: inputs
                        .nvme_composite_c
                        .map(|t| format!("{:.0}°C", t))
                        .unwrap_or_else(|| "-".to_string()),
                    temp_c: inputs.nvme_composite_c.map(|t| t.round() as i32),
                    is_shared_domain: false,
                });
            }
            ThermalTopology::SplitDomains => {
                zones.push(ThermalZoneDisplay {
                    label: "CPU".to_string(),
                    short_label: "CPU".to_string(),
                    value_str: primary_soc_c
                        .map(|t| format!("{:.0}°C", t))
                        .unwrap_or_else(|| {
                            if not_elevated {
                                "- (not elevated)".to_string()
                            } else {
                                "-".to_string()
                            }
                        }),
                    temp_c: primary_soc_c.map(|t| t.round() as i32),
                    is_shared_domain: false,
                });
                zones.push(ThermalZoneDisplay {
                    label: "GPU".to_string(),
                    short_label: "GPU".to_string(),
                    value_str: inputs
                        .gpu_c
                        .map(|t| format!("{:.0}°C", t))
                        .unwrap_or_else(|| "-".to_string()),
                    temp_c: inputs.gpu_c.map(|t| t.round() as i32),
                    is_shared_domain: false,
                });
                if let Some(n) = inputs.npu_c {
                    zones.push(ThermalZoneDisplay {
                        label: "NPU".to_string(),
                        short_label: "NPU".to_string(),
                        value_str: format!("{:.0}°C", n),
                        temp_c: Some(n.round() as i32),
                        is_shared_domain: false,
                    });
                }
                zones.push(ThermalZoneDisplay {
                    label: "NVMe".to_string(),
                    short_label: "NVMe".to_string(),
                    value_str: inputs
                        .nvme_composite_c
                        .map(|t| format!("{:.0}°C", t))
                        .unwrap_or_else(|| "-".to_string()),
                    temp_c: inputs.nvme_composite_c.map(|t| t.round() as i32),
                    is_shared_domain: false,
                });
            }
        }

        for (label, short_label, val) in &inputs.extra_zones {
            zones.push(ThermalZoneDisplay {
                label: label.clone(),
                short_label: short_label.clone(),
                value_str: val
                    .map(|t| format!("{:.0}°C", t))
                    .unwrap_or_else(|| "-".to_string()),
                temp_c: val.map(|t| t.round() as i32),
                is_shared_domain: false,
            });
        }

        let gpu_card_temp_str = if let Some(g) = inputs.gpu_c {
            format!("{:.0}°C", g)
        } else if topology == ThermalTopology::UnifiedComputeTile {
            if let Some(soc) = primary_soc_c {
                format!("{:.0}°C (SoC)", soc)
            } else {
                "-".to_string()
            }
        } else {
            "-".to_string()
        };

        let oneshot_cpu_str = primary_soc_c
            .map(|t| format!("{:.1}C", t))
            .unwrap_or_else(|| {
                if inputs.is_unprivileged {
                    "n/a (not elevated)".to_string()
                } else if let Some(ref status) = inputs.thermal_status {
                    format!("n/a ({})", status)
                } else {
                    "-".to_string()
                }
            });

        let oneshot_gpu_str = inputs
            .gpu_c
            .map(|t| format!("{:.1}C", t))
            .unwrap_or_else(|| {
                if topology == ThermalTopology::UnifiedComputeTile && primary_soc_c.is_some() {
                    "shared (SoC PKG)".to_string()
                } else {
                    "-".to_string()
                }
            });

        let oneshot_nvme_str = inputs
            .nvme_composite_c
            .map(|t| format!("{:.1}C", t))
            .unwrap_or_else(|| "-".to_string());

        let oneshot_fan_str = inputs
            .fan_rpm
            .map(|r| format!("{} RPM", r))
            .unwrap_or_else(|| "Auto".to_string());

        let tui_fan_str = inputs
            .fan_rpm
            .map(|r| format!("{:4} RPM", r))
            .unwrap_or_else(|| "Auto".to_string());

        let peak_c = [
            inputs.cpu_package_c,
            inputs.acpi_thermal_c,
            inputs.gpu_c,
            inputs.npu_c,
            inputs.nvme_composite_c,
        ]
        .into_iter()
        .chain(inputs.extra_zones.iter().map(|(_, _, t)| *t))
        .flatten()
        .filter(|t| !t.is_nan())
        .max_by(|a, b| a.total_cmp(b));

        Self {
            zones,
            gpu_card_temp_str,
            tui_fan_str,
            oneshot_cpu_str,
            oneshot_gpu_str,
            oneshot_nvme_str,
            oneshot_fan_str,
            peak_c,
        }
    }

    /// Calculate thermal headroom in Celsius relative to the throttling threshold `tj_max_c`.
    /// Returns `None` if no sensors are active (`peak_c.is_none()`).
    pub fn thermal_headroom_c(&self, tj_max_c: f32) -> Option<i32> {
        self.peak_c.map(|peak| ((tj_max_c - peak).max(0.0)) as i32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_unified_compute_tile_without_discrete_gpu() {
        let inputs = RawThermalInputs {
            cpu_package_c: Some(53.4),
            acpi_thermal_c: None,
            gpu_c: None,
            npu_c: None,
            nvme_composite_c: Some(31.2),
            fan_rpm: Some(2320),
            is_unprivileged: false,
            thermal_status: None,
            extra_zones: Vec::new(),
        };

        let model = ThermalDisplayModel::process(&inputs, ThermalTopology::UnifiedComputeTile);

        assert_eq!(model.zones.len(), 2);
        assert_eq!(
            model.zones[0],
            ThermalZoneDisplay {
                label: "CPU/GPU/NPU".to_string(),
                short_label: "SoC".to_string(),
                value_str: "53°C".to_string(),
                temp_c: Some(53),
                is_shared_domain: true,
            }
        );
        assert_eq!(
            model.zones[1],
            ThermalZoneDisplay {
                label: "NVMe".to_string(),
                short_label: "NVMe".to_string(),
                value_str: "31°C".to_string(),
                temp_c: Some(31),
                is_shared_domain: false,
            }
        );

        assert_eq!(model.gpu_card_temp_str, "53°C (SoC)");
        assert_eq!(model.tui_fan_str, "2320 RPM");
        assert_eq!(model.oneshot_cpu_str, "53.4C");
        assert_eq!(model.oneshot_gpu_str, "shared (SoC PKG)");
        assert_eq!(model.oneshot_nvme_str, "31.2C");
        assert_eq!(model.oneshot_fan_str, "2320 RPM");
        assert_eq!(model.peak_c, Some(53.4));
        assert_eq!(model.thermal_headroom_c(100.0), Some(46));
    }

    #[test]
    fn test_unified_compute_tile_with_discrete_gpu() {
        let inputs = RawThermalInputs {
            cpu_package_c: Some(50.0),
            acpi_thermal_c: None,
            gpu_c: Some(65.0),
            npu_c: None,
            nvme_composite_c: None,
            fan_rpm: None,
            is_unprivileged: false,
            thermal_status: None,
            extra_zones: Vec::new(),
        };

        let model = ThermalDisplayModel::process(&inputs, ThermalTopology::UnifiedComputeTile);

        assert_eq!(model.zones.len(), 3);
        assert_eq!(
            model.zones[0],
            ThermalZoneDisplay {
                label: "CPU/NPU".to_string(),
                short_label: "CPU".to_string(),
                value_str: "50°C".to_string(),
                temp_c: Some(50),
                is_shared_domain: true,
            }
        );
        assert_eq!(
            model.zones[1],
            ThermalZoneDisplay {
                label: "GPU".to_string(),
                short_label: "GPU".to_string(),
                value_str: "65°C".to_string(),
                temp_c: Some(65),
                is_shared_domain: false,
            }
        );
        assert_eq!(
            model.zones[2],
            ThermalZoneDisplay {
                label: "NVMe".to_string(),
                short_label: "NVMe".to_string(),
                value_str: "-".to_string(),
                temp_c: None,
                is_shared_domain: false,
            }
        );

        assert_eq!(model.gpu_card_temp_str, "65°C");
        assert_eq!(model.tui_fan_str, "Auto");
        assert_eq!(model.oneshot_cpu_str, "50.0C");
        assert_eq!(model.oneshot_gpu_str, "65.0C");
        assert_eq!(model.oneshot_nvme_str, "-");
        assert_eq!(model.oneshot_fan_str, "Auto");
        assert_eq!(model.peak_c, Some(65.0));
        assert_eq!(model.thermal_headroom_c(100.0), Some(35));
    }

    #[test]
    fn test_split_domains_with_npu() {
        let inputs = RawThermalInputs {
            cpu_package_c: Some(45.0),
            acpi_thermal_c: None,
            gpu_c: Some(55.0),
            npu_c: Some(40.0),
            nvme_composite_c: Some(35.0),
            fan_rpm: Some(1500),
            is_unprivileged: false,
            thermal_status: None,
            extra_zones: Vec::new(),
        };

        let model = ThermalDisplayModel::process(&inputs, ThermalTopology::SplitDomains);

        assert_eq!(model.zones.len(), 4);
        assert_eq!(model.zones[0].label, "CPU");
        assert_eq!(model.zones[0].short_label, "CPU");
        assert_eq!(model.zones[0].value_str, "45°C");
        assert!(!model.zones[0].is_shared_domain);

        assert_eq!(model.zones[1].label, "GPU");
        assert_eq!(model.zones[1].short_label, "GPU");
        assert_eq!(model.zones[1].value_str, "55°C");
        assert!(!model.zones[1].is_shared_domain);

        assert_eq!(model.zones[2].label, "NPU");
        assert_eq!(model.zones[2].short_label, "NPU");
        assert_eq!(model.zones[2].value_str, "40°C");
        assert!(!model.zones[2].is_shared_domain);

        assert_eq!(model.zones[3].label, "NVMe");
        assert_eq!(model.zones[3].short_label, "NVMe");
        assert_eq!(model.zones[3].value_str, "35°C");
        assert!(!model.zones[3].is_shared_domain);

        assert_eq!(model.gpu_card_temp_str, "55°C");
        assert_eq!(model.oneshot_cpu_str, "45.0C");
        assert_eq!(model.oneshot_gpu_str, "55.0C");
        assert_eq!(model.oneshot_nvme_str, "35.0C");
        assert_eq!(model.oneshot_fan_str, "1500 RPM");
        assert_eq!(model.peak_c, Some(55.0));
        assert_eq!(model.thermal_headroom_c(100.0), Some(45));
    }

    #[test]
    fn test_split_domains_without_npu() {
        let inputs = RawThermalInputs {
            cpu_package_c: Some(60.0),
            acpi_thermal_c: None,
            gpu_c: None,
            npu_c: None,
            nvme_composite_c: None,
            fan_rpm: None,
            is_unprivileged: false,
            thermal_status: None,
            extra_zones: Vec::new(),
        };

        let model = ThermalDisplayModel::process(&inputs, ThermalTopology::SplitDomains);

        assert_eq!(model.zones.len(), 3);
        assert_eq!(model.zones[0].label, "CPU");
        assert_eq!(model.zones[1].label, "GPU");
        assert_eq!(model.zones[1].value_str, "-");
        assert_eq!(model.zones[2].label, "NVMe");

        assert_eq!(model.gpu_card_temp_str, "-");
        assert_eq!(model.oneshot_gpu_str, "-");
        assert_eq!(model.peak_c, Some(60.0));
    }

    #[test]
    fn test_unprivileged_not_elevated() {
        let inputs = RawThermalInputs {
            cpu_package_c: None,
            acpi_thermal_c: None,
            gpu_c: None,
            npu_c: None,
            nvme_composite_c: None,
            fan_rpm: None,
            is_unprivileged: true,
            thermal_status: None,
            extra_zones: Vec::new(),
        };

        let model = ThermalDisplayModel::process(&inputs, ThermalTopology::UnifiedComputeTile);

        assert_eq!(model.zones[0].value_str, "- (not elevated)");
        assert_eq!(model.zones[0].temp_c, None);
        assert_eq!(model.gpu_card_temp_str, "-");
        assert_eq!(model.oneshot_cpu_str, "n/a (not elevated)");
        assert_eq!(model.oneshot_gpu_str, "-");
        assert_eq!(model.oneshot_nvme_str, "-");
        assert_eq!(model.oneshot_fan_str, "Auto");
        assert_eq!(model.peak_c, None);
        assert_eq!(model.thermal_headroom_c(100.0), None);
    }

    #[test]
    fn test_thermal_status_containing_not_elevated() {
        let inputs = RawThermalInputs {
            cpu_package_c: None,
            acpi_thermal_c: None,
            gpu_c: None,
            npu_c: None,
            nvme_composite_c: None,
            fan_rpm: None,
            is_unprivileged: false,
            thermal_status: Some("temperature not available (not elevated)".to_string()),
            extra_zones: Vec::new(),
        };

        let model = ThermalDisplayModel::process(&inputs, ThermalTopology::UnifiedComputeTile);

        assert_eq!(model.zones[0].value_str, "- (not elevated)");
        assert_eq!(
            model.oneshot_cpu_str,
            "n/a (temperature not available (not elevated))"
        );
    }

    #[test]
    fn test_custom_thermal_status() {
        let inputs = RawThermalInputs {
            cpu_package_c: None,
            acpi_thermal_c: None,
            gpu_c: None,
            npu_c: None,
            nvme_composite_c: None,
            fan_rpm: None,
            is_unprivileged: false,
            thermal_status: Some("sensor error".to_string()),
            extra_zones: Vec::new(),
        };

        let model = ThermalDisplayModel::process(&inputs, ThermalTopology::UnifiedComputeTile);

        assert_eq!(model.zones[0].value_str, "-");
        assert_eq!(model.oneshot_cpu_str, "n/a (sensor error)");
    }

    #[test]
    fn test_acpi_thermal_fallback() {
        let inputs = RawThermalInputs {
            cpu_package_c: None,
            acpi_thermal_c: Some(48.2),
            gpu_c: None,
            npu_c: None,
            nvme_composite_c: None,
            fan_rpm: None,
            is_unprivileged: false,
            thermal_status: None,
            extra_zones: Vec::new(),
        };

        let model = ThermalDisplayModel::process(&inputs, ThermalTopology::UnifiedComputeTile);

        assert_eq!(model.zones[0].value_str, "48°C");
        assert_eq!(model.zones[0].temp_c, Some(48));
        assert_eq!(model.gpu_card_temp_str, "48°C (SoC)");
        assert_eq!(model.oneshot_cpu_str, "48.2C");
        assert_eq!(model.oneshot_gpu_str, "shared (SoC PKG)");
        assert_eq!(model.peak_c, Some(48.2));
    }

    #[test]
    fn test_thermal_headroom_clamping() {
        let inputs = RawThermalInputs {
            cpu_package_c: Some(105.0),
            acpi_thermal_c: None,
            gpu_c: None,
            npu_c: None,
            nvme_composite_c: None,
            fan_rpm: None,
            is_unprivileged: false,
            thermal_status: None,
            extra_zones: Vec::new(),
        };

        let model = ThermalDisplayModel::process(&inputs, ThermalTopology::UnifiedComputeTile);

        assert_eq!(model.thermal_headroom_c(100.0), Some(0));
    }

    #[test]
    fn test_fan_formatting() {
        let inputs = RawThermalInputs {
            fan_rpm: Some(500),
            ..Default::default()
        };

        let model = ThermalDisplayModel::process(&inputs, ThermalTopology::UnifiedComputeTile);

        assert_eq!(model.oneshot_fan_str, "500 RPM");
        assert_eq!(model.tui_fan_str, " 500 RPM");
    }

    #[test]
    fn test_serde_roundtrip() {
        let topology = ThermalTopology::UnifiedComputeTile;
        let json = serde_json::to_string(&topology).unwrap();
        let deserialized: ThermalTopology = serde_json::from_str(&json).unwrap();
        assert_eq!(topology, deserialized);

        let inputs = RawThermalInputs {
            cpu_package_c: Some(42.0),
            ..Default::default()
        };
        let model = ThermalDisplayModel::process(&inputs, ThermalTopology::UnifiedComputeTile);
        let json = serde_json::to_string(&model).unwrap();
        let deserialized: ThermalDisplayModel = serde_json::from_str(&json).unwrap();
        assert_eq!(model, deserialized);
    }

    #[test]
    fn test_extra_zones_multi_domain_board() {
        let inputs = RawThermalInputs {
            cpu_package_c: Some(46.0),
            gpu_c: Some(50.0),
            npu_c: Some(44.0),
            extra_zones: vec![
                ("RAM".to_string(), "RAM".to_string(), Some(42.0)),
                ("PMIC".to_string(), "PMIC".to_string(), Some(58.0)),
            ],
            ..Default::default()
        };

        let model = ThermalDisplayModel::process(&inputs, ThermalTopology::SplitDomains);

        assert_eq!(model.zones.len(), 6);
        assert_eq!(model.zones[4].label, "RAM");
        assert_eq!(model.zones[4].value_str, "42°C");
        assert_eq!(model.zones[5].label, "PMIC");
        assert_eq!(model.zones[5].value_str, "58°C");
        assert_eq!(model.peak_c, Some(58.0));
        assert_eq!(model.thermal_headroom_c(100.0), Some(42));
    }
}
