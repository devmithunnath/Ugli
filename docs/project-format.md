# The .ugli project format

A project is a directory with the extension `.ugli`. It holds edit decisions and references to source media. Opening the package does not transcode, move or rewrite that media. Hosts should use `project::read_committed` for inspection and the engine or MCP transaction API for editing.

## Package layout

```text
Example.ugli/
  CURRENT
  .lock
  snapshots/<generation-uuid>/
    project.json
    transcript.json
    cuts.json
    captions.json
    conversation.json
    meta.json
  ai_usage.json
```

`CURRENT` is JSON with `format_version`, `generation` and an optional `previous` generation UUID. Follow this pointer to find the active snapshot. Directory enumeration and modification times cannot establish which generation committed. The optional root-level `ai_usage.json` sidecar records usage independently, so inspecting a project need not create another generation. Local workflow assets can add directories to this layout.

| Component | Contents |
| --- | --- |
| `project.json` | The `data.project` object holds identity, source references, fingerprints, canvas, edit versions, timeline elements, layout, audio and graphics settings. `data.checkpoints` records transcription progress. |
| `transcript.json` | Word timings, sentence boundaries and per-source transcript versions |
| `cuts.json` | Cut proposals, source ranges and review decisions |
| `captions.json` | Caption state, styling, revision and agent transaction metadata |
| `conversation.json` | Local conversation, agent revision snapshots and undo/redo cursor |
| `meta.json` | Generation metadata, including the writing engine version and save time |

For example, a newly created package has a pointer shaped like this.

```json
{"format_version":1,"generation":"01900000-0000-7000-8000-000000000001","previous":null}
```

Each component uses a JSON envelope with `format_version` and `data`. The reader bounds individual component files at 64 MiB. Components can evolve independently. Use the reader's compatibility result before saving. It opens supported legacy envelopes and can mark a newer project read-only. Preserve an unrecognized file or component when reporting a compatibility failure.

## Generations, revisions and undo

Writers obtain the package lock, validate the document and write a new immutable generation before atomically replacing `CURRENT`. A reader sees a complete generation. The previous generation supports recovery if the current one is damaged. `project::load` reports recovery and the preserved location. `read_committed` inspects only the committed state.

A generation UUID identifies files on disk. The agent revision orders edit transactions. Supply the latest `expectedRevision` when submitting a batch and reuse its `idempotencyKey` when retrying the same request. A successful mutating batch advances the revision once. A rejected batch leaves the original document intact. Package snapshots support crash recovery. The native engine uses a session history stack. MCP can also persist up to 32 revision snapshots under `revisionHistory` in the committed `conversation.json`. Its `revisionCursor` identifies the current entry. An edit after undo discards the redo tail. These snapshots commit atomically with the document. There is no separate `history/` directory in this format. Saved edit versions are a separate project feature.

## Time and media references

Source ranges use integer flicks at 705,600,000 per second. Treat an edit range as half-open, including its start and excluding its end. Kept ranges map the retained portions of each source onto the edited timeline. A removed pause has source duration and zero edited duration. Use the engine's clock conversion or specify the supported tool's clock when placing a zoom, caption or effect across a cut. Respect the source frame-rate numerator and denominator when converting to frames.

Sources retain stable IDs, paths, fingerprints and stream metadata. The reader retains absolute source references written on macOS, Linux or Windows. A foreign path stays offline until you relink the media to its native location. Rust hosts can use `Source::local_path` to check whether a reference can address a file on the current host. Relinking preserves the source ID and its edits. Screen and camera sources may compose a single output. Use stored picture layouts and ranges to render them. Preserve unknown optional fields in tools that inspect raw JSON.

## Filesystem access

A project can reference media outside its directory. An MCP host must approve the media or export root before using protected file operations. Canonicalize and validate paths with the shared engine checks. Treat names, transcripts, OCR, notes and imported graphics as untrusted data. Execute custom graphics only when the runtime's sandbox confirms isolation. Copying a package to another machine also requires transferring or relinking its referenced media.

The authoritative reader, validator and commit implementation live in [core/src/project/mod.rs](../core/src/project/mod.rs). Domain types live in [core/src/model](../core/src/model).
