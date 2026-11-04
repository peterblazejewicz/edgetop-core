// SPDX-License-Identifier: MIT OR BSD-3-Clause
// Copyright (c) 2026 Piotr Błażejewicz and contributors

use crate::PlatformMetadata;

/// Options parsed from command-line arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct CliOptions {
    pub interval_ms: u64,
    pub duration_secs: Option<u64>,
    pub summary: bool,
    pub active_threshold_pct: f32,
    pub calibrate_idle: bool,
    pub idle_baseline_w: Option<f64>,
    pub mark_file: Option<String>,
    pub tracked_processes: Vec<String>,
    pub include_threads: bool,
}

impl Default for CliOptions {
    fn default() -> Self {
        Self {
            interval_ms: 200,
            duration_secs: None,
            summary: false,
            active_threshold_pct: 50.0,
            calibrate_idle: false,
            idle_baseline_w: None,
            mark_file: None,
            tracked_processes: Vec::new(),
            include_threads: false,
        }
    }
}

/// Action determined by the parsed command-line arguments.
#[derive(Debug, Clone, PartialEq)]
pub enum CliAction {
    RunTui(CliOptions),
    Json(CliOptions),
    Oneshot(CliOptions),
    Stream(CliOptions),
    McpStdio(CliOptions),
    McpHttp(String, CliOptions),
    PrintSchema,
    PrintHelp,
    PrintVersion,
}

