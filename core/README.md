# ugli-core

This crate implements the editable project model, source and edited clocks, media analysis, editing transactions, project persistence and export. The `ugli-mcp` binary exposes the engine over stdio or authenticated loopback HTTP.

Run `cargo build --locked -p ugli-core` for a Rust library and CLI. Enable the optional `ffi` feature for host bindings. The [tool registry](src/tools/mod.rs), [MCP dispatcher](src/agent_server.rs) and [package reader and writer](src/project/mod.rs) are practical entry points.
