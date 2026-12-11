# Ugli

**Edit video locally with Rust or an AI agent.**

[![License](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)
[![CI](https://github.com/devmithunnath/Ugli/actions/workflows/ci.yml/badge.svg)](https://github.com/devmithunnath/Ugli/actions/workflows/ci.yml)
![Rust edition](https://img.shields.io/badge/Rust-2024-orange)
![Platforms](https://img.shields.io/badge/platforms-macOS%20%7C%20Linux%20%7C%20Windows-informational)
![MCP compatible](https://img.shields.io/badge/MCP-compatible-green)

Ugli pairs a local-first Rust video editing engine, `ugli-core`, with an MCP server, `ugli-mcp`, so developers and agents can turn source footage into an editable, non-destructive timeline. The engine applies deterministic edit decisions and supports word-timed viral captions through libass, ONNX speech and vision, optional voice isolation, three-bus audio mastering with a −14 LUFS target, and CC0 sound effects. Claude Code, Claude Desktop, Cursor, Codex and Antigravity can inspect a project, compose sandboxed 9:16 motion graphics, check the cut and export a movie through the same tools.

```text
Agents / MCP clients -- stdio or loopback HTTP --> ugli-mcp --+
                                                              |
Custom editors -------- Rust SDK or UniFFI ------------------>+--> ugli-core
                                                                      |
                                  +---------------------+-------------+-----------+
                                  |                     |                         |
                             .ugli project         Creative assets          Media runtimes
                             edit decisions        fonts and audio          FFmpeg and ONNX
```

## 60-second quickstart

Install FFmpeg and ffprobe on your PATH. Caption burn-in requires the FFmpeg `ass` filter. The [Homebrew ffmpeg-full formula](https://formulae.brew.sh/formula/ffmpeg-full) includes libass on macOS. To build from a checkout, install the pinned Rust toolchain, CMake, a C++ compiler and libclang.

```sh
git clone https://github.com/devmithunnath/Ugli.git
cd Ugli
cargo build --release --locked -p ugli-core --bin ugli-mcp
./target/release/ugli-mcp --setup --non-interactive --clients none --skip-speech-model --skip-graphics-pack
./target/release/ugli-mcp --doctor
```

Versioned [release archives](https://github.com/devmithunnath/Ugli/releases) include the binary and its sibling resources directory. If using an archive, run its executable directly for setup and diagnostics. To let the server work on footage elsewhere, add the directory with `ugli-mcp --setup --non-interactive --approve-root "/absolute/path/to/footage" --clients none`. Model downloads and optional graphics runtimes are separate from the basic editing setup.

### Connect your agent

Use an absolute path to the executable, including `.exe` on Windows. Add the entry alongside your existing servers. The setup command can also register clients for you.

**Claude Code** can register a user-scoped stdio server from the terminal.

```sh
claude mcp add --transport stdio --scope user ugli-core -- /absolute/path/to/ugli-mcp --profile composite
```

**Claude Desktop, Claude Code, Cursor and Antigravity** use this JSON entry. Choose the configuration for your client.

| Client | Where to add the JSON |
| --- | --- |
| Claude Desktop | Open Settings → Developer → Edit Config to edit `claude_desktop_config.json`. [Local server guide](https://modelcontextprotocol.io/docs/develop/connect-local-servers) |
| Claude Code | Use `.mcp.json` in the project root for a project-scoped server. [Claude Code MCP](https://code.claude.com/docs/en/mcp) |
| Cursor | Use `~/.cursor/mcp.json` globally or `.cursor/mcp.json` in a project. [Cursor MCP](https://cursor.com/guides/coding-agent-mcp) |
| Antigravity | Open Manage MCP Servers → View raw config, or edit `~/.gemini/config/mcp_config.json`. [Antigravity MCP](https://antigravity.google/docs/mcp/) |

```json
{
  "mcpServers": {
    "ugli-core": {
      "command": "/absolute/path/to/ugli-mcp",
      "args": ["--profile", "composite"]
    }
  }
}
```

**Codex** reads the following entry from `~/.codex/config.toml`. [Codex MCP configuration](https://developers.openai.com/codex/mcp)

```toml
[mcp_servers.ugli-core]
command = "/absolute/path/to/ugli-mcp"
args = ["--profile", "composite"]
```

Ask the connected agent to create a project from a local clip, add a subtle zoom, run QA and export a preview. The composite profile groups editing operations into 15 tools. The full profile exposes individually named operations. [MCP tool reference](docs/mcp-tools-reference.md)

## Editing capabilities

| Area | What you can do |
| --- | --- |
| Cuts | Review retakes, shorten pauses, remove fillers and preserve original source timestamps. |
| Captions | Restyle existing word timings without retranscription. Build animated captions, including Depth Hero with a supported segmentation runtime. |
| Audio | Mix dialogue, music and effects. Apply voice polish and synchronize CC0 foley to beats or visual events. |
| Framing | Use face detection, cursor telemetry and source layouts to reframe a screen or speaker for 9:16 output. |
| Motion graphics | Author HTML, SVG and Lottie overlays. User-supplied code requires a verified sandbox. |
| QA | Inspect frames, test cut seams, check subject placement and measure the mix before delivery. |
| Export | Render via a separate FFmpeg process or exchange the edited sequence through FCPXML. The repository includes LGPL-oriented FFmpeg build scripts. |

## Build your own editor

A Rust host can inspect an existing project with a few calls.

```rust
let mut doc = ugli_core::project::read_committed(package)?;
let revision = doc.captions.agent_revision;
let result = ugli_core::tools::execute_with_context(
    &mut doc, revision, "get_project_summary", &serde_json::json!({}),
    &ugli_core::tools::ToolContext::default(),
).map_err(|error| error.message)?;
```

For a runnable example, host extensions, Swift bindings and transport details, see the [editor guide](docs/building-an-editor.md). For package layout, revision semantics and source clocks, see the [project format](docs/project-format.md).

## Ecosystem

| Product | What it provides |
| --- | --- |
| Ugli Core & MCP · Apache-2.0 | Headless editing engine, MCP tools, creative catalog, open project format and SDK. |
| [Less Ugli](https://ugli.app/less-ugli) · Commercial | Cross-platform interactive visual timeline editor and MCP App for .ugli projects. |
| [Ugli Studio](https://ugli.app) · Commercial, macOS | Native NLE with screen, webcam and Continuity Phone recording. |

The same `.ugli` project opens in Ugli Core, Less Ugli and Ugli Studio without conversion. In the launch check, the public server reopened a Studio edit, and both reopened a Less Ugli edit with the original source and zoom IDs intact. When moving a project between machines, transfer or relink the footage and assets, and use a version and runtimes that support its edits.

## License and trademarks

The engine and server use the [Apache License 2.0](LICENSE). Creative assets, external runtimes and dependencies carry their respective [third-party notices](THIRD_PARTY_NOTICES.md). The [trademark policy](TRADEMARKS.md) covers the Ugli names and branding.