/// Parse command-line arguments according to standard platform flags.
pub fn parse_args<I, T>(args: I, meta: &PlatformMetadata) -> Result<CliAction, String>
where
    I: IntoIterator<Item = T>,
    T: AsRef<str>,
{
    let args_vec: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();

    let mut tracked_procs: Vec<String> = Vec::new();
    let mut stream_ms: Option<u64> = None;
    let mut duration_secs: Option<u64> = None;
    let mut summary_mode = false;
    let mut active_threshold_pct: f32 = 50.0;
    let mut mark_file: Option<String> = None;
    let mut json_mode = false;
    let mut oneshot_mode = false;
    let mut include_threads = false;
    let mut calibrate_idle = false;
    let mut idle_baseline_w: Option<f64> = None;
    let mut mcp_stdio = false;
    let mut mcp_listen: Option<String> = None;
    let mut explicit_stream = false;

    let mut i = 1;
    while i < args_vec.len() {
        let arg = args_vec[i].as_str();
        match arg {
            "-h" | "--help" => return Ok(CliAction::PrintHelp),
            "-v" | "--version" => return Ok(CliAction::PrintVersion),
            "--schema" => return Ok(CliAction::PrintSchema),
            "-j" | "--json" => {
                json_mode = true;
            }
            "-1" | "--oneshot" | "--snapshot" => {
                oneshot_mode = true;
            }
            "-t" | "--threads" => {
                include_threads = true;
            }
            "--summary" => {
                summary_mode = true;
            }
            "--calibrate-idle" => {
                calibrate_idle = true;
            }
            "--mcp" => {
                mcp_stdio = true;
            }
            "-s" | "--stream" => {
                explicit_stream = true;
                if i + 1 < args_vec.len() && !args_vec[i + 1].starts_with('-') {
                    i += 1;
                    match args_vec[i].parse::<u64>() {
                        Ok(ms) => stream_ms = Some(ms),
                        Err(_) => {
                            return Err(format!(
                                "error: invalid value '{}' for '{}'",
                                args_vec[i],
                                args_vec[i - 1]
                            ));
                        }
                    }
                } else if stream_ms.is_none() {
                    stream_ms = Some(meta.default_stream_interval_ms);
                }
            }
            "-w" | "--watch" => {
                explicit_stream = true;
                if i + 1 < args_vec.len() && !args_vec[i + 1].starts_with('-') {
                    i += 1;
                    match args_vec[i].parse::<u64>() {
                        Ok(s) => stream_ms = Some(s * 1000),
                        Err(_) => {
                            return Err(format!(
                                "error: invalid value '{}' for '{}'",
                                args_vec[i],
                                args_vec[i - 1]
                            ));
                        }
                    }
                } else if stream_ms.is_none() {
                    stream_ms = Some(1000);
                }
            }
            "-d" | "--duration" => {
                if i + 1 < args_vec.len() && !args_vec[i + 1].starts_with('-') {
                    i += 1;
                    match args_vec[i].parse::<u64>() {
                        Ok(d) => duration_secs = Some(d),
                        Err(_) => {
                            return Err(format!(
                                "error: invalid value '{}' for '{}'",
                                args_vec[i],
                                args_vec[i - 1]
                            ));
                        }
                    }
                } else {
                    return Err(format!("error: option requires an argument: '{}'", arg));
                }
            }
            "--active-threshold-pct" => {
                if i + 1 < args_vec.len() && !args_vec[i + 1].starts_with('-') {
                    i += 1;
                    match args_vec[i].parse::<f32>() {
                        Ok(pct) => active_threshold_pct = pct,
                        Err(_) => {
                            return Err(format!(
                                "error: invalid value '{}' for '{}'",
                                args_vec[i],
                                args_vec[i - 1]
                            ));
                        }
                    }
                } else {
                    return Err(format!("error: option requires an argument: '{}'", arg));
                }
            }
            "--idle-baseline-w" => {
                if i + 1 < args_vec.len() && !args_vec[i + 1].starts_with('-') {
                    i += 1;
                    match args_vec[i].parse::<f64>() {
                        Ok(w) => idle_baseline_w = Some(w),
                        Err(_) => {
                            return Err(format!(
                                "error: invalid value '{}' for '{}'",
                                args_vec[i],
                                args_vec[i - 1]
                            ));
                        }
                    }
                } else {
                    return Err(format!("error: option requires an argument: '{}'", arg));
                }
            }
            "--mark-file" => {
                if i + 1 < args_vec.len() && !args_vec[i + 1].starts_with('-') {
                    i += 1;
                    mark_file = Some(args_vec[i].clone());
                } else {
                    return Err(format!("error: option requires an argument: '{}'", arg));
                }
            }
            "-p" | "--proc" => {
                if i + 1 < args_vec.len() && !args_vec[i + 1].starts_with('-') {
                    i += 1;
                    for p in args_vec[i].split(',') {
                        let trimmed = p.trim();
                        if !trimmed.is_empty() {
                            tracked_procs.push(trimmed.to_string());
                        }
                    }
                } else {
                    return Err(format!("error: option requires an argument: '{}'", arg));
                }
            }
            "--mcp-port" => {
                if i + 1 < args_vec.len() && !args_vec[i + 1].starts_with('-') {
                    i += 1;
                    match args_vec[i].parse::<u16>() {
                        Ok(port) => mcp_listen = Some(format!("0.0.0.0:{}", port)),
                        Err(_) => {
                            return Err(format!(
                                "error: invalid value '{}' for '{}'",
                                args_vec[i],
                                args_vec[i - 1]
                            ));
                        }
                    }
                } else {
                    return Err(format!("error: option requires an argument: '{}'", arg));
                }
            }
            "--mcp-listen" => {
                if i + 1 < args_vec.len() && !args_vec[i + 1].starts_with('-') {
                    i += 1;
                    mcp_listen = Some(args_vec[i].clone());
                } else {
                    return Err(format!("error: option requires an argument: '{}'", arg));
                }
            }
            other => {
                return Err(format!("error: unexpected argument '{}' found", other));
            }
        }
        i += 1;
    }

    let interval_ms = stream_ms.unwrap_or(meta.default_stream_interval_ms);
    let opts = CliOptions {
        interval_ms,
        duration_secs,
        summary: summary_mode,
        active_threshold_pct,
        calibrate_idle,
        idle_baseline_w,
        mark_file,
        tracked_processes: tracked_procs,
        include_threads,
    };

    if mcp_stdio {
        Ok(CliAction::McpStdio(opts))
    } else if let Some(addr) = mcp_listen {
        Ok(CliAction::McpHttp(addr, opts))
    } else if json_mode {
        Ok(CliAction::Json(opts))
    } else if oneshot_mode {
        Ok(CliAction::Oneshot(opts))
    } else if explicit_stream {
        Ok(CliAction::Stream(opts))
    } else {
        Ok(CliAction::RunTui(opts))
    }
}

