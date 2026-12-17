// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 Piotr Błażejewicz and contributors

use crate::{EdgePlatform, TickContext};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long the MCP servers reuse the last snapshot for the next `get_ai_diagnostics`,
/// `get_telemetry_snapshot` or snapshot/diagnostics resource request, instead of collecting a
/// new one. An agent often asks for the diagnostics and the full snapshot back to back; each
/// collect costs a full tick. The age counts from the start of the collect, so the values of a
/// reused snapshot are at most this old. `Duration::ZERO` turns reuse off.
pub const MCP_SNAPSHOT_REUSE: Duration = Duration::from_millis(250);

/// The last snapshot collected for an MCP request and when its collect started.
struct SnapshotCache<S> {
    max_age: Duration,
    last: Option<(Instant, S)>,
}

impl<S> SnapshotCache<S> {
    fn new(max_age: Duration) -> Self {
        Self {
            max_age,
            last: None,
        }
    }

    /// The cached snapshot if it is younger than `max_age`, else a new one from `platform`.
    fn get_or_collect<P: EdgePlatform<Snapshot = S>>(&mut self, platform: &mut P) -> &S {
        let fresh = matches!(&self.last, Some((at, _)) if at.elapsed() < self.max_age);
        if !fresh {
            let at = Instant::now();
            let snap = crate::prof::time("collect", || {
                platform.collect_snapshot(&TickContext::default())
            });
            self.last = Some((at, snap));
        }
        let (_, snap) = self.last.as_ref().expect("set above");
        snap
    }
}

/// Handle a single MCP JSON-RPC 2.0 request and return an optional JSON-RPC response.
/// Notifications (requests without an `id`) return `None`.
///
/// Every snapshot tool or resource request collects a new snapshot; the stdio and HTTP servers
/// reuse one for [`MCP_SNAPSHOT_REUSE`].
pub fn handle_mcp_request<P: EdgePlatform>(
    platform: &mut P,
    req: &Value,
    mark_file: Option<&str>,
) -> Option<Value> {
    handle_request(
        platform,
        &mut SnapshotCache::new(Duration::ZERO),
        req,
        mark_file,
    )
}

