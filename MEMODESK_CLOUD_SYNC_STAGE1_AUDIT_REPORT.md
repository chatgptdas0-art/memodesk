# MEMODESK v1.2.0 — STAGE 1 TARGETED AUDIT REPORT

**Date:** 2026-11-26  
**Auditor:** Senior Software Architect & QA Lead  
**Mode:** Read-Only Audit (No source files modified, no packages installed, no Stage 2 started)  
**Location:** `D:\my creation\MemoDesk_Phase1_Source\memodesk`

---

## 1. Executive Verdict Matrix

| Audit Area | Verdict | Summary |
| :--- | :---: | :--- |
| **v2 → v3 Migration & Rollback** | **PASS** | `migrate_to_v3_in_pool` ([sync.rs:51-259](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/src-tauri/src/sync.rs#L51-L259)) runs in one `sqlx::Transaction`, creates all 9 tables, backfills `sync_uuid`s, and rolls back cleanly on error. |
| **UUID & Device Identity** | **PASS** | `sync_workspace` and `sync_devices` persist stable UUIDv4 IDs; `sync_entities.sync_uuid` enforces `UNIQUE`. |
| **Note & Reminder Outbox Hooks** | **PASS (with Trash semantic note)** | `save_note_in_pool` and all `reminders.rs` mutations enqueue inside the same `sqlx::Transaction`; `reminder_occurrences` stays device-local. |
| **Folder & Permanent-Delete Outbox Hooks** | **FAIL (Gap for Stage 2 prep)** | `createFolder`, `deleteFolder`, and `removeNotePermanently` in [database.js](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/database.js#L200-L223) still use raw `tauri-plugin-sql` queries and do **not** enqueue into `sync_outbox` or `sync_tombstones`. |
| **Remote Apply Safety** | **PASS (Foundation Only)** | `apply_remote_operation_idempotent_in_pool` deduplicates via `sync_applied_ops` and records `sync_conflicts`, but does not yet mutate domain tables (`notes`, `folders`, `reminders`) — scoped for Stage 2. |
| **Test Coverage** | **PASS (9/9 Rust, 18/18 Node)** | All 10 Stage 1 SQLite scenarios pass against real SQLite files in `sync.rs`. |

---

## 2. Detailed Findings

### Finding 1 [HIGH]: Missing Outbox & Tombstone Hooks for Folders & Permanent Note Delete
- **Files:** [frontend/src/database.js:200-223,307-330](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/database.js#L200-L223)
- **Observed Code:** `createFolder`, `removeNotePermanently`, and `deleteFolder` execute SQL directly via `tauri-plugin-sql` (`conn.execute(...)`).
- **Impact:** Folder creations/deletions and permanent note deletions are **not** recorded in `sync_outbox`, `sync_entities`, or `sync_tombstones`. Before Stage 2 cloud uploads begin, these 3 operations must be moved to Rust `sqlx::Transaction` commands calling `sync::enqueue_operation_in_tx`.

### Finding 2 [MEDIUM]: Soft-Delete (Trash) vs. Hard-Delete Semantics in `save_note_in_pool`
- **File:** [src-tauri/src/lib.rs:184-188](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/src-tauri/src/lib.rs#L184-L188)
- **Observed Code:** `let op_type = if deleted_at.is_some() { "delete" } else { "upsert" };`
- **Impact:** Moving a note to Trash sets `deleted_at` (a soft-delete state that can be restored), whereas `removeNotePermanently` is a hard delete. Emitting `"upsert"` (carrying `deleted_at`) for Trash/Restore and reserving `"delete"` + `sync_tombstones` for `removeNotePermanently` prevents remote devices from permanently deleting trashed notes.

### Finding 3 [LOW]: `apply_remote_operation_idempotent_in_pool` Scope
- **File:** [src-tauri/src/sync.rs:515-630](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/src-tauri/src/sync.rs#L515-L630)
- **Observed Behavior:** Updates `sync_entities`, `sync_applied_ops`, and `sync_conflicts`, without yet writing payloads into `notes`/`folders`/`tags`/`reminders`. Stage 2 must implement domain-table application inside the same transaction.

### Finding 4 [LOW]: Extra Backup on Brand-New DB Startup
- **File:** [frontend/src/database.js:183-190](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/database.js#L183-L190)
- **Observed Behavior:** On a brand-new database (`0 → 2 → 3`), `curVer` becomes `2` after `runMigrations(v1v2Migrations)`, triggering `backup_database` (`v2_to_v3`) even though no pre-existing user data was present. Safe, but slightly redundant on first launch.

---

## 3. Recommended Pre-Stage 2 Remediation

Before implementing Stage 2 (Sync Core & Provider Adapters), apply a brief **Stage 1.1** cleanup:
1. Add Rust atomic commands `create_folder_atomic`, `delete_folder_atomic`, and `delete_note_permanently_atomic` calling `enqueue_operation_in_tx`.
2. Change `save_note_in_pool` to emit `"upsert"` for Trash/Restore (`deleted_at` in payload) and reserve `"delete"` + `sync_tombstones` for `delete_note_permanently_atomic`.
3. Add Rust SQLite tests for folder create/delete and permanent note delete outbox/tombstone behavior.

---

### STOP CONDITION
Audit complete. No source files were modified and Stage 2 was not started. Awaiting your review and authorization.
