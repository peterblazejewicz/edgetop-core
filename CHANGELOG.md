# Changelog

Numbers come from the consumers' board logs: ventop-ai on two Arduino Ventuno Q boards
(`ventop-ai/docs/experiments/2026-12-13-*.md`). edgetop-core has no measurements of its own.

## [Unreleased]

### Added
- **`prof`: optional per-section CPU-time profiling.** `prof::section("name")` / `prof::time`
  measure thread CPU time (`CLOCK_THREAD_CPUTIME_ID`) and wall time per nested section path when
  `EDGETOP_PROF=1` (stderr) or `EDGETOP_PROF=<file>`; one JSON line per `EDGETOP_PROF_EVERY` ticks
  (default 10) and at exit. Off, a section is one relaxed atomic load; on targets other than
  Linux it is always off. The stream loop (`tick`, `collect`, `events`, `summary`, `emit`) and
  the MCP servers (`mcp.request`, `mcp.get_ai_diagnostics`, `mcp.get_telemetry_snapshot`,
  `collect`, `serialize`, `parse`, `write`) are instrumented.

### Changed
- **MCP servers reuse a snapshot younger than `MCP_SNAPSHOT_REUSE` (250 ms).** The stdio server
  and the HTTP JSON-RPC requests of `run_mcp_http_server` answer `get_ai_diagnostics`,
  `get_telemetry_snapshot` and the diagnostics/snapshot resources from the last snapshot when its
  collect started less than 250 ms ago, so an agent that asks for the diagnostics and then the
  full snapshot pays for one collect, not two. Values can be up to 250 ms older; responses are
  otherwise unchanged. `handle_mcp_request`, `/health` and SSE frames collect every time.
- **MCP stdio writes each response with one `write`.** The response is serialized into a buffer
  kept across requests, newline included, instead of a new `String` per response and `writeln!`,
  which wrote a line longer than stdout's 1 KiB buffer (the 5.5 kB snapshot) and its newline in
  two `write` calls. Output bytes are unchanged.

## [0.3.0] - 2026-12-13

### Changed (breaking)
- **`SummaryAccumulator` keeps a compact record per tick, and only from the first marker.** The
  public field `samples: Vec<SummarySample>` (288 B per tick) is replaced by
  `phase_records: Vec<PhaseRecord>` (a small `Copy` struct with the fields the marker report reads).
  `tracked_proc_names` holds each name once instead of one string per tick.
  Reports are unchanged: 2,000 random runs (23,624 marker intervals) give the same intervals and
  the same report text as 0.2.1.
  ventop-ai, 30 min at 500 ms on a Ventuno Q, RSS growth with `--summary`: 0.2.1 +64 kB/min ->
  0.3.0 +19 kB/min without markers, +66 -> +34 kB/min with a marker every 5 min. What remains is
  the per-metric values kept for the exact min, median, p90 and max.

## [0.2.1] - 2026-12-13

### Fixed
- **`--summary` memory**: stored samples no longer copy the temperature list, the thermal status
  and the marker string, which are kept elsewhere. 0.2.0 grew +111 kB/min at 500 ms in ventop-ai
  (8 min soak).
- **MCP snapshot payload**: the default `mcp_snapshot_payload` goes through JSON text, so f32
  values keep their short form (`63.8`, not `63.79999923706055`; about 100 B per snapshot).

## [0.2.0] - 2026-12-13

### Changed (breaking)
- **Snapshots need only `Serialize`** (was `Serialize + Deserialize`).

### Added
- **`EdgePlatform::attach_events`**: lifecycle events go to the platform before the line is written.
- **MCP payload hooks** `mcp_diagnostics_payload` and `mcp_snapshot_payload`.
- **`STREAM_END` marker** ends the stream; `thermal_status` and `include_raw_thermals` in summary and MCP.
- **`ThermalDisplayModel`** in `thermal_view`.

### Fixed
- **procfs files are read to EOF**: a short `read()` was taken as EOF, so `/proc/interrupts`
  (20.5 KB on a Ventuno Q, about 4 KB per read) was cut and the CDSP GLINK interrupt rate read 0.
- **HTTP MCP: an open SSE stream blocked every other request** (a POST timed out after 5 s). Each
  SSE stream runs on its own thread, at most 4; a 5th gets `503`. A POST with a stream open: 3.3 ms.
- **MCP tool results are compact JSON**: ventop-ai snapshot text 7.6 -> 5.4 kB, diagnostics
  0.97 -> 0.82 kB.

## [0.1.0] - 2026-11-04

First release: drift-compensated NDJSON stream with `--mark-file` markers and process lifecycle
events, summary statistics, `llama-server` `/slots` poller, MCP server (stdio, HTTP/SSE), file
cache with negative lookups, CLI parsing and schema output, Windows console UTF-8 setup.