fn handle_request<P: EdgePlatform>(
    platform: &mut P,
    cache: &mut SnapshotCache<P::Snapshot>,
    req: &Value,
    mark_file: Option<&str>,
) -> Option<Value> {
    let id = req.get("id")?.clone();
    let method = req
        .get("method")
        .and_then(|m| m.as_str())
        .unwrap_or_default();
    let meta = platform.metadata().clone();

    match method {
        "initialize" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": {
                    "tools": { "listChanged": false },
                    "resources": { "subscribe": false, "listChanged": false }
                },
                "serverInfo": {
                    "name": meta.mcp_server_name,
                    "version": meta.version
                }
            }
        })),
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {}
        })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "tools": [
                    {
                        "name": "get_ai_diagnostics",
                        "description": format!(
                            "Get synthesized AI-focused board health diagnostics, active bottlenecks, {} inference status, thermal headroom, and tuning recommendations for {}.",
                            meta.accelerator_name, meta.board_name
                        ),
                        "inputSchema": {
                            "type": "object",
                            "properties": {},
                            "required": []
                        }
                    },
                    {
                        "name": "get_telemetry_snapshot",
                        "description": format!(
                            "Capture a complete 1:1 hardware telemetry snapshot across CPU clusters, {}, GPU, RAM, Storage, Network, and Thermals for {}.",
                            meta.accelerator_name, meta.board_name
                        ),
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "include_raw_thermals": {
                                    "type": "boolean",
                                    "description": "Whether to retain raw sensor zones in the response."
                                }
                            },
                            "required": []
                        }
                    },
                    {
                        "name": "get_hardware_schema",
                        "description": format!(
                            "Return the self-describing JSON schema and hardware unit dictionary for {}.",
                            meta.binary_name
                        ),
                        "inputSchema": {
                            "type": "object",
                            "properties": {},
                            "required": []
                        }
                    },
                    {
                        "name": "inject_stream_marker",
                        "description": "Write a phase/task marker into the marker file to bracket benchmark intervals.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "marker": {
                                    "type": "string",
                                    "description": "Marker label (e.g. 'prefill_start', 'decode_phase', 'stress_end')."
                                }
                            },
                            "required": ["marker"]
                        }
                    }
                ]
            }
        })),
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
            let tool_name = params
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or_default();
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

            match tool_name {
                "get_ai_diagnostics" => {
                    let _s = crate::prof::section("mcp.get_ai_diagnostics");
                    let snap = cache.get_or_collect(platform);
                    let text = crate::prof::time("serialize", || {
                        let payload = platform.mcp_diagnostics_payload(snap);
                        serde_json::to_string(&payload).unwrap_or_default()
                    });
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": text }],
                            "isError": false
                        }
                    }))
                }
                "get_telemetry_snapshot" => {
                    let include_raw_thermals =
                        args.get("include_raw_thermals").and_then(|v| v.as_bool());
                    let _s = crate::prof::section("mcp.get_telemetry_snapshot");
                    let snap = cache.get_or_collect(platform);
                    let text = crate::prof::time("serialize", || {
                        platform.mcp_snapshot_json(snap, include_raw_thermals)
                    });
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": text }],
                            "isError": false
                        }
                    }))
                }
                "get_hardware_schema" => {
                    let schema = platform.schema_json();
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": schema }],
                            "isError": false
                        }
                    }))
                }
                "inject_stream_marker" => {
                    let marker = args
                        .get("marker")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    let path_str = mark_file.unwrap_or(meta.default_mark_file);
                    let resolved = crate::file_cache::resolve_sysfs_path(path_str);
                    match std::fs::write(&resolved, format!("{}\n", marker)) {
                        Ok(_) => Some(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{
                                    "type": "text",
                                    "text": format!("Marker '{}' written to {}", marker, resolved.display())
                                }],
                                "isError": false
                            }
                        })),
                        Err(e) => Some(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{
                                    "type": "text",
                                    "text": format!("Failed to write marker: {}", e)
                                }],
                                "isError": true
                            }
                        })),
                    }
                }
                other => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32601,
                        "message": format!("Unknown tool: {}", other)
                    }
                })),
            }
        }
        "resources/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "resources": [
                    {
                        "uri": format!("{}://diagnostics/live", meta.mcp_scheme),
                        "name": format!("{} Live AI Diagnostics", meta.board_name),
                        "mimeType": "application/json",
                        "description": "High-level AI diagnostic status, bottleneck flags, and tuning recommendations."
                    },
                    {
                        "uri": format!("{}://telemetry/snapshot", meta.mcp_scheme),
                        "name": format!("{} Full Hardware Telemetry Snapshot", meta.board_name),
                        "mimeType": "application/json",
                        "description": "Complete hardware telemetry snapshot."
                    },
                    {
                        "uri": format!("{}://telemetry/schema", meta.mcp_scheme),
                        "name": format!("{} Telemetry Schema Dictionary", meta.board_name),
                        "mimeType": "application/json",
                        "description": "Self-describing field definitions and units."
                    }
                ]
            }
        })),
        "resources/read" => {
            let uri = req
                .get("params")
                .and_then(|p| p.get("uri"))
                .and_then(|u| u.as_str())
                .unwrap_or_default();

            let diag_uri = format!("{}://diagnostics/live", meta.mcp_scheme);
            let snap_uri = format!("{}://telemetry/snapshot", meta.mcp_scheme);
            let schema_uri = format!("{}://telemetry/schema", meta.mcp_scheme);

            if uri == diag_uri {
                let snap = cache.get_or_collect(platform);
                let diag = platform.extract_diagnostics(snap);
                let text = serde_json::to_string(&diag).unwrap_or_default();
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "contents": [{
                            "uri": uri,
                            "mimeType": "application/json",
                            "text": text
                        }]
                    }
                }))
            } else if uri == snap_uri {
                let snap = cache.get_or_collect(platform);
                let text = platform.mcp_snapshot_json(snap, None);
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "contents": [{
                            "uri": uri,
                            "mimeType": "application/json",
                            "text": text
                        }]
                    }
                }))
            } else if uri == schema_uri {
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "contents": [{
                            "uri": uri,
                            "mimeType": "application/json",
                            "text": platform.schema_json()
                        }]
                    }
                }))
            } else {
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32602,
                        "message": format!("Unknown resource URI: {}", uri)
                    }
                }))
            }
        }
        _ => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32601,
                "message": format!("Method not found: {}", method)
            }
        })),
    }
}

