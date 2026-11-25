# MemoDesk v1.2.0 — Stage 2: Operation Queue & Conflict Resolution Implementation Report

**Date:** 2026-11-26  
**Scope:** Provider-independent synchronization engine (`src-tauri/src/sync.rs`, `src-tauri/src/lib.rs`)  
**Status:** Implemented & Verified (No cloud provider, OAuth, or UI changes)

---

## 1. Files Modified

- `src-tauri/src/sync.rs`
  - Added `ApplyOutcome::DeferredMissingDependency(String)`, `ResolutionChoice` (`KeepLocal`, `KeepRemote`, `KeepBoth`, `Defer`), and `BatchApplyReport`.
  - Implemented strict envelope & payload validation in `validate_sync_operation`.
  - Implemented `capture_local_snapshot_in_tx` to automatically capture current local domain state from SQLite (`notes` + `tags`, `folders`, `tags`, `reminders`) when recording conflicts.
  - Implemented `apply_domain_operation_in_tx` to atomically apply remote `upsert` and `delete` operations across `notes`, `folders`, `tags`, `note_tags`, and `reminders` without enqueueing into `sync_outbox` and without touching device-local `reminder_occurrences`.
  - Upgraded `apply_remote_operation_idempotent_in_pool` with validation, missing-dependency deferral, `folder_delete_note_assign` conflict detection against `sync_tombstones`, `edit_edit` / `delete_edit` conflict detection, idempotent `sync_applied_ops` deduplication, and full transaction rollback on error.
  - Implemented `apply_remote_batch_in_pool` for dependency-ordered batch application (`folder` -> `tag` -> `note` -> `note_tag` -> `reminder` upserts, then deletes) with multi-pass dependency resolution.
  - Implemented `list_sync_conflicts_in_pool` and `resolve_conflict_in_pool` (`KeepLocal`, `KeepRemote`, `KeepBoth`, `Defer`) plus Tauri commands `list_sync_conflicts`, `resolve_sync_conflict`, and `apply_remote_sync_batch`.
  - Added 15 real SQLite Stage 2 unit tests (`stage2_01_*` through `stage2_15_*`).
- `src-tauri/src/lib.rs`
  - Registered `sync::list_sync_conflicts`, `sync::resolve_sync_conflict`, and `sync::apply_remote_sync_batch` in `tauri::generate_handler!`.

---

## 2. Architecture & Sync Semantics

1. **Outbox & Retry Recovery**
   - Local mutations continue to commit atomically with `sync_outbox` entries in the same SQLite transaction.
   - Pending and retry-scheduled outbox items (`status IN ('pending', 'retry')`) persist across database close/reopen restarts via `get_pending_outbox_in_pool`, `mark_outbox_retry_in_pool`, and `ack_outbox_operation_in_pool`.

2. **Remote Validation & Idempotency**
   - `validate_sync_operation` enforces non-empty IDs (`<= 256` chars), `schema_version == 1`, supported entity types (`note`, `folder`, `tag`, `note_tag`, `reminder` — rejecting `reminder_occurrence`), valid `operation_type` (`upsert` / `delete`), valid RFC3339 timestamps, and entity-specific payload requirements.
   - `sync_applied_ops` guarantees duplicate remote `operation_id`s return `ApplyOutcome::DuplicateSkipped` without re-applying domain mutations or creating duplicates.
   - Remote applies never write to `sync_outbox`, preventing infinite sync loops.

3. **Dependency Ordering & Missing Dependencies**
   - `apply_remote_batch_in_pool` orders operations by dependency rank (`folder` -> `tag` -> `note` -> `note_tag` -> `reminder` upserts, followed by deletes).
   - If a remote `note` references a `folder_id` that exists in `sync_tombstones`, a `folder_delete_note_assign` conflict is recorded. If the folder is simply not yet present, `ApplyOutcome::DeferredMissingDependency` is returned without recording `sync_applied_ops`.

4. **Conflict Detection & Resolution**
   - Concurrent edits (`local_rev > op.base_revision`) record `edit_edit` or `delete_edit` conflicts in `sync_conflicts` with captured local and remote snapshots while preserving local domain data.
   - `resolve_conflict_in_pool` resolves conflicts transactionally:
     - `keep_local`: preserves local state, bumps `entity_revision`, and enqueues a converging `sync_outbox` operation.
     - `keep_remote`: applies the remote snapshot to domain tables, updates `sync_entities`, and marks the conflict resolved without outbox echo.
     - `keep_both` (permitted for `note` and `reminder`): preserves the local entity, creates a distinct new entity with a fresh UUID and `sync_uuid`, and enqueues both for convergence.
     - `defer`: marks `resolution = 'deferred'` while keeping `resolved_at_utc = NULL`.

---

## 3. Verification Results

All checks and tests were executed after the final edit:

- `npm run check`: **Passed**
- `npm test`: **18 / 18 passed** (0 failed, 0 skipped)
- `npm run build:vite`: **Passed** (`dist/` built cleanly)
- `cargo check --manifest-path src-tauri/Cargo.toml`: **Passed** (0 errors)
- `cargo test --manifest-path src-tauri/Cargo.toml --lib`: **27 / 27 passed** (0 failed, 0 ignored)
  - Includes all 12 existing Stage 1 / Stage 1.1 / Reminders / Storage tests
  - Includes all 15 new Stage 2 SQLite tests (`stage2_01` – `stage2_15`)

---

## 4. Scope Boundaries

- No Google Drive or OneDrive provider code added.
- No OAuth, token storage, or cloud uploads/downloads added.
- No Cloud Sync UI or Conflict Resolution UI added.
- Existing v1.1.0 Notes and Reminders functionality and user data preserved.
