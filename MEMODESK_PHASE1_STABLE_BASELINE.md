# MEMODESK — PHASE 1 STABLE BASELINE

**Date:** 2026-11-26  
**Role:** Senior Software Architect & Lead Developer  
**Location:** `D:\my creation\MemoDesk_Phase1_Source\memodesk`  
**Git Status:** Not a Git repository (`.git` absent)

---

## 1. Frozen Toolchain & Dependency Versions

| Component | Version |
| :--- | :--- |
| **Application Version (Pre-Release Baseline)** | `0.1.0` (targeted for `1.0.0` Windows Release) |
| **Tauri Core (`tauri` / `tauri-build`)** | `2.12.7` / `2.7.6` |
| **Tauri CLI (`@tauri-apps/cli`)** | `2.12.6` |
| **Tauri JS API (`@tauri-apps/api`)** | `2.12.5` |
| **SQLite Plugin (`tauri-plugin-sql` / `@tauri-apps/plugin-sql`)** | `2.6.0` / `2.6.0` (`sqlx 0.8.6`, `libsqlite3-sys 0.30.1`) |
| **Vite Bundler (`vite`)** | `8.3.8` |
| **Rust Compiler (`rustc` / `cargo`)** | `1.100.0` (`stable-x86_64-pc-windows-msvc`) |
| **MSVC C++ Build Tools / Windows SDK** | VS 2022 BuildTools (`14.44.35207`) / SDK `10.0.26100.0` |
| **Node.js / npm** | `v24.20.0` / `11.19.0` |
| **WebView2 Runtime** | `155.0.4283.62` |

---

## 2. SQLite Schema (Version 1)

- **Schema Version:** `PRAGMA user_version = 1`
- **Journal Mode:** `WAL` (`PRAGMA journal_mode = WAL`, `PRAGMA busy_timeout = 5000`, `PRAGMA foreign_keys = ON`)
- **Database Path:** `%APPDATA%\com.memodesk.desktop\memodesk.db`
- **Tables:**
  - `folders` (`id TEXT PRIMARY KEY`, `name TEXT NOT NULL UNIQUE`, `color TEXT`, `created_at TEXT`, `updated_at TEXT`)
  - `notes` (`id TEXT PRIMARY KEY`, `title TEXT`, `content TEXT`, `folder_id TEXT REFERENCES folders(id) ON DELETE SET NULL`, `is_pinned INTEGER`, `is_archived INTEGER`, `deleted_at TEXT`, `created_at TEXT`, `updated_at TEXT`)
  - `tags` (`id TEXT PRIMARY KEY`, `name TEXT NOT NULL UNIQUE`, `created_at TEXT`)
  - `note_tags` (`note_id TEXT REFERENCES notes(id) ON DELETE CASCADE`, `tag_id TEXT REFERENCES tags(id) ON DELETE CASCADE`, `PRIMARY KEY(note_id, tag_id)`)
- **Indexes:** `idx_notes_updated`, `idx_notes_folder`, `idx_notes_deleted`

---

## 3. Verified Phase 1 Features

- 3-pane offline-first workspace (Sidebar, Notes List, Rich-Text Editor)
- Notes CRUD (Create, Edit, Duplicate, Soft-Delete to Trash, Restore, Permanent Delete)
- Revision-aware 500ms debounced autosave with `onCloseRequested` pending-save flush
- Atomic single-connection `sqlx::Transaction` note/tag persistence (`save_note_atomic`)
- WAL-safe staged `VACUUM INTO` pre-migration backup (`backup_database`) + `PRAGMA user_version` migrations
- Plain-text HTML-stripped search (`stripHtml` + `filterNotes`)
- Folders, Tags, Pinning, Archiving, Trash, Word/Character counts, Sort by Edited/Created

---

## 4. Permissions & Capabilities (`src-tauri/capabilities/default.json`)

- **Target Window:** `["main"]`
- **Permissions:** `["core:default", "core:window:allow-destroy", "sql:default", "sql:allow-execute"]`
- **CSP (`src-tauri/tauri.conf.json`):**
  `default-src 'self' asset: http://asset.localhost; img-src 'self' asset: http://asset.localhost data:; style-src 'self' 'unsafe-inline'; script-src 'self'; connect-src ipc: http://ipc.localhost`

---

## 5. Baseline Build & Test Results

- `npm run check`: **PASS** (exit `0`)
- `npm test`: **PASS** (`16/16` Node tests)
- `npm run build:vite`: **PASS** (`14` modules → `dist/`)
- `cargo check`: **PASS** (exit `0`)
- `cargo test --lib`: **PASS** (`4/4` real SQLite tests)
- Stage E Live Desktop Launch & Restart Persistence (`MEMODESK_STAGE_E_PERSISTENCE_TEST`): **PASS**