/// Run headless MCP server over stdio (newline-delimited JSON-RPC 2.0).
///
/// A snapshot is reused for requests within [`MCP_SNAPSHOT_REUSE`] of its collect.
pub fn run_mcp_stdio<P: EdgePlatform>(platform: &mut P, mark_file: Option<&str>) {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    let mut cache = SnapshotCache::new(MCP_SNAPSHOT_REUSE);
    // One response line, kept across requests: the snapshot response is about 5.5 kB.
    let mut out = Vec::new();

    for line in stdin.lock().lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let request_section = crate::prof::section("mcp.request");
        match crate::prof::time("parse", || serde_json::from_str::<Value>(trimmed)) {
            Ok(req) => {
                if let Some(resp) = handle_request(platform, &mut cache, &req, mark_file) {
                    let _s = crate::prof::section("write");
                    write_line(&mut stdout, &mut out, &resp);
                }
            }
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {
                        "code": -32700,
                        "message": format!("Parse error: {}", e)
                    }
                });
                write_line(&mut stdout, &mut out, &err_resp);
            }
        }
        drop(request_section);
        crate::prof::tick();
    }
    crate::prof::flush();
}

/// Write `resp` and a newline to `w` with one `write_all`, serialized into `buf`.
///
/// Serializing into a buffer kept across requests saves growing a new `String` for each
/// response, and stdout's line buffer (1 KiB) passes a line that ends in `\n` on in one `write`;
/// `writeln!` of a longer line wrote the line and the newline separately.
fn write_line(w: &mut impl Write, buf: &mut Vec<u8>, resp: &Value) {
    buf.clear();
    if serde_json::to_writer(&mut *buf, resp).is_ok() {
        buf.push(b'\n');
        let _ = w.write_all(buf);
        let _ = w.flush();
    }
}

/// Most SSE streams served at once by [`run_mcp_http_server`]; one more gets `503`.
pub const MAX_SSE_STREAMS: usize = 4;

/// The request line and headers of one HTTP request; the body stays in `reader`.
struct HttpRequest {
    method: String,
    path: String,
    content_length: usize,
    reader: BufReader<TcpStream>,
}

impl HttpRequest {
    fn is_sse(&self) -> bool {
        self.method == "GET"
            && (self.path.starts_with("/sse") || self.path.starts_with("/mcp/stream"))
    }
}

fn read_http_request(stream: &TcpStream) -> std::io::Result<Option<HttpRequest>> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(stream.try_clone()?);

    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(None);
    }
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return Ok(None);
    }
    let (method, path) = (parts[0].to_string(), parts[1].to_string());

    let mut content_length = 0usize;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header == "\r\n" || header == "\n" {
            break;
        }
        let lower = header.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("content-length:") {
            content_length = rest.trim().parse::<usize>().unwrap_or(0);
        }
    }
    Ok(Some(HttpRequest {
        method,
        path,
        content_length,
        reader,
    }))
}

/// The platform, shared by the HTTP connections and SSE streams, and the snapshot cache of the
/// JSON-RPC requests. SSE frames and `/health` always collect a new snapshot.
struct Shared<'p, P: EdgePlatform> {
    platform: &'p mut P,
    cache: SnapshotCache<P::Snapshot>,
}

impl<'p, P: EdgePlatform> Shared<'p, P> {
    fn new(platform: &'p mut P) -> Mutex<Self> {
        Mutex::new(Self {
            platform,
            cache: SnapshotCache::new(MCP_SNAPSHOT_REUSE),
        })
    }
}

