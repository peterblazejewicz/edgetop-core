// SPDX-License-Identifier: MIT OR BSD-3-Clause
// Copyright (c) 2026 Piotr Błażejewicz and contributors

use crate::{PlatformMetadata, SchemaField};
use std::fmt::Write as _;

/// Formats the schema field dictionary as a human-readable columnar table.
pub fn format_schema_table(meta: &PlatformMetadata, fields: &[SchemaField]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} TELEMETRY SCHEMA & FIELD DICTIONARY (v{})",
        meta.binary_name.to_uppercase(),
        meta.version
    );
    let _ = writeln!(
        out,
        "================================================================================"
    );
    let _ = writeln!(out, "{:<32} {:<12} DESCRIPTION", "FIELD", "TYPE");
    let _ = writeln!(
        out,
        "--------------------------------------------------------------------------------"
    );
    for f in fields {
        let _ = writeln!(
            out,
            "{:<32} {:<12} {}",
            f.field, f.field_type, f.description
        );
    }
    out
}

/// Print comprehensive JSON schema and tabular field dictionary to stdout.
pub fn print_schema(meta: &PlatformMetadata, schema_json: &str, fields: &[SchemaField]) {
    print!("{}", format_schema_table(meta, fields));
    println!();
    println!("JSON SCHEMA DRAFT (draft/2020-12):");
    println!("--------------------------------------------------------------------------------");
    println!("{}", schema_json);
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_META: PlatformMetadata = PlatformMetadata {
        binary_name: "edgetop-test",
        board_name: "Test Board",
        description: "Test Monitor",
        version: "1.0.0",
        default_idle_baseline_w: 10.0,
        default_stream_interval_ms: 200,
        mcp_server_name: "edgetop-test",
        mcp_scheme: "edgetest",
        default_mark_file: "/tmp/test.mark",
        accelerator_name: "Test Accelerator",
    };

    static TEST_FIELDS: &[SchemaField] = &[
        SchemaField {
            field: "timestamp_unix",
            field_type: "u64",
            description: "Unix epoch timestamp in seconds",
        },
        SchemaField {
            field: "power_w",
            field_type: "f64?",
            description: "Live board power in Watts",
        },
    ];

    #[test]
    fn test_format_schema_table() {
        let formatted = format_schema_table(&TEST_META, TEST_FIELDS);
        assert!(
            formatted.is_ascii(),
            "Schema table must be 100% 7-bit ASCII"
        );
        assert!(formatted.contains("EDGETOP-TEST TELEMETRY SCHEMA"));
        assert!(formatted.contains("timestamp_unix"));
        assert!(formatted.contains("u64"));
        assert!(formatted.contains("Unix epoch timestamp in seconds"));
        assert!(formatted.contains("power_w"));
    }
}
