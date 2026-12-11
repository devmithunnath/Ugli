# Build an editor with Ugli

Use Rust to work with an in-memory document. Use JSON-RPC from another language to let the local MCP server manage projects, permissions, media processes and saves.

## Rust SDK

Add a Git dependency and pin the revision you have tested in your lockfile.

```toml
[dependencies]
ugli-core = { git = "https://github.com/devmithunnath/Ugli" }
serde_json = "1"
```

Run the [inspection example](../core/examples/inspect_project.rs) against an existing project.

```sh
cargo run --locked -p ugli-core --example inspect_project -- /absolute/path/Example.ugli
```

`project::read_committed` loads the generation selected by the package pointer. `tools::registry_specs()` supplies tool names, JSON schemas and mutation flags. Call `tools::execute_with_context` with the document, its current revision, the canonical tool name, arguments and a `ToolContext`. The context can provide source analysis, cache and resource directories, and the package path for operations that need disk access. Check the returned `mutated` flag and use `undo_label` for the host's undo transaction. An in-memory edit needs a separate persistence step. Use a single writer for your document and recheck the revision before committing concurrent changes.

## Local MCP over stdio

Start `ugli-mcp --profile composite` as a subprocess. Keep its stdin open and send one JSON-RPC message per line. Match response IDs and send the initialized notification after the server's initialize response.

```jsonl
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"example-editor","version":"1.0"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"manage_projects","arguments":{"action":"create","project":"/approved/Example.ugli","mediaPaths":["/approved/clip.mp4"]}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"apply_project_edits","arguments":{"project":"/approved/Example.ugli","operations":[{"op":"add_zoom","startMs":300,"endMs":700,"scale":1.2}]}}}
```

Replace the paths with an approved local directory and an existing media file. Check both JSON-RPC errors and the tool result's `isError` flag. Decode the tool's JSON text content. Use the project revision returned by a read when requesting optimistic concurrency. Inspect the current tool schema for supported operations and fields. A multi-operation batch succeeds atomically.

## Authenticated loopback HTTP

Set `UGLI_MCP_TOKEN` to a fresh secret in the host environment, then launch the server.

```sh
ugli-mcp --profile composite --http 127.0.0.1:47291
```

Send the same JSON-RPC messages to `POST /mcp` with the token.

```sh
curl --fail-with-body -X POST http://127.0.0.1:47291/mcp \
  -H "Authorization: Bearer $UGLI_MCP_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}'
```

## Extending a host

Implement `McpServerHooks: Send + Sync` to check access, add host tools and dispatch calls, or advertise and serve host resources. Install the hooks once before starting stdio or HTTP with `agent_server::install_server_hooks`. For an embedded dispatcher use `handle_jsonrpc_with_hooks`. The built-in `OpenSourceHooks` allows all standard operations. A host extension can keep its own tool schemas, UI assets, runtime state and access policy in a separate crate. See the [host integration test](../core/tests/server_hooks.rs).

Rust hosts can use the default dependency directly. Swift hosts can enable `ffi` and generate bindings with the matching UniFFI version.

```sh
cargo rustc --locked -p ugli-core --features ffi --lib --crate-type cdylib
cargo run --locked -p ugli-core --features bindgen --bin uniffi-bindgen -- \
  generate --config core/uniffi.toml --library target/debug/libugli_core.dylib --language swift --out-dir target/swift
```

On macOS the host can inject a `VideoOcrProvider` for OCR. The headless engine can index other available signals without that provider. Use the host's secure credential store for durable credentials. Match private clients to a tested engine revision and run their existing project and export fixtures before upgrading.

See the [project format](project-format.md) and [tool reference](mcp-tools-reference.md).