fn lock_platform<'a, 'p, P: EdgePlatform>(
    shared: &'a Mutex<Shared<'p, P>>,
) -> std::sync::MutexGuard<'a, Shared<'p, P>> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// Send `/sse` telemetry frames until the client goes away. The platform is locked only while
/// a snapshot is collected, so other requests are answered between frames.
fn serve_sse<P: EdgePlatform>(
    mut stream: TcpStream,
    platform: &Mutex<Shared<'_, P>>,
    stream_interval_ms: u64,
) -> std::io::Result<()> {
    let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\nAccess-Control-Allow-Origin: *\r\n\r\n";
    stream.write_all(header.as_bytes())?;
    stream.flush()?;

    let interval_ms = stream_interval_ms.max(50);
    loop {
        let snap = {
            let mut p = lock_platform(platform);
            p.platform.collect_snapshot(&TickContext::default())
        };
        let event_payload = json!({
            "jsonrpc": "2.0",
            "method": "notifications/telemetry",
            "params": snap
        });
        let data = serde_json::to_string(&event_payload).unwrap_or_default();
        let frame = format!("event: telemetry\ndata: {}\n\n", data);
        if stream.write_all(frame.as_bytes()).is_err() || stream.flush().is_err() {
            break;
        }
        std::thread::sleep(Duration::from_millis(interval_ms));
    }
    Ok(())
}

/// Answer one request that is not an SSE stream.
fn respond<P: EdgePlatform>(
    mut stream: TcpStream,
    mut req: HttpRequest,
    platform: &Mutex<Shared<'_, P>>,
    mark_file: Option<&str>,
) -> std::io::Result<()> {
    let (method, path) = (req.method.as_str(), req.path.as_str());

    if method == "OPTIONS" {
        let resp = "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type\r\n\r\n";
        stream.write_all(resp.as_bytes())?;
        return Ok(());
    }

    if method == "GET" && (path == "/health" || path == "/status") {
        let body = {
            let mut p = lock_platform(platform);
            let snap = p.platform.collect_snapshot(&TickContext::default());
            let diag = p.platform.extract_diagnostics(&snap);
            serde_json::to_string(&json!({
                "status": "ok",
                "version": p.platform.metadata().version,
                "ai_diagnostics": diag
            }))
            .unwrap_or_default()
        };
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(header.as_bytes())?;
        stream.write_all(body.as_bytes())?;
        return Ok(());
    }

    if method == "POST" {
        let mut body_buf = vec![0u8; req.content_length.min(1024 * 1024)];
        req.reader.read_exact(&mut body_buf)?;
        let body_str = String::from_utf8_lossy(&body_buf);
        let resp_val = match serde_json::from_str::<Value>(&body_str) {
            Ok(rpc) => {
                let mut guard = lock_platform(platform);
                let p = &mut *guard;
                handle_request(&mut *p.platform, &mut p.cache, &rpc, mark_file)
                    .unwrap_or_else(|| json!({"jsonrpc": "2.0", "status": "accepted"}))
            }
            Err(e) => json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": format!("Parse error: {}", e) }
            }),
        };
        let resp_body = serde_json::to_string(&resp_val).unwrap_or_default();
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            resp_body.len()
        );
        stream.write_all(header.as_bytes())?;
        stream.write_all(resp_body.as_bytes())?;
        return Ok(());
    }

    let not_found = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    stream.write_all(not_found.as_bytes())?;
    Ok(())
}

/// Handle a single incoming HTTP connection for MCP JSON-RPC, status, or SSE stream.
///
/// An SSE request is served on the calling thread until the client goes away; use
/// [`run_mcp_http_server`] to serve other clients at the same time. Each call collects its own
/// snapshot; [`run_mcp_http_server`] reuses one across requests for [`MCP_SNAPSHOT_REUSE`].
pub fn handle_http_connection<P: EdgePlatform>(
    stream: TcpStream,
    platform: &mut P,
    stream_interval_ms: u64,
    mark_file: Option<&str>,
) -> std::io::Result<()> {
    let Some(req) = read_http_request(&stream)? else {
        return Ok(());
    };
    let platform = Shared::new(platform);
    if req.is_sse() {
        serve_sse(stream, &platform, stream_interval_ms)
    } else {
        let result = crate::prof::time("mcp.http_request", || {
            respond(stream, req, &platform, mark_file)
        });
        crate::prof::tick();
        result
    }
}

