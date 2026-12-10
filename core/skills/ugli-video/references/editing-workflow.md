# Editing Workflow: Audio-First Spine & Atomic Concurrency

## 1. Audio-First Spine Principle
Short-form retention collapses when dead air, stumbled retakes, or filler words (`"um"`, `"uh"`, `"like"`) delay the hook. Always lock the spoken audio/video spine **before** placing non-word-anchored visual callouts:
1. Call `get_editing_brief` to inspect sentence flow, silence candidates, and total raw duration.
2. When surgical word cuts are needed, call `get_transcript(detail: "words")` to inspect exact word indices/UUIDs and dual-clock `(sourceStartMs..sourceEndMs, editedStartMs..editedEndMs)` spans.
3. Commit all spine edits in **one** `apply_project_edits` transaction:
   - Use `{ "op": "run_reel_foundation", "paceMode": "fast", "stylePackId": "style.tech_creator" }` for fast end-to-end 9:16 setup, OR
   - Combine `cut_by_words` (for retakes/fillers), `cut_by_time` (`reason: "pause"`, `approve: true`), `cleanup_residual_gaps`, `auto_reframe_clips`, and `set_transition` (`seamIndex`, `kind`, `pairedSfxId`).

## 2. Optimistic Concurrency & Undo Hygiene
- Pass `expectedRevision` and an `idempotencyKey` on mutating batches so retries never double-apply cuts.
- If `stale_revision` is returned (because the creator tweaked a clip in the React 19 UI concurrently), re-read `get_editing_brief` once and rebase onto the latest revision.
- Prefer `patch_element` for 1-field follow-up tweaks (`timed_text`, `caption_style`, `motion_graphic`, `audio_clip`, `video_clip`) and `undo_redo(action: "revert_domain", domains: [...])` when rolling back one track domain without losing cuts.