/// Format the CLI help message.
pub fn format_help(meta: &PlatformMetadata) -> String {
    format!(
        "{binary} {version} - {board} {description}\n\n\
        USAGE:\n    {binary} [OPTIONS]\n\n\
        OPTIONS:\n\
            -j, --json               Output a single JSON telemetry snapshot to stdout and exit\n\
            -1, --oneshot            Output a single plaintext telemetry snapshot to stdout and exit\n\
            -s, --stream [MS]        Stream continuous NDJSON snapshots at interval in ms (default: {interval}ms)\n\
            -w, --watch [SECS]       Stream continuous NDJSON snapshots at interval in seconds (default: 1s)\n\
            -d, --duration <SECS>    Run streaming session for specified duration in seconds and exit\n\
            --summary                Print run summary report (min/median/p90/max) at stream exit\n\
            --active-threshold-pct <PCT> CPU threshold % for tracked process co-activity (default: 50.0)\n\
            --calibrate-idle         Calibrate board idle power baseline at startup from live sensor\n\
            --idle-baseline-w <W>    Override board idle power baseline in Watts (default: {baseline:.1} W)\n\
            --mark-file <PATH>       Inject phase event markers from file into top-level .marker field\n\
            --mcp                    Run headless Model Context Protocol (MCP) JSON-RPC 2.0 server over stdio\n\
            --mcp-port <PORT>        Run headless MCP HTTP + SSE streaming server on 0.0.0.0:<PORT>\n\
            --mcp-listen <ADDR:PORT> Run headless MCP HTTP + SSE streaming server on <ADDR:PORT>\n\
            --schema                 Print comprehensive JSON schema & field dictionary and exit\n\
            -p, --proc <NAMES>       Track specific processes & thread-to-core placement (comma-separated)\n\
            -t, --threads            Include thread-level placement detail in JSON stream\n\
            -v, --version            Print version information and exit\n\
            -h, --help               Print this help message and exit\n",
        binary = meta.binary_name,
        version = meta.version,
        board = meta.board_name,
        description = meta.description,
        interval = meta.default_stream_interval_ms,
        baseline = meta.default_idle_baseline_w,
    )
}

/// Print help message to stdout.
pub fn print_help(meta: &PlatformMetadata) {
    print!("{}", format_help(meta));
}