/// Run headless MCP network server (HTTP JSON-RPC 2.0 + Server-Sent Events `/sse` streaming).
///
/// Each SSE stream runs on its own thread (at most [`MAX_SSE_STREAMS`]; one more gets `503`
/// with `Retry-After`), so a connected stream does not block POST or health requests. JSON-RPC
/// requests within [`MCP_SNAPSHOT_REUSE`] of a collect reuse its snapshot.
pub fn run_mcp_http_server<P: EdgePlatform>(
    platform: &mut P,
    bind_addr: &str,
    stream_interval_ms: u64,
    mark_file: Option<&str>,
) -> std::io::Result<()> {
    let listener = TcpListener::bind(bind_addr)?;
    eprintln!(
        "[{} MCP] Listening on http://{} (POST /mcp for JSON-RPC, GET /sse for live telemetry stream)",
        platform.metadata().mcp_server_name,
        bind_addr
    );
    serve_listener(listener, platform, stream_interval_ms, mark_file);
    Ok(())
}

fn serve_listener<P: EdgePlatform>(
    listener: TcpListener,
    platform: &mut P,
    stream_interval_ms: u64,
    mark_file: Option<&str>,
) {
    let platform = Shared::new(platform);
    let sse_streams = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for stream in listener.incoming().flatten() {
            let Ok(Some(req)) = read_http_request(&stream) else {
                continue;
            };
            if !req.is_sse() {
                let _ = respond(stream, req, &platform, mark_file);
                continue;
            }
            if sse_streams.fetch_add(1, Ordering::SeqCst) >= MAX_SSE_STREAMS {
                sse_streams.fetch_sub(1, Ordering::SeqCst);
                let mut stream = stream;
                let busy = "HTTP/1.1 503 Service Unavailable\r\nRetry-After: 5\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(busy.as_bytes());
                continue;
            }
            let (platform, sse_streams) = (&platform, &sse_streams);
            let spawned = std::thread::Builder::new()
                .name("mcp-sse".into())
                .spawn_scoped(scope, move || {
                    let _ = serve_sse(stream, platform, stream_interval_ms);
                    sse_streams.fetch_sub(1, Ordering::SeqCst);
                });
            if spawned.is_err() {
                sse_streams.fetch_sub(1, Ordering::SeqCst);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AiDiagnostics, PlatformMetadata, SchemaField, SummarySample};
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct MockSnapshot {
        pub timestamp: u64,
        pub cpu_pct: f32,
    }

    struct MockPlatform {
        meta: PlatformMetadata,
        collects: usize,
    }

    impl EdgePlatform for MockPlatform {
        type Snapshot = MockSnapshot;

        fn metadata(&self) -> &PlatformMetadata {
            &self.meta
        }

        fn collect_snapshot(&mut self, _ctx: &TickContext) -> Self::Snapshot {
            self.collects += 1;
            MockSnapshot {
                timestamp: 12345678,
                cpu_pct: 25.0,
            }
        }

        fn extract_summary_sample(
            &self,
            _snapshot: &Self::Snapshot,
            _active_threshold_pct: f32,
        ) -> SummarySample {
            SummarySample::default()
        }

        fn extract_diagnostics(&self, _snapshot: &Self::Snapshot) -> AiDiagnostics {
            AiDiagnostics {
                health_status: "nominal".to_string(),
                active_bottlenecks: vec![],
                npu_status: "idle_online".to_string(),
                thermal_headroom_c: Some(40),
                thermal_status: None,
                power_efficiency: None,
                summary: "Healthy test state".to_string(),
                recommendations: vec![],
            }
        }

        fn schema_json(&self) -> &'static str {
            r#"{"title": "MockSnapshot"}"#
        }

        fn schema_fields(&self) -> &'static [SchemaField] {
            &[]
        }

        fn format_oneshot(&self, _snapshot: &Self::Snapshot) -> String {
            "ONESHOOT_TEST".to_string()
        }
    }

    fn make_test_platform() -> MockPlatform {
        MockPlatform {
            meta: PlatformMetadata {
                binary_name: "testtop",
                board_name: "Mock Board",
                description: "Mock Monitor",
                version: "0.1.0",
                default_idle_baseline_w: 10.0,
                default_stream_interval_ms: 200,
                mcp_server_name: "testtop-mcp",
                mcp_scheme: "testtop",
                default_mark_file: "/tmp/mock.mark",
                accelerator_name: "Mock NPU",
            },
            collects: 0,
        }
    }

    fn tool_call(id: u64, name: &str) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": {} }
        })
    }

    #[test]
    fn test_write_line_bytes_match_to_string() {
        let text = "{\"a\":\"q\\\"b\\\\\",\"c\":[1.5,-2e-7],\"u\":\"\u{e9}\u{1F600}\",\"ctl\":\"\u{1}\n\t\u{7f}\"}";
        let resp = json!({
            "jsonrpc": "2.0",
            "id": 42,
            "result": {
                "content": [{ "type": "text", "text": text }],
                "isError": false
            }
        });
        let mut out = Vec::new();
        let mut buf = b"left over from a longer response".to_vec();
        write_line(&mut out, &mut buf, &resp);
        write_line(&mut out, &mut buf, &json!({"id": null}));
        let expected = format!(
            "{}\n{}\n",
            serde_json::to_string(&resp).unwrap(),
            serde_json::to_string(&json!({"id": null})).unwrap()
        );
        assert_eq!(String::from_utf8(out).unwrap(), expected);
    }

    #[test]
    fn test_snapshot_reused_within_window() {
        let mut platform = make_test_platform();
        let mut cache = SnapshotCache::new(Duration::from_secs(60));
        let diag = handle_request(
            &mut platform,
            &mut cache,
            &tool_call(1, "get_ai_diagnostics"),
            None,
        )
        .unwrap();
        let snap = handle_request(
            &mut platform,
            &mut cache,
            &tool_call(2, "get_telemetry_snapshot"),
            None,
        )
        .unwrap();
        let read = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "resources/read",
            "params": { "uri": "testtop://diagnostics/live" }
        });
        let res = handle_request(&mut platform, &mut cache, &read, None).unwrap();
        assert_eq!(platform.collects, 1, "one collect for all three requests");

        // The reused snapshot gives the same response as a new collect.
        let fresh = |platform: &mut MockPlatform, req: &Value| {
            handle_mcp_request(platform, req, None).unwrap()
        };
        // The default diagnostics payload stamps the time of the request.
        let without_time = |resp: &Value| {
            let text = resp["result"]["content"][0]["text"].as_str().unwrap();
            let mut v: Value = serde_json::from_str(text).unwrap();
            v.as_object_mut().unwrap().remove("timestamp_unix_ms");
            v
        };
        assert_eq!(
            without_time(&diag),
            without_time(&fresh(&mut platform, &tool_call(1, "get_ai_diagnostics")))
        );
        assert_eq!(
            snap,
            fresh(&mut platform, &tool_call(2, "get_telemetry_snapshot"))
        );
        assert_eq!(res, fresh(&mut platform, &read));
        assert_eq!(platform.collects, 4, "handle_mcp_request always collects");
    }

    #[test]
    fn test_snapshot_reuse_expires_and_zero_disables() {
        let mut platform = make_test_platform();
        let mut cache = SnapshotCache::new(Duration::from_millis(20));
        let call = |platform: &mut MockPlatform, cache: &mut SnapshotCache<MockSnapshot>| {
            handle_request(platform, cache, &tool_call(1, "get_ai_diagnostics"), None).unwrap()
        };
        call(&mut platform, &mut cache);
        call(&mut platform, &mut cache);
        assert_eq!(platform.collects, 1);
        std::thread::sleep(Duration::from_millis(40));
        call(&mut platform, &mut cache);
        assert_eq!(platform.collects, 2, "an old snapshot is collected again");

        let mut off = SnapshotCache::new(Duration::ZERO);
        call(&mut platform, &mut off);
        call(&mut platform, &mut off);
        assert_eq!(platform.collects, 4, "Duration::ZERO collects every time");

        // Requests without a snapshot do not collect.
        let ping = json!({"jsonrpc": "2.0", "id": 9, "method": "ping"});
        handle_request(&mut platform, &mut cache, &ping, None).unwrap();
        assert_eq!(platform.collects, 4);
    }

    #[test]
    fn test_mcp_initialize_and_ping() {
        let mut platform = make_test_platform();

        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {}
        });
        let init_resp = handle_mcp_request(&mut platform, &init_req, None).unwrap();
        assert_eq!(init_resp["result"]["serverInfo"]["name"], "testtop-mcp");
        assert_eq!(init_resp["result"]["serverInfo"]["version"], "0.1.0");

        let ping_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "ping"
        });
        let ping_resp = handle_mcp_request(&mut platform, &ping_req, None).unwrap();
        assert_eq!(ping_resp["result"], json!({}));
    }

    #[test]
    fn test_mcp_tools_list_and_call() {
        let mut platform = make_test_platform();

        let list_req = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/list"
        });
        let list_resp = handle_mcp_request(&mut platform, &list_req, None).unwrap();
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 4);

        // Call get_ai_diagnostics
        let diag_call = json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "get_ai_diagnostics",
                "arguments": {}
            }
        });
        let diag_resp = handle_mcp_request(&mut platform, &diag_call, None).unwrap();
        let text = diag_resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("Healthy test state"));
        assert!(text.contains("nominal"));

        // Call get_telemetry_snapshot
        let snap_call = json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "get_telemetry_snapshot",
                "arguments": {}
            }
        });
        let snap_resp = handle_mcp_request(&mut platform, &snap_call, None).unwrap();
        let snap_text = snap_resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(snap_text.contains("12345678"));

        // Call get_hardware_schema
        let schema_call = json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "get_hardware_schema",
                "arguments": {}
            }
        });
        let schema_resp = handle_mcp_request(&mut platform, &schema_call, None).unwrap();
        let schema_text = schema_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert!(schema_text.contains("MockSnapshot"));
    }

    #[test]
    fn test_mcp_inject_marker() {
        let mut platform = make_test_platform();
        let tmp = tempfile::tempdir().unwrap();
        let mark_file = tmp.path().join("injected.mark");
        let mark_str = mark_file.to_str().unwrap();

        let req = json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": {
                "name": "inject_stream_marker",
                "arguments": {
                    "marker": "benchmark_phase_1"
                }
            }
        });

        let resp = handle_mcp_request(&mut platform, &req, Some(mark_str)).unwrap();
        assert_eq!(resp["result"]["isError"], false);
        let content = std::fs::read_to_string(&mark_file).unwrap();
        assert_eq!(content.trim(), "benchmark_phase_1");
    }

    #[test]
    fn test_mcp_resources_list_and_read() {
        let mut platform = make_test_platform();

        let list_req = json!({
            "jsonrpc": "2.0",
            "id": 30,
            "method": "resources/list"
        });
        let list_resp = handle_mcp_request(&mut platform, &list_req, None).unwrap();
        let res = list_resp["result"]["resources"].as_array().unwrap();
        assert_eq!(res.len(), 3);
        assert_eq!(res[0]["uri"], "testtop://diagnostics/live");

        let read_req = json!({
            "jsonrpc": "2.0",
            "id": 31,
            "method": "resources/read",
            "params": {
                "uri": "testtop://diagnostics/live"
            }
        });
        let read_resp = handle_mcp_request(&mut platform, &read_req, None).unwrap();
        let text = read_resp["result"]["contents"][0]["text"].as_str().unwrap();
        assert!(text.contains("Healthy test state"));
    }

    #[test]
    fn test_mcp_unknown_method_and_unknown_tool() {
        let mut platform = make_test_platform();

        let unknown_tool_req = json!({
            "jsonrpc": "2.0",
            "id": 40,
            "method": "tools/call",
            "params": {
                "name": "unknown_tool",
                "arguments": {}
            }
        });
        let tool_resp = handle_mcp_request(&mut platform, &unknown_tool_req, None).unwrap();
        assert_eq!(tool_resp["error"]["code"], -32601);

        let unknown_method_req = json!({
            "jsonrpc": "2.0",
            "id": 41,
            "method": "foobar"
        });
        let method_resp = handle_mcp_request(&mut platform, &unknown_method_req, None).unwrap();
        assert_eq!(method_resp["error"]["code"], -32601);
    }

    #[test]
    fn test_mcp_notification_returns_none() {
        let mut platform = make_test_platform();
        let notification = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        let resp = handle_mcp_request(&mut platform, &notification, None);
        assert!(
            resp.is_none(),
            "Notifications without ID should return None"
        );
    }

    #[test]
    fn test_mcp_resources_read_schema_and_telemetry() {
        let mut platform = make_test_platform();

        let schema_req = json!({
            "jsonrpc": "2.0",
            "id": 50,
            "method": "resources/read",
            "params": {
                "uri": "testtop://telemetry/schema"
            }
        });
        let schema_resp = handle_mcp_request(&mut platform, &schema_req, None).unwrap();
        assert_eq!(
            schema_resp["result"]["contents"][0]["text"],
            r#"{"title": "MockSnapshot"}"#
        );

        let snap_req = json!({
            "jsonrpc": "2.0",
            "id": 51,
            "method": "resources/read",
            "params": {
                "uri": "testtop://telemetry/snapshot"
            }
        });
        let snap_resp = handle_mcp_request(&mut platform, &snap_req, None).unwrap();
        let text = snap_resp["result"]["contents"][0]["text"].as_str().unwrap();
        assert!(text.contains("12345678"));
        assert!(text.contains("25"));
    }

    #[test]
    fn test_mcp_http_health_endpoint() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server_thread = std::thread::spawn(move || {
            let mut platform = make_test_platform();
            if let Ok((stream, _)) = listener.accept() {
                let _ = handle_http_connection(stream, &mut platform, 100, None);
            }
        });

        let mut client = TcpStream::connect(addr).unwrap();
        client
            .write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .unwrap();

        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();

        assert!(response.contains("HTTP/1.1 200 OK"));
        assert!(response.contains("\"status\":\"ok\""));
        assert!(response.contains("Healthy test state"));

        server_thread.join().unwrap();
    }

    fn read_sse_head(client: &mut TcpStream) -> String {
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut buf = [0u8; 4096];
        let n = client.read(&mut buf).unwrap_or(0);
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }

    #[test]
    fn test_mcp_http_sse_does_not_block_requests() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // The server never returns; the thread ends with the test process.
        std::thread::spawn(move || {
            let mut platform = make_test_platform();
            serve_listener(listener, &mut platform, 100, None);
        });

        let sse_request = b"GET /sse HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        let mut streams = Vec::new();
        for _ in 0..MAX_SSE_STREAMS {
            let mut sse = TcpStream::connect(addr).unwrap();
            sse.write_all(sse_request).unwrap();
            assert!(read_sse_head(&mut sse).contains("text/event-stream"));
            streams.push(sse);
        }

        // A POST is answered while all SSE streams are open.
        let body = r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#;
        let mut post = TcpStream::connect(addr).unwrap();
        post.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        post.write_all(
            format!(
                "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            )
            .as_bytes(),
        )
        .unwrap();
        let mut response = String::new();
        post.read_to_string(&mut response).unwrap();
        assert!(response.contains("HTTP/1.1 200 OK"), "{response}");
        assert!(response.contains("\"id\":7"), "{response}");

        // One stream more than the cap is refused.
        let mut extra = TcpStream::connect(addr).unwrap();
        extra.write_all(sse_request).unwrap();
        assert!(read_sse_head(&mut extra).contains("503"));
    }
}
