# edgetop-core

Cross-platform core library for edge hardware telemetry and monitoring (`ventop-ai`, `mutop-ai`).

## Capabilities
- **Streaming & Cadence**: Drift-compensated loop, `--mark-file` atomic consumption, process lifecycle tracking.
- **Inference & Slots**: `llama-server` `/slots` non-blocking poller, EMA smoothing, task token latching, command-line offload parsing.
- **Summary & Metrics**: Percentile statistics (min, median, p90, max), co-activity share %, marker phase breakdown.
- **MCP Engine**: Headless JSON-RPC 2.0 server over `stdio` and HTTP/SSE.
- **File Cache**: Descriptor caching (at most 768 open, least recently used closed first), negative lookup cache (5s, at most 1024), error eviction, root redirection.
- **CLI Engine**: Parameterized CLI argument parsing, help, and schema formatting.

## Release history
See [CHANGELOG.md](CHANGELOG.md).

## License
MIT OR Apache-2.0