/// Print version string to stdout.
pub fn print_version(meta: &PlatformMetadata) {
    println!("{} {}", meta.binary_name, meta.version);
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_META: PlatformMetadata = PlatformMetadata {
        binary_name: "edgetop",
        board_name: "Generic Board",
        description: "System Monitor",
        version: "0.1.0",
        default_idle_baseline_w: 12.0,
        default_stream_interval_ms: 200,
        mcp_server_name: "edgetop",
        mcp_scheme: "edgetop",
        default_mark_file: "/tmp/edge.mark",
        accelerator_name: "Accelerator",
    };

    #[test]
    fn test_cli_help_and_version() {
        let act1 = parse_args(["edgetop", "-h"], &TEST_META).unwrap();
        assert_eq!(act1, CliAction::PrintHelp);

        let act2 = parse_args(["edgetop", "--version"], &TEST_META).unwrap();
        assert_eq!(act2, CliAction::PrintVersion);

        let act3 = parse_args(["edgetop", "--schema"], &TEST_META).unwrap();
        assert_eq!(act3, CliAction::PrintSchema);
    }

    #[test]
    fn test_cli_json_and_oneshot() {
        let act1 = parse_args(["edgetop", "--json"], &TEST_META).unwrap();
        match act1 {
            CliAction::Json(opts) => assert_eq!(opts.interval_ms, 200),
            _ => panic!("Expected Json action"),
        }

        let act2 = parse_args(["edgetop", "-1", "-p", "llama,router"], &TEST_META).unwrap();
        match act2 {
            CliAction::Oneshot(opts) => {
                assert_eq!(opts.tracked_processes, vec!["llama", "router"])
            }
            _ => panic!("Expected Oneshot action"),
        }
    }

    #[test]
    fn test_cli_streaming_flags() {
        // -s with custom ms
        let act1 = parse_args(["edgetop", "-s", "500", "--summary"], &TEST_META).unwrap();
        match act1 {
            CliAction::Stream(opts) => {
                assert_eq!(opts.interval_ms, 500);
                assert!(opts.summary);
            }
            _ => panic!("Expected Stream action"),
        }

        // -w watch seconds
        let act2 = parse_args(["edgetop", "--watch", "2", "-d", "10"], &TEST_META).unwrap();
        match act2 {
            CliAction::Stream(opts) => {
                assert_eq!(opts.interval_ms, 2000);
                assert_eq!(opts.duration_secs, Some(10));
            }
            _ => panic!("Expected Stream action"),
        }
    }

    #[test]
    fn test_cli_mcp_flags() {
        let act1 = parse_args(["edgetop", "--mcp"], &TEST_META).unwrap();
        assert!(matches!(act1, CliAction::McpStdio(_)));

        let act2 = parse_args(["edgetop", "--mcp-port", "8765"], &TEST_META).unwrap();
        match act2 {
            CliAction::McpHttp(addr, _) => assert_eq!(addr, "0.0.0.0:8765"),
            _ => panic!("Expected McpHttp action"),
        }

        let act3 = parse_args(["edgetop", "--mcp-listen", "127.0.0.1:9000"], &TEST_META).unwrap();
        match act3 {
            CliAction::McpHttp(addr, _) => assert_eq!(addr, "127.0.0.1:9000"),
            _ => panic!("Expected McpHttp action"),
        }
    }

    #[test]
    fn test_cli_options_parsing() {
        let act = parse_args(
            [
                "edgetop",
                "--calibrate-idle",
                "--idle-baseline-w",
                "15.5",
                "--active-threshold-pct",
                "35.0",
                "--mark-file",
                "/tmp/marker.txt",
                "-t",
            ],
            &TEST_META,
        )
        .unwrap();

        match act {
            CliAction::RunTui(opts) => {
                assert!(opts.calibrate_idle);
                assert_eq!(opts.idle_baseline_w, Some(15.5));
                assert_eq!(opts.active_threshold_pct, 35.0);
                assert_eq!(opts.mark_file, Some("/tmp/marker.txt".to_string()));
                assert!(opts.include_threads);
            }
            _ => panic!("Expected RunTui action"),
        }
    }

    #[test]
    fn test_cli_error_handling() {
        // Unknown argument
        let err1 = parse_args(["edgetop", "--nonexistent"], &TEST_META);
        assert!(err1.is_err());
        assert!(err1.unwrap_err().contains("unexpected argument"));

        // Missing argument for option
        let err2 = parse_args(["edgetop", "--duration"], &TEST_META);
        assert!(err2.is_err());
        assert!(err2.unwrap_err().contains("option requires an argument"));

        // Invalid value
        let err3 = parse_args(["edgetop", "--mcp-port", "not_a_port"], &TEST_META);
        assert!(err3.is_err());
        assert!(err3.unwrap_err().contains("invalid value"));

        // Invalid stream ms
        let err4 = parse_args(["edgetop", "-s", "abc"], &TEST_META);
        assert!(err4.is_err());

        // Invalid watch secs
        let err5 = parse_args(["edgetop", "-w", "xyz"], &TEST_META);
        assert!(err5.is_err());

        // Missing active-threshold-pct value
        let err6 = parse_args(["edgetop", "--active-threshold-pct"], &TEST_META);
        assert!(err6.is_err());
    }

    #[test]
    fn test_format_help_content() {
        let help = format_help(&TEST_META);
        assert!(help.contains("edgetop 0.1.0 - Generic Board System Monitor"));
        assert!(help.contains("--json"));
        assert!(help.contains("--stream [MS]"));
        assert!(help.contains("--mcp"));
    }
}
