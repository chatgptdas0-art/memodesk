# MEMODESK — CLOUD SYNC ARCHITECTURE & IMPLEMENTATION PLAN (v1.2.0)

**Date:** 2026-11-26  
**Role:** Senior Software Architect & Lead Developer  
**Current Stable Version:** `v1.1.0`  
**Proposed Target:** `v1.2.0`  
**Mode:** Offline-First, Bidirectional Multi-Device Sync (Google Drive + Microsoft OneDrive)  
**Status:** Architecture Planning Only — Awaiting Independent Review & Authorization  

---

## 1. Existing Architecture Audit Findings (`v1.1.0`)

Inspection of the actual codebase confirms:
- **SQLite Schema Version:** `PRAGMA user_version = 2` ([frontend/src/database.js](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/frontend/src/database.js#L11-L36)).
- **Existing Tables (6):**
  - `folders`, `notes`, `tags`, `note_tags` (v1)
  - `reminders`, `reminder_occurrences` (v2)
- **Persistence & Atomicity:**
  - Notes & tags are persisted atomically in Rust via `save_note_atomic` ([src-tauri/src/lib.rs](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/src-tauri/src/lib.rs#L78-L169)) using a single-connection `SqlitePool` (`max_connections(1)`) with `WAL`, `foreign_keys = ON`, and `busy_timeout = 5000ms`.
  - Reminders & occurrences are persisted atomically via `sqlx::Transaction` in [src-tauri/src/reminders.rs](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/src-tauri/src/reminders.rs), with a 15-second background scheduler (`spawn_reminder_scheduler`) and `TrayIconBuilder` close-to-tray behavior.
- **Backup Mechanism:** `backup_database_at` (`lib.rs`) uses staged `VACUUM INTO` + `PRAGMA integrity_check` + atomic rename before schema upgrades.
- **Available Crates in `Cargo.lock`:** `reqwest 0.13.5`, `sha2 0.11.2`, `base64 0.22.1`, `rand 0.10.4`, `url 2.5.9`, `chrono 0.4.45`, `windows 0.62.2` (supports DPAPI `CryptProtectData` / Windows Credential Manager `CredWriteW`).

---

## 2. Proposed Component Architecture

```
┌────────────────────────────────────────────────────────────────────────────┐
│                        Frontend (WebView2 / Vanilla JS)                    │
│  Cloud Sync Center UI  │  Conflict Center UI  │  Notes & Reminders UI      │
└──────────────┬──────────────────┬────────────────────────┬─────────────────┘
               │ Tauri IPC        │                        │
               ▼                  ▼                        ▼
┌────────────────────────────────────────────────────────────────────────────┐
│                   Rust Sync Core (src-tauri/src/sync/)                     │
│  - Outbox Enqueue (hooked into note/folder/tag/reminder transactions)      │
│  - Revision & Causal Conflict Engine (Keep Local / Cloud / Both)           │
│  - Scheduler (Startup, Debounced 5s, 5m Periodic, Sleep/Wake, Reconnect)   │
│  - OAuth 2.0 + PKCE Loopback Server (127.0.0.1:<port>) + System Browser    │
│  - Windows Credential Manager / DPAPI Token Vault (no plaintext tokens)    │
└───────────────┬──────────────────────────────────────────┬─────────────────┘
                │ trait CloudSyncProvider                  │
       ┌────────▼────────┐                        ┌────────▼────────┐
       │ GoogleDrive     │                        │ OneDrive        │
       │ Adapter         │                        │ Adapter         │
       │ (Drive API v3)  │                        │ (Graph v1.0)    │
       └─────────────────┘                        └─────────────────┘
```

- **Strict Separation:** The Rust sync core (`sync/engine.rs`, `sync/conflict.rs`, `sync/outbox.rs`) contains **zero** provider-specific HTTP logic and communicates solely through an async `CloudSyncProvider` trait (`connect`, `handle_callback`, `refresh_token`, `upload_batch`, `download_batch`, `discover_changes`, `disconnect`).
- **Primary Database:** Local SQLite (`memodesk.db`) remains the single source of truth. The live `.db` file is **never** uploaded; instead, immutable, uniquely named JSON operation batches (`opbatch_<device_id>_<seq>_<uuid>.json`) are uploaded and downloaded.

---

## 3. Database Migration Design (`v2 → v3`)

- **Safety Guarantees:** Pre-migration `VACUUM INTO` backup (`memodesk.db.bak.v2_to_v3.<ts>`), single-connection `sqlx::Transaction`, rollback on failure, zero `DROP` or data resets.
- **Additive v3 Tables (`PRAGMA user_version = 3`):**
  1. `sync_workspace`: `workspace_id TEXT PRIMARY KEY`, `device_id TEXT NOT NULL`, `last_device_seq INTEGER NOT NULL DEFAULT 0`, `auto_sync_enabled INTEGER NOT NULL DEFAULT 1`, `created_at_utc TEXT NOT NULL`.
  2. `sync_providers`: `provider TEXT PRIMARY KEY` (`google_drive` | `onedrive`), `connected INTEGER NOT NULL DEFAULT 0`, `account_label TEXT`, `remote_root_id TEXT`, `cursor TEXT`, `last_sync_utc TEXT`, `last_error TEXT`, `backoff_until_utc TEXT`.
  3. `sync_entities`: `(entity_type TEXT, entity_id TEXT, PRIMARY KEY(entity_type, entity_id))`, `entity_revision INTEGER NOT NULL DEFAULT 1`, `last_synced_revision INTEGER NOT NULL DEFAULT 0`, `last_synced_hash TEXT`, `deleted_at_utc TEXT`, `updated_at_utc TEXT NOT NULL`.
  4. `sync_outbox`: `operation_id TEXT PRIMARY KEY`, `provider TEXT NOT NULL`, `entity_type TEXT NOT NULL`, `entity_id TEXT NOT NULL`, `operation_type TEXT NOT NULL`, `device_sequence INTEGER NOT NULL`, `base_revision INTEGER NOT NULL`, `entity_revision INTEGER NOT NULL`, `payload_json TEXT NOT NULL`, `created_at_utc TEXT NOT NULL`, `status TEXT NOT NULL DEFAULT 'pending'`, `retry_count INTEGER NOT NULL DEFAULT 0`.
  5. `sync_applied_ops`: `operation_id TEXT PRIMARY KEY`, `origin_device_id TEXT NOT NULL`, `applied_at_utc TEXT NOT NULL` (guarantees idempotency).
  6. `sync_conflicts`: `id TEXT PRIMARY KEY`, `entity_type TEXT NOT NULL`, `entity_id TEXT NOT NULL`, `conflict_kind TEXT NOT NULL` (`edit_edit` | `delete_edit`), `local_snapshot_json TEXT NOT NULL`, `remote_snapshot_json TEXT NOT NULL`, `remote_operation_id TEXT NOT NULL`, `created_at_utc TEXT NOT NULL`, `resolved_at_utc TEXT`, `resolution TEXT`.
  7. `sync_tombstones`: `(entity_type TEXT, entity_id TEXT, PRIMARY KEY(entity_type, entity_id))`, `deleted_at_utc TEXT NOT NULL`, `purge_after_utc TEXT NOT NULL` (default 30-day retention after all connected providers acknowledge).

---

## 4. Synchronization Data Model (Operation Envelope)

Every local mutation (within the same SQLite transaction as the entity write) enqueues a versioned operation envelope:
```json
{
  "schema_version": 1,
  "operation_id": "01936a1b-...-uuid",
  "workspace_id": "ws-...",
  "entity_type": "note | folder | tag | note_tag | reminder",
  "entity_id": "uuid",
  "operation_type": "upsert | delete",
  "origin_device_id": "dev-...",
  "device_sequence": 42,
  "base_revision": 3,
  "entity_revision": 4,
  "created_at_utc": "2026-11-26T10:00:00.000Z",
  "payload": { "...": "..." }
}
```
- **Reminder Isolation:** Only `reminders` definitions (title, description, `due_at_utc`, timezone, priority, recurrence, shared `status`, `completed_at`, `snoozed_until_utc`) are synchronized. Device-local `reminder_occurrences` (`notified_at`) are **never** synced so each device fires its own local notification reliably.
- **Immutable Batches:** Uploaded as `batches/<origin_device_id>/<min_seq>-<max_seq>_<uuid>.json`, preventing concurrent writers from overwriting each other.

---

## 5. Provider Storage Designs

### A. Google Drive Adapter
- **API:** Google Drive API v3 (`https://www.googleapis.com/drive/v3` & `https://www.googleapis.com/upload/drive/v3`).
- **Scope:** `https://www.googleapis.com/auth/drive.file` (least-privilege; accesses only files/folders created by MemoDesk).
- **Folder Layout:** App-created visible folder `MemoDesk Sync` (`remote_root_id` cached in `sync_providers`), containing `batches/` and `workspace.json`.
- **Incremental Discovery:** `changes.getStartPageToken` on initial connect, followed by `changes.list?pageToken=<cursor>` filtered to files inside `MemoDesk Sync`.
- **Rate Limiting:** Honors HTTP `429` / `503` `Retry-After` header + jittered exponential backoff stored in `backoff_until_utc`.

### B. Microsoft OneDrive Adapter
- **API:** Microsoft Graph v1.0 (`https://graph.microsoft.com/v1.0`).
- **Permission:** Delegated `Files.ReadWrite.AppFolder` (plus `offline_access` and `User.Read` or `profile` for account identity).
- **Folder Layout:** Application-private folder `/me/drive/special/approot` (`batches/` + `workspace.json`).
- **Incremental Discovery:** `/me/drive/special/approot/delta` storing the `@odata.deltaLink` cursor in `sync_providers.cursor`.
- **Rate Limiting:** Honors HTTP `429` `Retry-After` and `5xx` transient retries with exponential backoff.

---

## 6. OAuth 2.0 + PKCE & Security Model

- **Flow:** Authorization Code + PKCE (`S256` code challenge via `sha2` + `rand` + `base64` URL-safe). Opens system default browser; receives redirect on ephemeral `http://127.0.0.1:<port>/callback` listener with `state` CSRF validation and timeout/cancellation handling.
- **No Embedded Secrets / No Plaintext Tokens:** Zero client secrets embedded in the binary. Access/refresh tokens are **never** written to SQLite or logs; stored exclusively in **Windows Credential Manager** (`CredWriteW` / `CredReadW` / `CredDeleteW` keyed per provider) or DPAPI-encrypted blob (`CryptProtectData`).
- **App Registration Requirements:**
  - **Google Cloud:** OAuth 2.0 Client ID type **Desktop app**, `drive.file` scope, loopback `http://127.0.0.1` redirect enabled.
  - **Microsoft Entra ID:** Public client / Mobile & desktop application, redirect URI `http://localhost` / `http://127.0.0.1`, delegated `Files.ReadWrite.AppFolder` + `offline_access`.

---

## 7. Conflict Resolution Algorithm

1. **Idempotency Check:** If `operation_id` exists in `sync_applied_ops`, skip immediately.
2. **Causal Ordering & Automatic Merge:**
   - Independent entities (`entity_id` differs, or only one side mutated since `last_synced_revision`) apply automatically and update `sync_entities`.
   - If `remote.base_revision == local.entity_revision` and no un-synced local outbox ops exist for `(entity_type, entity_id)`: fast-forward local state to `remote.entity_revision`.
3. **Concurrent Conflict Detection:**
   - If local has un-synced pending changes (or `local.entity_revision != remote.base_revision` with differing payload hashes):
     - **Do NOT silently discard.** Insert a row into `sync_conflicts` (`edit_edit` or `delete_edit`) preserving both `local_snapshot_json` and `remote_snapshot_json`.
     - **User Resolution Options in Conflict Center:**
       - **Keep Local** (creates new op with `entity_revision = max + 1` superseding remote).
       - **Keep Cloud** (applies remote snapshot locally and clears conflict).
       - **Keep Both** (for Notes: duplicates conflicting version as `"<Title> (Conflict Copy)"`).
       - **Review** (side-by-side diff preview before choosing).
4. **Tombstone Retention:** Deletions write `sync_tombstones` (`purge_after_utc = now + 30 days`) so offline devices receive delete operations before tombstones are pruned.

---

## 8. Dual-Provider Behavior & Automatic Sync

- **Independent Provider Cursors:** Users may connect Google Drive only, OneDrive only, or both. Each enabled provider maintains its own `sync_outbox` rows, `cursor`, `last_sync_utc`, and `last_error`.
- **UI Clarity:** Cloud Sync Center explicitly states: *"Devices must share at least one connected cloud account (Google Drive or OneDrive) to sync with each other. Different provider accounts do not automatically cross-sync."*
- **Automatic Sync Triggers:** App startup, 5s debounced trigger after local writes, 5-minute periodic timer, manual **Sync Now**, network reconnect, and Windows sleep/wake recovery. Sync operates while MemoDesk is open or in the system tray, and pauses if the user quits MemoDesk completely.

---

## 9. Cloud Sync Center UI

- **Navigation:** Add **Cloud Sync** entry in sidebar + status indicator.
- **Controls:** Per-provider cards (Google Drive & OneDrive) showing connection status, connected account email/name, last successful sync, pending operation count, error/rate-limit banner, **Sync Now**, **Auto-Sync** toggle, **Disconnect** (preserves all local SQLite data), **Conflict Center** badge/drawer, and **Backup / Recovery** shortcut.

---

## 10. Privacy, Cost & Limitations

- Zero cloud backend, zero Firebase/Supabase, zero analytics/telemetry, zero paid APIs.
- Per user decision, **client-side encryption is disabled**: operation JSON batches are stored unencrypted in the user's own Google Drive (`MemoDesk Sync`) / OneDrive (`AppFolder`), protected by provider TLS/at-rest controls and subject to provider storage/API quotas.

---

## 11. Testing Plan (20 Required Scenarios)

Routine automated tests (`cargo test --lib` + `npm test`) will use an in-memory/mock `CloudSyncProvider` implementation, while real provider integration tests will use dedicated test accounts:
1. First-device initialization (`sync_workspace` + v3 migration).
2. Second-device initial sync (empty DB pulls all batches).
3. Note upload/download round-trip.
4. Reminder definition sync (verifying `reminder_occurrences` stay local).
5. Folder & tag + `note_tags` sync.
6. Offline edits queued in `sync_outbox` and flushed on reconnect.
7. Simultaneous edits on 2 devices.
8. Conflict preservation (Keep Local / Keep Cloud / Keep Both).
9. Delete propagation via tombstones & delete-vs-edit conflict.
10. Duplicate `operation_id` idempotency.
11. Expired OAuth token refresh & revocation handling.
12. HTTP 429 `Retry-After` rate-limit backoff.
13. Google Drive unavailable while OneDrive succeeds.
14. OneDrive unavailable while Google Drive succeeds.
15. Both providers enabled simultaneously.
16. Device with only one common provider.
17. Database migration from v2 → v3 preserving existing notes/reminders + rollback test.
18. Full offline operation with no cloud account connected.
19. Sync interrupted mid-upload (idempotent resume without duplicates).
20. Recovery after app restart / Windows sleep.

---

## 12. Estimated Implementation Stages (Pending Approval)

- **Stage 1:** v2 → v3 SQLite migration + outbox hooks + unit/rollback tests.
- **Stage 2:** Provider-independent Rust sync core + conflict engine + 20 mocked-provider tests.
- **Stage 3:** OAuth 2.0 PKCE loopback + Windows Credential Manager/DPAPI token vault.
- **Stage 4:** Google Drive v3 adapter + Microsoft OneDrive Graph v1.0 adapter.
- **Stage 5:** Cloud Sync Center & Conflict Center UI + automatic scheduler wiring.
- **Stage 6:** Live dual-provider integration testing & `v1.2.0` Windows release build.

---

### STOP CONDITION
Architecture planning is complete. No source files were modified, no packages were installed, and no OAuth credentials or cloud connections were created. Awaiting your independent review and authorization before starting Stage 1.
