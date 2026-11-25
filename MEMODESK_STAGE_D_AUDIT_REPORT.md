# MEMODESK — STAGE D: SQLITE RELIABILITY AUDIT REPORT

**Date:** 2026-11-26  
**Role:** Senior Software Architect & Lead Developer  
**Stage:** Stage D — SQLite Reliability Audit (Read-Only)  
**Location:** `D:\my creation\MemoDesk_Phase1_Source\memodesk`  
**Status:** Audit Complete — Awaiting Explicit Approval Before Implementation  

---

## 1. Existing SQLite Schema (Version 1)

Defined in [frontend/src/database.js](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/database.js#L9-L17):

- **`folders`**: `id TEXT PRIMARY KEY`, `name TEXT NOT NULL UNIQUE`, `color TEXT NOT NULL DEFAULT '#7886a5'`, `created_at TEXT NOT NULL`, `updated_at TEXT NOT NULL`
- **`notes`**: `id TEXT PRIMARY KEY`, `title TEXT NOT NULL DEFAULT ''`, `content TEXT NOT NULL DEFAULT ''`, `folder_id TEXT REFERENCES folders(id) ON DELETE SET NULL`, `is_pinned INTEGER NOT NULL DEFAULT 0`, `is_archived INTEGER NOT NULL DEFAULT 0`, `deleted_at TEXT`, `created_at TEXT NOT NULL`, `updated_at TEXT NOT NULL`
- **`tags`**: `id TEXT PRIMARY KEY`, `name TEXT NOT NULL UNIQUE`, `created_at TEXT NOT NULL`
- **`note_tags`**: `note_id TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE`, `tag_id TEXT NOT NULL REFERENCES tags(id) ON DELETE CASCADE`, `PRIMARY KEY(note_id, tag_id)`
- **Indexes**: `idx_notes_updated` (`notes(updated_at DESC)`), `idx_notes_folder` (`notes(folder_id)`), `idx_notes_deleted` (`notes(deleted_at)`)
- **Version Marker**: `PRAGMA user_version = 1` (currently set unconditionally, never read).
- **Database Path**: `sqlite:memodesk.db` (preloaded in [src-tauri/tauri.conf.json](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/src-tauri/tauri.conf.json#L41-L45), registered in [src-tauri/src/lib.rs](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/src-tauri/src/lib.rs#L4)).

---

## 2. Data-Flow Analysis

1. **Application Initialization ([main.js:51](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/main.js#L51), [database.js:7-18](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/database.js#L7-L18)):**
   `boot()` → `initializeDatabase()` → `Database.load('sqlite:memodesk.db')` → `PRAGMA foreign_keys = ON` → 7 DDL statements → `PRAGMA user_version = 1` → `refresh()` (`Promise.all([getNotes(), getFolders()])`).
2. **Note Creation ([main.js:21](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/main.js#L21)):**
   `flushSave()` → generates UUID + `nowIso()` → `saveNote(n)` → prepends to `state.notes` → `loadEditor(n)`.
3. **Auto-Save & Note Updates ([main.js:25-27](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/main.js#L25-L27), [database.js:34-41](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/database.js#L34-L41)):**
   Input in `#noteTitle` / `#noteBody` or tag change → `scheduleSave()` (500ms `setTimeout`) → `persistEditor()` → `sanitizeRichHtml()` → `saveNote(n)` (`UPSERT` into `notes`, `DELETE` all `note_tags`, loop `INSERT` tags + `SELECT` + `INSERT note_tags`) → updates `state.notes[i]`.
4. **Note Deletion ([main.js:31-33](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/main.js#L31-L33), [database.js:42](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/database.js#L42)):**
   Soft delete sets `deleted_at = nowIso()` via `saveNote()`. Permanent delete calls `DELETE FROM notes WHERE id = ?` (cascades `note_tags`).
5. **Folder Operations ([main.js:11-15](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/main.js#L11-L15), [database.js:19-28,43](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/database.js#L19-L28)):**
   `createFolder` inserts row; `deleteFolder` deletes row (`ON DELETE SET NULL` detaches notes).
6. **Database Reconnection:** Currently **none**. `db` is loaded once at startup with no re-initialization or retry on closed/invalidated connection.

---

## 3. Confirmed Defects & Suspected Risks

### Confirmed Defects
1. **Non-Atomic Note & Tag Persistence ([database.js:37-39](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/database.js#L37-L39)):**
   `saveNote()` executes `UPSERT notes`, `DELETE FROM note_tags`, and a per-tag `INSERT/SELECT/INSERT` loop as separate async IPC calls. A failure mid-loop leaves `note_tags` wiped or partially written.
2. **Timestamp Desynchronization ([main.js:26,30](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/main.js#L26) vs [database.js:35](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/database.js#L35)):**
   `persistEditor()` ignores the `data` object returned by `saveNote(n)` and overwrites `state.notes[i].updated_at` with a newly generated `nowIso()`. `toggleField()` (`main.js:30`) also ignores the returned `updated_at`.
3. **Auto-Save Concurrency & Stale Overwrite ([main.js:25-27](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/main.js#L25-L27)):**
   - `persistEditor()` uses a 30ms recursive polling loop (`if (state.saving) ... return persistEditor()`).
   - If the user types during an in-flight `saveNote(n)`, `persistEditor()` overwrites `state.notes[i]` with the pre-save snapshot and calls `setSaved()` even though newer unsaved edits remain in the DOM.
   - No `beforeunload` / `visibilitychange` flush exists, risking loss of edits made within 500ms of closing the window.
4. **No Versioned Migration Runner ([database.js:9-17](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/database.js#L9-L17)):**
   `initializeDatabase()` blindly sets `PRAGMA user_version = 1` without inspecting the existing `user_version`.
5. **Raw HTML Search Leak ([core.js:21](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/core.js#L21)):**
   `filterNotes()` searches `note.content` directly, matching HTML tags/entities (e.g. `<div>`, `<blockquote>`, `&nbsp;`) instead of visible note text.
6. **Raw SQLite Constraint Error on Duplicate Folder ([database.js:27](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/database.js#L27)):**
   SQLite mode surfaces raw `UNIQUE constraint failed: folders.name` instead of a user-friendly error.

### Suspected Risks
1. **Connection-Pool Transaction Splitting (`tauri-plugin-sql` / `sqlx`):**
   `tauri-plugin-sql` uses an `sqlx::SqlitePool`. Issuing `BEGIN` and `COMMIT` across separate `db.execute()` IPC calls can hit different pooled connections unless serialized or batched.
2. **`SQLITE_BUSY` & Missing WAL / Busy Timeout:**
   `PRAGMA journal_mode = WAL` and `PRAGMA busy_timeout = 5000` are not configured, increasing lock contention risk.

---

## 4. Backward-Compatible Migration Design

- **Current Schema Version:** `1` (or `0` for a brand-new database file).
- **Migration Strategy (`PRAGMA user_version`):**
  1. Query current version: `SELECT user_version` / `PRAGMA user_version`.
  2. Define an ordered `MIGRATIONS` list starting at `version: 1` (idempotent `CREATE TABLE IF NOT EXISTS` + `CREATE INDEX IF NOT EXISTS`).
  3. Execute only migrations with `m.version > currentVersion` sequentially, updating `PRAGMA user_version = <m.version>` after each step.
  4. **Zero destructive operations:** Never `DROP` or recreate existing tables; existing user notes, folders, and tags are preserved untouched.

---

## 5. Proposed Fixes & Exact Files to Modify

1. **[frontend/src/core.js](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/core.js):**
   - Add pure helper `stripHtml(html)` (strips tags, normalizes `&nbsp;` and whitespace) and use it in `filterNotes()` so search matches visible text, not HTML markup.
2. **[frontend/src/database.js](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/database.js):**
   - Configure `PRAGMA foreign_keys = ON`, `PRAGMA busy_timeout = 5000`, `PRAGMA journal_mode = WAL`.
   - Implement `runMigrations(db)` reading `PRAGMA user_version`.
   - Serialize all SQLite writes through an async write queue (`withWriteLock`) to eliminate concurrent write races and connection-pool interleaving.
   - Make `saveNote()` tag synchronization atomic (single-statement / serialized transaction with rollback protection) and ensure `ensureDb()` reconnects if `db` is uninitialized.
   - Map `UNIQUE` constraint errors on `createFolder` to `'A folder with this name already exists.'`.
3. **[frontend/src/main.js](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/main.js):**
   - Replace recursive 30ms polling in `persistEditor()` with a revision counter (`saveRevision`) + serialized save promise so stale saves never overwrite newer edits or falsely mark `Saved locally`.
   - Adopt the exact `saved` record (including `updated_at`) returned by `saveNote()` in both `persistEditor()` and `toggleField()`.
   - Flush pending saves on `beforeunload` / `visibilitychange`.
4. **[tests/core.test.js](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/tests/core.test.js) (and new unit tests if approved):**
   - Add tests for `stripHtml` / HTML-tag-free `filterNotes` search, and database/preview-mode CRUD + tag atomicity tests.

*(No changes required to `src-tauri/` Rust files or `tauri.conf.json` unless connection-pool behavior requires it.)*

---

## 6. Backup & Rollback Plan

- **Before Running Any Migration / Live DB Test:**
  1. Copy `%APPDATA%\com.memodesk.desktop\memodesk.db` (plus `-wal`/`-shm` if present) to `memodesk.db.bak.<timestamp>`.
  2. Never run `DROP TABLE`, `TRUNCATE`, or `DELETE` during schema initialization.
- **Rollback:**
  - If a migration or write regression occurs, restore `memodesk.db.bak.<timestamp>` and revert the 3 frontend JS files (`core.js`, `database.js`, `main.js`).

---

## 7. Stage D Test Plan (Post-Approval)

1. `npm run check` and `npm test` (existing 6 tests + new `stripHtml` / search / database reliability tests).
2. `npm run build:vite` and `cargo check`.
3. Live `npm run dev` / SQLite integration verification: create/edit/tag/search/pin/archive/trash/restore notes, verify `PRAGMA user_version`, verify restart persistence.

---

### STOP CONDITION
No source files were modified and no migrations were executed. Awaiting your explicit approval to implement Stage D fixes.
