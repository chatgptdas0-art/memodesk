# MEMODESK v1.2.0 — STAGE 1: LOCAL SYNC FOUNDATION REPORT

**Date:** 2026-11-26  
**Role:** Senior Software Architect & Lead Developer  
**Stage:** Stage 1 — Local Sync Foundation (No Cloud Providers / No OAuth / No Uploads)  
**Target Schema Version:** `PRAGMA user_version = 3`  
**Status:** Complete — All Stage 1 Tests & Checks Passed  

---

## 1. Modified & Created Files

| File | Summary of Changes |
| :--- | :--- |
| [src-tauri/src/sync.rs](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/src-tauri/src/sync.rs) | **New.** Transactional `v2 → v3` migration (`migrate_to_v3_in_pool`), `SyncOperation` envelope, `SyncConflictRecord`, `ApplyOutcome`, `enqueue_operation_in_tx`, `get_pending_outbox_in_pool`, `ack_outbox_operation_in_pool`, `mark_outbox_retry_in_pool`, `apply_remote_operation_idempotent_in_pool`, Tauri commands `run_sync_migration_v3` & `get_sync_outbox_stats`, and 3 SQLite test suites covering all 10 Stage 1 scenarios. |
| [src-tauri/src/lib.rs](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/src-tauri/src/lib.rs) | Registered `mod sync`, wired `sync::enqueue_operation_in_tx` into `save_note_in_pool` (`note` upsert/delete), registered `run_sync_migration_v3` and `get_sync_outbox_stats`, and fixed unused `window` warning. |
| [src-tauri/src/reminders.rs](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/src-tauri/src/reminders.rs) | Wired `sync::enqueue_operation_in_tx` into `save_reminder_in_pool`, `snooze_reminder_in_pool`, `complete_reminder_in_pool`, and `delete_reminder_in_pool` (`reminder` entity only; `reminder_occurrences` remain device-local). |
| [src-tauri/Cargo.toml](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/src-tauri/Cargo.toml) | Added `uuid = { version = "1", features = ["v4"] }` (already locked in `Cargo.lock`). |
| [frontend/src/database.js](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/database.js) | Added `version: 3` (`sync_foundation_v3`) to `MIGRATIONS` and wired `initializeDatabase()` to run `backup_database` + `invoke('run_sync_migration_v3')` when upgrading from `v2` in Tauri mode. |
| [tests/core.test.js](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/tests/core.test.js) | Updated test 14 to validate `v1 → v3` migration including `sync_outbox`. |

---

## 2. Database Migration & Schema (`PRAGMA user_version = 3`)

- **Transactional Migration (`migrate_to_v3_in_pool`):** Runs inside a single `sqlx::Transaction` on a `max_connections(1)` pool with `foreign_keys = ON`. Creates all 9 required tables (`sync_workspace`, `sync_devices`, `sync_entities`, `sync_outbox`, `sync_applied_ops`, `sync_conflicts`, `sync_tombstones`, `sync_providers`, `sync_cursors`) + 4 indexes, initializes `sync_workspace` & `sync_devices` with UUIDv4 IDs, backfills unique `sync_uuid`s into `sync_entities` for all pre-existing `folders`, `notes`, `tags`, `note_tags`, and `reminders` without altering existing primary keys, and sets `PRAGMA user_version = 3`.
- **Pre-Migration Backup Evidence:** Existing `backup_database` (`VACUUM INTO` + `PRAGMA integrity_check` + atomic rename) runs before `run_sync_migration_v3` when `curVer < 3`.

---

## 3. Operation Data Flow

1. Local note or reminder mutation executes inside its `sqlx::Transaction` (`save_note_in_pool`, `save_reminder_in_pool`, `snooze_reminder_in_pool`, `complete_reminder_in_pool`, `delete_reminder_in_pool`).
2. `enqueue_operation_in_tx` increments `sync_workspace.last_device_sequence`, bumps `sync_entities.entity_revision`, records `sync_tombstones` on deletes (30-day retention), and inserts a `SyncOperation` envelope into `sync_outbox` (`status = 'pending'`).
3. `get_pending_outbox_in_pool` retrieves pending/retryable operations in `device_sequence` order; `mark_outbox_retry_in_pool` increments `retry_count` and records `last_error`; `ack_outbox_operation_in_pool` marks `acked` and advances `last_synced_revision`.
4. `apply_remote_operation_idempotent_in_pool` checks `sync_applied_ops` to deduplicate (`ApplyOutcome::DuplicateSkipped`) and records `sync_conflicts` (`ApplyOutcome::ConflictRecorded`) when `local_rev > op.base_revision` instead of silently overwriting.

---

## 4. Test Names & Actual Results

### Rust SQLite Tests (`cargo test --lib` — **9/9 passed**, `0.33s`)
- `sync::tests::stage1_migration_preserves_records_and_enforces_uuid_uniqueness` (**ok**): Covers (1) v2→v3 migration, (2) existing record preservation, (3) UUID uniqueness & `UNIQUE(sync_uuid)` enforcement.
- `sync::tests::stage1_outbox_persistence_retry_ack_dedup_and_fk_integrity` (**ok**): Covers (4) operation creation for note & reminder, (5) operation deduplication, (6) outbox persistence across pool close/reopen, (7) failed operation retry & ack, (8) applied operation tracking & conflict recording, (9) foreign-key integrity.
- `sync::tests::stage1_migration_rollback_on_failure_leaves_v2_intact` (**ok**): Covers (10) migration rollback leaving `PRAGMA user_version = 2` and zero partial v3 tables.
- All 6 existing Phase 1 / Phase 2A Rust SQLite tests (**ok**).

### Node Checks & Tests
- `npm run check`: **PASS** (exit `0`)
- `npm test`: **PASS** (`18/18` passed, `132.30ms`)

---

## 5. Remaining Risks & Stage 2 Scope

- **Folder & Permanent-Delete Outbox Hooks:** Folder create/delete and permanent note delete in `database.js` still use `tauri-plugin-sql` directly rather than Rust `sqlx` transactions; migrating those to Rust atomic commands is straightforward before Stage 2 provider uploads begin.
- **Dead-Code Warnings:** `sync.rs` helper functions (`get_pending_outbox_in_pool`, `ack_outbox_operation_in_pool`, `mark_outbox_retry_in_pool`, `apply_remote_operation_idempotent_in_pool`) are exercised in `#[cfg(test)]` and will be wired to the Stage 2 sync engine.
- **Stage 2+:** Google Drive, OneDrive, OAuth PKCE, and cloud upload remain intentionally unimplemented pending review.
