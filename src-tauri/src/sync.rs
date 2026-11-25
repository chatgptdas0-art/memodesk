use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use sqlx::{Row, Sqlite, SqlitePool, Transaction};
use uuid::Uuid;

use crate::{format_sqlite_error, open_sqlite_pool, resolve_db_path};

pub const SYNC_ENVELOPE_SCHEMA_VERSION: i64 = 1;
pub const TOMBSTONE_RETENTION_DAYS: i64 = 30;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncOperation {
    pub operation_id: String,
    pub workspace_id: String,
    pub entity_type: String,
    pub entity_id: String,
    pub operation_type: String,
    pub origin_device_id: String,
    pub device_sequence: i64,
    pub base_revision: i64,
    pub entity_revision: i64,
    pub created_at_utc: String,
    pub schema_version: i64,
    pub payload: JsonValue,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncConflictRecord {
    pub id: String,
    pub entity_type: String,
    pub entity_id: String,
    pub conflict_kind: String,
    pub local_revision: i64,
    pub remote_revision: i64,
    pub local_snapshot_json: String,
    pub remote_snapshot_json: String,
    pub remote_operation_id: String,
    pub created_at_utc: String,
    pub resolved_at_utc: Option<String>,
    pub resolution: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ApplyOutcome {
    Applied,
    DuplicateSkipped,
    ConflictRecorded(String),
    DeferredMissingDependency(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionChoice {
    KeepLocal,
    KeepRemote,
    KeepBoth,
    Defer,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BatchApplyReport {
    pub applied: usize,
    pub duplicate_skipped: usize,
    pub conflicts: Vec<String>,
    pub deferred: Vec<String>,
    pub rejected: Vec<(String, String)>,
}

pub async fn migrate_to_v3_in_pool(pool: &SqlitePool) -> Result<i64, String> {
    let current_ver: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(pool)
        .await
        .map_err(|e| format_sqlite_error(&e))?;

    if current_ver >= 3 {
        return Ok(current_ver);
    }

    let mut tx = pool.begin().await.map_err(|e| format_sqlite_error(&e))?;

    let ddl_statements = [
        "CREATE TABLE IF NOT EXISTS sync_workspace (
            workspace_id TEXT PRIMARY KEY,
            local_device_id TEXT NOT NULL,
            last_device_sequence INTEGER NOT NULL DEFAULT 0,
            auto_sync_enabled INTEGER NOT NULL DEFAULT 0,
            schema_version INTEGER NOT NULL DEFAULT 3,
            created_at_utc TEXT NOT NULL,
            updated_at_utc TEXT NOT NULL
        )",
        "CREATE TABLE IF NOT EXISTS sync_devices (
            device_id TEXT PRIMARY KEY,
            device_name TEXT NOT NULL,
            platform TEXT NOT NULL,
            last_seen_utc TEXT NOT NULL,
            created_at_utc TEXT NOT NULL
        )",
        "CREATE TABLE IF NOT EXISTS sync_entities (
            entity_type TEXT NOT NULL,
            entity_id TEXT NOT NULL,
            sync_uuid TEXT NOT NULL UNIQUE,
            entity_revision INTEGER NOT NULL DEFAULT 1,
            last_synced_revision INTEGER NOT NULL DEFAULT 0,
            last_synced_hash TEXT,
            deleted_at_utc TEXT,
            updated_at_utc TEXT NOT NULL,
            PRIMARY KEY (entity_type, entity_id)
        )",
        "CREATE TABLE IF NOT EXISTS sync_outbox (
            operation_id TEXT PRIMARY KEY,
            workspace_id TEXT NOT NULL REFERENCES sync_workspace(workspace_id) ON DELETE CASCADE,
            entity_type TEXT NOT NULL,
            entity_id TEXT NOT NULL,
            operation_type TEXT NOT NULL,
            origin_device_id TEXT NOT NULL,
            device_sequence INTEGER NOT NULL,
            base_revision INTEGER NOT NULL,
            entity_revision INTEGER NOT NULL,
            payload_json TEXT NOT NULL,
            created_at_utc TEXT NOT NULL,
            schema_version INTEGER NOT NULL DEFAULT 1,
            status TEXT NOT NULL DEFAULT 'pending',
            retry_count INTEGER NOT NULL DEFAULT 0,
            last_error TEXT,
            next_retry_at_utc TEXT,
            UNIQUE(origin_device_id, device_sequence)
        )",
        "CREATE TABLE IF NOT EXISTS sync_applied_ops (
            operation_id TEXT PRIMARY KEY,
            origin_device_id TEXT NOT NULL,
            device_sequence INTEGER NOT NULL,
            entity_type TEXT NOT NULL,
            entity_id TEXT NOT NULL,
            applied_at_utc TEXT NOT NULL
        )",
        "CREATE TABLE IF NOT EXISTS sync_conflicts (
            id TEXT PRIMARY KEY,
            entity_type TEXT NOT NULL,
            entity_id TEXT NOT NULL,
            conflict_kind TEXT NOT NULL,
            local_revision INTEGER NOT NULL,
            remote_revision INTEGER NOT NULL,
            local_snapshot_json TEXT NOT NULL,
            remote_snapshot_json TEXT NOT NULL,
            remote_operation_id TEXT NOT NULL,
            created_at_utc TEXT NOT NULL,
            resolved_at_utc TEXT,
            resolution TEXT
        )",
        "CREATE TABLE IF NOT EXISTS sync_tombstones (
            entity_type TEXT NOT NULL,
            entity_id TEXT NOT NULL,
            sync_uuid TEXT NOT NULL,
            deleted_at_utc TEXT NOT NULL,
            purge_after_utc TEXT NOT NULL,
            PRIMARY KEY (entity_type, entity_id)
        )",
        "CREATE TABLE IF NOT EXISTS sync_providers (
            provider TEXT PRIMARY KEY,
            connected INTEGER NOT NULL DEFAULT 0,
            account_label TEXT,
            remote_root_id TEXT,
            last_sync_utc TEXT,
            last_error TEXT,
            updated_at_utc TEXT NOT NULL
        )",
        "CREATE TABLE IF NOT EXISTS sync_cursors (
            provider TEXT NOT NULL REFERENCES sync_providers(provider) ON DELETE CASCADE,
            cursor_key TEXT NOT NULL,
            cursor_value TEXT NOT NULL,
            updated_at_utc TEXT NOT NULL,
            PRIMARY KEY (provider, cursor_key)
        )",
        "CREATE INDEX IF NOT EXISTS idx_sync_outbox_status ON sync_outbox(status, device_sequence)",
        "CREATE INDEX IF NOT EXISTS idx_sync_outbox_entity ON sync_outbox(entity_type, entity_id)",
        "CREATE INDEX IF NOT EXISTS idx_sync_conflicts_open ON sync_conflicts(resolved_at_utc)",
        "CREATE INDEX IF NOT EXISTS idx_sync_tombstones_purge ON sync_tombstones(purge_after_utc)",
    ];

    for stmt in ddl_statements {
        sqlx::query(stmt)
            .execute(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
    }

    let now_iso = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let existing_ws: Option<String> =
        sqlx::query_scalar("SELECT workspace_id FROM sync_workspace LIMIT 1")
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;

    if existing_ws.is_none() {
        let ws_id = Uuid::new_v4().to_string();
        let dev_id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO sync_workspace (workspace_id, local_device_id, last_device_sequence, auto_sync_enabled, schema_version, created_at_utc, updated_at_utc)
             VALUES (?1, ?2, 0, 0, 3, ?3, ?3)",
        )
        .bind(&ws_id)
        .bind(&dev_id)
        .bind(&now_iso)
        .execute(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;

        let host_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows-PC".into());
        sqlx::query(
            "INSERT OR IGNORE INTO sync_devices (device_id, device_name, platform, last_seen_utc, created_at_utc)
             VALUES (?1, ?2, 'windows', ?3, ?3)",
        )
        .bind(&dev_id)
        .bind(&host_name)
        .bind(&now_iso)
        .execute(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;
    }

    // Backfill stable unique sync_uuid for any pre-existing v1/v2 entities
    for (entity_type, query_sql) in [
        ("folder", "SELECT id FROM folders"),
        ("note", "SELECT id FROM notes"),
        ("tag", "SELECT id FROM tags"),
        ("reminder", "SELECT id FROM reminders"),
    ] {
        let rows = sqlx::query(query_sql)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
        for row in rows {
            let entity_id: String = row.try_get("id").map_err(|e| format_sqlite_error(&e))?;
            let sync_uuid = Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT OR IGNORE INTO sync_entities (entity_type, entity_id, sync_uuid, entity_revision, last_synced_revision, updated_at_utc)
                 VALUES (?1, ?2, ?3, 1, 0, ?4)",
            )
            .bind(entity_type)
            .bind(&entity_id)
            .bind(&sync_uuid)
            .bind(&now_iso)
            .execute(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
        }
    }

    let note_tag_rows = sqlx::query("SELECT note_id, tag_id FROM note_tags")
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;
    for row in note_tag_rows {
        let note_id: String = row.try_get("note_id").map_err(|e| format_sqlite_error(&e))?;
        let tag_id: String = row.try_get("tag_id").map_err(|e| format_sqlite_error(&e))?;
        let composite_id = format!("{note_id}:{tag_id}");
        let sync_uuid = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT OR IGNORE INTO sync_entities (entity_type, entity_id, sync_uuid, entity_revision, last_synced_revision, updated_at_utc)
             VALUES ('note_tag', ?1, ?2, 1, 0, ?3)",
        )
        .bind(&composite_id)
        .bind(&sync_uuid)
        .bind(&now_iso)
        .execute(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;
    }

    sqlx::query("PRAGMA user_version = 3")
        .execute(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;

    tx.commit().await.map_err(|e| format_sqlite_error(&e))?;
    Ok(3)
}

pub async fn enqueue_operation_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    entity_type: &str,
    entity_id: &str,
    operation_type: &str,
    payload: JsonValue,
    now_utc: DateTime<Utc>,
) -> Result<Option<SyncOperation>, String> {
    // Only enqueue if sync_workspace has been initialized (v3 schema present)
    let ws_table_exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='sync_workspace'",
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?;
    if ws_table_exists == 0 {
        return Ok(None);
    }

    let ws_row = sqlx::query(
        "SELECT workspace_id, local_device_id, last_device_sequence FROM sync_workspace LIMIT 1",
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    let Some(ws) = ws_row else {
        return Ok(None);
    };

    let workspace_id: String = ws.try_get("workspace_id").map_err(|e| format_sqlite_error(&e))?;
    let origin_device_id: String = ws
        .try_get("local_device_id")
        .map_err(|e| format_sqlite_error(&e))?;
    let prev_seq: i64 = ws
        .try_get("last_device_sequence")
        .map_err(|e| format_sqlite_error(&e))?;
    let next_seq = prev_seq + 1;
    let now_iso = now_utc.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

    sqlx::query(
        "UPDATE sync_workspace SET last_device_sequence = ?1, updated_at_utc = ?2 WHERE workspace_id = ?3",
    )
    .bind(next_seq)
    .bind(&now_iso)
    .bind(&workspace_id)
    .execute(&mut **tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    let existing_entity = sqlx::query(
        "SELECT sync_uuid, entity_revision FROM sync_entities WHERE entity_type = ?1 AND entity_id = ?2",
    )
    .bind(entity_type)
    .bind(entity_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    let (sync_uuid, base_revision, entity_revision) = if let Some(row) = existing_entity {
        let uuid: String = row.try_get("sync_uuid").map_err(|e| format_sqlite_error(&e))?;
        let rev: i64 = row
            .try_get("entity_revision")
            .map_err(|e| format_sqlite_error(&e))?;
        (uuid, rev, rev + 1)
    } else {
        (Uuid::new_v4().to_string(), 0, 1)
    };

    let deleted_at = if operation_type == "delete" {
        Some(now_iso.clone())
    } else {
        None
    };

    sqlx::query(
        "INSERT INTO sync_entities (entity_type, entity_id, sync_uuid, entity_revision, last_synced_revision, deleted_at_utc, updated_at_utc)
         VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6)
         ON CONFLICT(entity_type, entity_id) DO UPDATE SET
           entity_revision = excluded.entity_revision,
           deleted_at_utc = excluded.deleted_at_utc,
           updated_at_utc = excluded.updated_at_utc",
    )
    .bind(entity_type)
    .bind(entity_id)
    .bind(&sync_uuid)
    .bind(entity_revision)
    .bind(&deleted_at)
    .bind(&now_iso)
    .execute(&mut **tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    if operation_type == "delete" {
        let purge_after = (now_utc + ChronoDuration::days(TOMBSTONE_RETENTION_DAYS))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        sqlx::query(
            "INSERT INTO sync_tombstones (entity_type, entity_id, sync_uuid, deleted_at_utc, purge_after_utc)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(entity_type, entity_id) DO UPDATE SET
               deleted_at_utc = excluded.deleted_at_utc,
               purge_after_utc = excluded.purge_after_utc",
        )
        .bind(entity_type)
        .bind(entity_id)
        .bind(&sync_uuid)
        .bind(&now_iso)
        .bind(&purge_after)
        .execute(&mut **tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;
    } else {
        sqlx::query("DELETE FROM sync_tombstones WHERE entity_type = ?1 AND entity_id = ?2")
            .bind(entity_type)
            .bind(entity_id)
            .execute(&mut **tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
    }

    let operation_id = Uuid::new_v4().to_string();
    let payload_json = serde_json::to_string(&payload).map_err(|e| e.to_string())?;

    sqlx::query(
        "INSERT INTO sync_outbox (operation_id, workspace_id, entity_type, entity_id, operation_type, origin_device_id, device_sequence, base_revision, entity_revision, payload_json, created_at_utc, schema_version, status, retry_count)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 0)",
    )
    .bind(&operation_id)
    .bind(&workspace_id)
    .bind(entity_type)
    .bind(entity_id)
    .bind(operation_type)
    .bind(&origin_device_id)
    .bind(next_seq)
    .bind(base_revision)
    .bind(entity_revision)
    .bind(&payload_json)
    .bind(&now_iso)
    .bind(SYNC_ENVELOPE_SCHEMA_VERSION)
    .execute(&mut **tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    Ok(Some(SyncOperation {
        operation_id,
        workspace_id,
        entity_type: entity_type.to_string(),
        entity_id: entity_id.to_string(),
        operation_type: operation_type.to_string(),
        origin_device_id,
        device_sequence: next_seq,
        base_revision,
        entity_revision,
        created_at_utc: now_iso,
        schema_version: SYNC_ENVELOPE_SCHEMA_VERSION,
        payload,
    }))
}

pub async fn get_pending_outbox_in_pool(
    pool: &SqlitePool,
    limit: i64,
) -> Result<Vec<SyncOperation>, String> {
    let rows = sqlx::query(
        "SELECT operation_id, workspace_id, entity_type, entity_id, operation_type, origin_device_id, device_sequence, base_revision, entity_revision, payload_json, created_at_utc, schema_version
         FROM sync_outbox
         WHERE status IN ('pending', 'retry')
         ORDER BY device_sequence ASC
         LIMIT ?1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let payload_str: String = row.try_get("payload_json").map_err(|e| format_sqlite_error(&e))?;
        let payload: JsonValue = serde_json::from_str(&payload_str).map_err(|e| e.to_string())?;
        out.push(SyncOperation {
            operation_id: row.try_get("operation_id").map_err(|e| format_sqlite_error(&e))?,
            workspace_id: row.try_get("workspace_id").map_err(|e| format_sqlite_error(&e))?,
            entity_type: row.try_get("entity_type").map_err(|e| format_sqlite_error(&e))?,
            entity_id: row.try_get("entity_id").map_err(|e| format_sqlite_error(&e))?,
            operation_type: row.try_get("operation_type").map_err(|e| format_sqlite_error(&e))?,
            origin_device_id: row.try_get("origin_device_id").map_err(|e| format_sqlite_error(&e))?,
            device_sequence: row.try_get("device_sequence").map_err(|e| format_sqlite_error(&e))?,
            base_revision: row.try_get("base_revision").map_err(|e| format_sqlite_error(&e))?,
            entity_revision: row.try_get("entity_revision").map_err(|e| format_sqlite_error(&e))?,
            created_at_utc: row.try_get("created_at_utc").map_err(|e| format_sqlite_error(&e))?,
            schema_version: row.try_get("schema_version").map_err(|e| format_sqlite_error(&e))?,
            payload,
        });
    }
    Ok(out)
}

pub async fn ack_outbox_operation_in_pool(
    pool: &SqlitePool,
    operation_id: &str,
) -> Result<(), String> {
    let mut tx = pool.begin().await.map_err(|e| format_sqlite_error(&e))?;
    let row = sqlx::query(
        "SELECT entity_type, entity_id, entity_revision FROM sync_outbox WHERE operation_id = ?1",
    )
    .bind(operation_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    if let Some(r) = row {
        let et: String = r.try_get("entity_type").map_err(|e| format_sqlite_error(&e))?;
        let eid: String = r.try_get("entity_id").map_err(|e| format_sqlite_error(&e))?;
        let rev: i64 = r.try_get("entity_revision").map_err(|e| format_sqlite_error(&e))?;
        sqlx::query("UPDATE sync_outbox SET status = 'acked' WHERE operation_id = ?1")
            .bind(operation_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
        sqlx::query(
            "UPDATE sync_entities SET last_synced_revision = MAX(last_synced_revision, ?1)
             WHERE entity_type = ?2 AND entity_id = ?3",
        )
        .bind(rev)
        .bind(&et)
        .bind(&eid)
        .execute(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;
    }
    tx.commit().await.map_err(|e| format_sqlite_error(&e))?;
    Ok(())
}

pub async fn mark_outbox_retry_in_pool(
    pool: &SqlitePool,
    operation_id: &str,
    error_msg: &str,
    next_retry_at_utc: &str,
) -> Result<(), String> {
    sqlx::query(
        "UPDATE sync_outbox
         SET status = 'retry', retry_count = retry_count + 1, last_error = ?1, next_retry_at_utc = ?2
         WHERE operation_id = ?3",
    )
    .bind(error_msg)
    .bind(next_retry_at_utc)
    .bind(operation_id)
    .execute(pool)
    .await
    .map_err(|e| format_sqlite_error(&e))?;
    Ok(())
}

pub fn validate_sync_operation(op: &SyncOperation) -> Result<(), String> {
    if op.operation_id.trim().is_empty() || op.operation_id.len() > 256 {
        return Err("Invalid operation_id: must be non-empty and <= 256 chars".into());
    }
    if op.workspace_id.trim().is_empty() || op.workspace_id.len() > 256 {
        return Err("Invalid workspace_id: must be non-empty and <= 256 chars".into());
    }
    if op.entity_id.trim().is_empty() || op.entity_id.len() > 256 {
        return Err("Invalid entity_id: must be non-empty and <= 256 chars".into());
    }
    if op.origin_device_id.trim().is_empty() || op.origin_device_id.len() > 256 {
        return Err("Invalid origin_device_id: must be non-empty and <= 256 chars".into());
    }
    if op.schema_version != SYNC_ENVELOPE_SCHEMA_VERSION {
        return Err(format!(
            "Unsupported schema_version: {} (expected {})",
            op.schema_version, SYNC_ENVELOPE_SCHEMA_VERSION
        ));
    }
    if !matches!(
        op.entity_type.as_str(),
        "note" | "folder" | "tag" | "note_tag" | "reminder"
    ) {
        return Err(format!("Unsupported entity_type: {}", op.entity_type));
    }
    if !matches!(op.operation_type.as_str(), "upsert" | "delete") {
        return Err(format!("Unsupported operation_type: {}", op.operation_type));
    }
    if op.device_sequence < 1 {
        return Err(format!("Invalid device_sequence: {}", op.device_sequence));
    }
    if op.base_revision < 0 || op.entity_revision < 1 {
        return Err(format!(
            "Invalid revisions: base={} entity={}",
            op.base_revision, op.entity_revision
        ));
    }
    if DateTime::parse_from_rfc3339(&op.created_at_utc).is_err() {
        return Err(format!("Invalid created_at_utc: {}", op.created_at_utc));
    }
    let obj = op
        .payload
        .as_object()
        .ok_or_else(|| "Invalid payload: must be a JSON object".to_string())?;

    if op.operation_type == "upsert" {
        match op.entity_type.as_str() {
            "note" => {
                if !obj.get("title").map(|v| v.is_string()).unwrap_or(false) {
                    return Err("Invalid note upsert payload: missing string 'title'".into());
                }
                if let Some(tags) = obj.get("tags") {
                    let arr = tags.as_array().ok_or_else(|| {
                        "Invalid note upsert payload: 'tags' must be an array".to_string()
                    })?;
                    if !arr.iter().all(|t| t.is_string()) {
                        return Err(
                            "Invalid note upsert payload: 'tags' items must be strings".into()
                        );
                    }
                }
            }
            "folder" => {
                let name = obj
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim())
                    .unwrap_or("");
                if name.is_empty() {
                    return Err("Invalid folder upsert payload: missing non-empty 'name'".into());
                }
            }
            "tag" => {
                let name = obj
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim())
                    .unwrap_or("");
                if name.is_empty() {
                    return Err("Invalid tag upsert payload: missing non-empty 'name'".into());
                }
            }
            "note_tag" => {
                let note_id = obj.get("note_id").and_then(|v| v.as_str()).unwrap_or("");
                let tag_id = obj.get("tag_id").and_then(|v| v.as_str()).unwrap_or("");
                if note_id.trim().is_empty() || tag_id.trim().is_empty() {
                    return Err(
                        "Invalid note_tag upsert payload: missing 'note_id' or 'tag_id'".into(),
                    );
                }
            }
            "reminder" => {
                let title = obj
                    .get("title")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim())
                    .unwrap_or("");
                let due = obj
                    .get("due_at_utc")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if title.is_empty() {
                    return Err(
                        "Invalid reminder upsert payload: missing non-empty 'title'".into(),
                    );
                }
                if DateTime::parse_from_rfc3339(due).is_err() {
                    return Err(
                        "Invalid reminder upsert payload: missing valid RFC3339 'due_at_utc'"
                            .into(),
                    );
                }
            }
            _ => {}
        }
    }
    Ok(())
}

async fn capture_local_snapshot_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    entity_type: &str,
    entity_id: &str,
    fallback_snapshot: &JsonValue,
) -> Result<JsonValue, String> {
    let captured = match entity_type {
        "note" => {
            let row = sqlx::query(
                "SELECT id, title, content, folder_id, is_pinned, is_archived, deleted_at, created_at, updated_at
                 FROM notes WHERE id = ?1",
            )
            .bind(entity_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
            if let Some(r) = row {
                let tags: Vec<String> = sqlx::query_scalar(
                    "SELECT t.name FROM tags t
                     INNER JOIN note_tags nt ON nt.tag_id = t.id
                     WHERE nt.note_id = ?1
                     ORDER BY t.name ASC",
                )
                .bind(entity_id)
                .fetch_all(&mut **tx)
                .await
                .map_err(|e| format_sqlite_error(&e))?;
                Some(serde_json::json!({
                    "id": r.try_get::<String, _>("id").map_err(|e| format_sqlite_error(&e))?,
                    "title": r.try_get::<String, _>("title").map_err(|e| format_sqlite_error(&e))?,
                    "content": r.try_get::<String, _>("content").map_err(|e| format_sqlite_error(&e))?,
                    "folder_id": r.try_get::<Option<String>, _>("folder_id").map_err(|e| format_sqlite_error(&e))?,
                    "is_pinned": r.try_get::<i64, _>("is_pinned").map_err(|e| format_sqlite_error(&e))?,
                    "is_archived": r.try_get::<i64, _>("is_archived").map_err(|e| format_sqlite_error(&e))?,
                    "deleted_at": r.try_get::<Option<String>, _>("deleted_at").map_err(|e| format_sqlite_error(&e))?,
                    "created_at": r.try_get::<String, _>("created_at").map_err(|e| format_sqlite_error(&e))?,
                    "updated_at": r.try_get::<String, _>("updated_at").map_err(|e| format_sqlite_error(&e))?,
                    "tags": tags
                }))
            } else {
                None
            }
        }
        "folder" => {
            let row = sqlx::query(
                "SELECT id, name, color, created_at, updated_at FROM folders WHERE id = ?1",
            )
            .bind(entity_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
            if let Some(r) = row {
                Some(serde_json::json!({
                    "id": r.try_get::<String, _>("id").map_err(|e| format_sqlite_error(&e))?,
                    "name": r.try_get::<String, _>("name").map_err(|e| format_sqlite_error(&e))?,
                    "color": r.try_get::<String, _>("color").map_err(|e| format_sqlite_error(&e))?,
                    "created_at": r.try_get::<String, _>("created_at").map_err(|e| format_sqlite_error(&e))?,
                    "updated_at": r.try_get::<String, _>("updated_at").map_err(|e| format_sqlite_error(&e))?,
                }))
            } else {
                None
            }
        }
        "tag" => {
            let row = sqlx::query("SELECT id, name, created_at FROM tags WHERE id = ?1")
                .bind(entity_id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(|e| format_sqlite_error(&e))?;
            if let Some(r) = row {
                Some(serde_json::json!({
                    "id": r.try_get::<String, _>("id").map_err(|e| format_sqlite_error(&e))?,
                    "name": r.try_get::<String, _>("name").map_err(|e| format_sqlite_error(&e))?,
                    "created_at": r.try_get::<String, _>("created_at").map_err(|e| format_sqlite_error(&e))?,
                }))
            } else {
                None
            }
        }
        "reminder" => {
            let row = sqlx::query(
                "SELECT id, title, description, due_at_utc, timezone, priority, recurrence, status, created_at, updated_at, completed_at, last_notified_at, snoozed_until_utc
                 FROM reminders WHERE id = ?1",
            )
            .bind(entity_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
            if let Some(r) = row {
                Some(serde_json::json!({
                    "id": r.try_get::<String, _>("id").map_err(|e| format_sqlite_error(&e))?,
                    "title": r.try_get::<String, _>("title").map_err(|e| format_sqlite_error(&e))?,
                    "description": r.try_get::<String, _>("description").map_err(|e| format_sqlite_error(&e))?,
                    "due_at_utc": r.try_get::<String, _>("due_at_utc").map_err(|e| format_sqlite_error(&e))?,
                    "timezone": r.try_get::<String, _>("timezone").map_err(|e| format_sqlite_error(&e))?,
                    "priority": r.try_get::<String, _>("priority").map_err(|e| format_sqlite_error(&e))?,
                    "recurrence": r.try_get::<String, _>("recurrence").map_err(|e| format_sqlite_error(&e))?,
                    "status": r.try_get::<String, _>("status").map_err(|e| format_sqlite_error(&e))?,
                    "created_at": r.try_get::<String, _>("created_at").map_err(|e| format_sqlite_error(&e))?,
                    "updated_at": r.try_get::<String, _>("updated_at").map_err(|e| format_sqlite_error(&e))?,
                    "completed_at": r.try_get::<Option<String>, _>("completed_at").map_err(|e| format_sqlite_error(&e))?,
                    "last_notified_at": r.try_get::<Option<String>, _>("last_notified_at").map_err(|e| format_sqlite_error(&e))?,
                    "snoozed_until_utc": r.try_get::<Option<String>, _>("snoozed_until_utc").map_err(|e| format_sqlite_error(&e))?,
                }))
            } else {
                None
            }
        }
        _ => None,
    };

    if let Some(snap) = captured {
        Ok(snap)
    } else {
        Ok(fallback_snapshot.clone())
    }
}

fn json_bool_as_i64(val: Option<&JsonValue>) -> i64 {
    match val {
        Some(JsonValue::Bool(b)) => {
            if *b {
                1
            } else {
                0
            }
        }
        Some(JsonValue::Number(n)) => n.as_i64().unwrap_or(0),
        _ => 0,
    }
}

async fn apply_domain_operation_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    entity_type: &str,
    entity_id: &str,
    operation_type: &str,
    payload: &JsonValue,
    fallback_ts: &str,
    now_utc: DateTime<Utc>,
) -> Result<(), String> {
    let now_iso = now_utc.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let expires_at =
        (now_utc + ChronoDuration::days(TOMBSTONE_RETENTION_DAYS))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

    match (entity_type, operation_type) {
        ("note", "upsert") => {
            let title = payload
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let content = payload
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let folder_id = payload
                .get("folder_id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let is_pinned = json_bool_as_i64(payload.get("is_pinned"));
            let is_archived = json_bool_as_i64(payload.get("is_archived"));
            let deleted_at = payload
                .get("deleted_at")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let created_at = payload
                .get("created_at")
                .and_then(|v| v.as_str())
                .unwrap_or(fallback_ts)
                .to_string();
            let updated_at = payload
                .get("updated_at")
                .and_then(|v| v.as_str())
                .unwrap_or(fallback_ts)
                .to_string();

            sqlx::query(
                "INSERT INTO notes (id, title, content, folder_id, is_pinned, is_archived, deleted_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(id) DO UPDATE SET
                   title = excluded.title,
                   content = excluded.content,
                   folder_id = excluded.folder_id,
                   is_pinned = excluded.is_pinned,
                   is_archived = excluded.is_archived,
                   deleted_at = excluded.deleted_at,
                   updated_at = excluded.updated_at",
            )
            .bind(entity_id)
            .bind(&title)
            .bind(&content)
            .bind(&folder_id)
            .bind(is_pinned)
            .bind(is_archived)
            .bind(&deleted_at)
            .bind(&created_at)
            .bind(&updated_at)
            .execute(&mut **tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;

            if let Some(tags_arr) = payload.get("tags").and_then(|v| v.as_array()) {
                sqlx::query("DELETE FROM note_tags WHERE note_id = ?1")
                    .bind(entity_id)
                    .execute(&mut **tx)
                    .await
                    .map_err(|e| format_sqlite_error(&e))?;

                for tag_val in tags_arr {
                    if let Some(raw_name) = tag_val.as_str() {
                        let tag_name = raw_name.trim().to_lowercase();
                        if tag_name.is_empty() {
                            continue;
                        }
                        let existing_id: Option<String> =
                            sqlx::query_scalar("SELECT id FROM tags WHERE name = ?1")
                                .bind(&tag_name)
                                .fetch_optional(&mut **tx)
                                .await
                                .map_err(|e| format_sqlite_error(&e))?;

                        let tag_id = if let Some(tid) = existing_id {
                            tid
                        } else {
                            let new_tid = Uuid::new_v4().to_string();
                            sqlx::query(
                                "INSERT INTO tags (id, name, created_at) VALUES (?1, ?2, ?3)",
                            )
                            .bind(&new_tid)
                            .bind(&tag_name)
                            .bind(&now_iso)
                            .execute(&mut **tx)
                            .await
                            .map_err(|e| format_sqlite_error(&e))?;
                            new_tid
                        };

                        sqlx::query(
                            "INSERT OR IGNORE INTO note_tags (note_id, tag_id) VALUES (?1, ?2)",
                        )
                        .bind(entity_id)
                        .bind(&tag_id)
                        .execute(&mut **tx)
                        .await
                        .map_err(|e| format_sqlite_error(&e))?;
                    }
                }
            }
        }
        ("note", "delete") => {
            let permanent = payload
                .get("permanent")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            if permanent {
                sqlx::query("DELETE FROM notes WHERE id = ?1")
                    .bind(entity_id)
                    .execute(&mut **tx)
                    .await
                    .map_err(|e| format_sqlite_error(&e))?;
                sqlx::query(
                    "INSERT INTO sync_tombstones (entity_type, entity_id, deleted_at_utc, expires_at_utc)
                     VALUES ('note', ?1, ?2, ?3)
                     ON CONFLICT(entity_type, entity_id) DO UPDATE SET
                       deleted_at_utc = excluded.deleted_at_utc,
                       expires_at_utc = excluded.expires_at_utc",
                )
                .bind(entity_id)
                .bind(&now_iso)
                .bind(&expires_at)
                .execute(&mut **tx)
                .await
                .map_err(|e| format_sqlite_error(&e))?;
            } else {
                let del_ts = payload
                    .get("deleted_at")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&now_iso);
                sqlx::query("UPDATE notes SET deleted_at = ?1, updated_at = ?2 WHERE id = ?3")
                    .bind(del_ts)
                    .bind(&now_iso)
                    .bind(entity_id)
                    .execute(&mut **tx)
                    .await
                    .map_err(|e| format_sqlite_error(&e))?;
            }
        }
        ("folder", "upsert") => {
            let name = payload
                .get("name")
                .and_then(|v| v.as_str())
                .map(|s| s.trim())
                .unwrap_or("Folder");
            let color = payload
                .get("color")
                .and_then(|v| v.as_str())
                .unwrap_or("#7886a5");
            let created_at = payload
                .get("created_at")
                .and_then(|v| v.as_str())
                .unwrap_or(fallback_ts);
            let updated_at = payload
                .get("updated_at")
                .and_then(|v| v.as_str())
                .unwrap_or(fallback_ts);

            sqlx::query(
                "INSERT INTO folders (id, name, color, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET
                   name = excluded.name,
                   color = excluded.color,
                   updated_at = excluded.updated_at",
            )
            .bind(entity_id)
            .bind(name)
            .bind(color)
            .bind(created_at)
            .bind(updated_at)
            .execute(&mut **tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
        }
        ("folder", "delete") => {
            sqlx::query("UPDATE notes SET folder_id = NULL, updated_at = ?1 WHERE folder_id = ?2")
                .bind(&now_iso)
                .bind(entity_id)
                .execute(&mut **tx)
                .await
                .map_err(|e| format_sqlite_error(&e))?;
            sqlx::query("DELETE FROM folders WHERE id = ?1")
                .bind(entity_id)
                .execute(&mut **tx)
                .await
                .map_err(|e| format_sqlite_error(&e))?;
            sqlx::query(
                "INSERT INTO sync_tombstones (entity_type, entity_id, deleted_at_utc, expires_at_utc)
                 VALUES ('folder', ?1, ?2, ?3)
                 ON CONFLICT(entity_type, entity_id) DO UPDATE SET
                   deleted_at_utc = excluded.deleted_at_utc,
                   expires_at_utc = excluded.expires_at_utc",
            )
            .bind(entity_id)
            .bind(&now_iso)
            .bind(&expires_at)
            .execute(&mut **tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
        }
        ("tag", "upsert") => {
            let name = payload
                .get("name")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_lowercase())
                .unwrap_or_else(|| "tag".to_string());
            let created_at = payload
                .get("created_at")
                .and_then(|v| v.as_str())
                .unwrap_or(fallback_ts);
            sqlx::query(
                "INSERT INTO tags (id, name, created_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name",
            )
            .bind(entity_id)
            .bind(&name)
            .bind(created_at)
            .execute(&mut **tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
        }
        ("tag", "delete") => {
            sqlx::query("DELETE FROM tags WHERE id = ?1")
                .bind(entity_id)
                .execute(&mut **tx)
                .await
                .map_err(|e| format_sqlite_error(&e))?;
            sqlx::query(
                "INSERT INTO sync_tombstones (entity_type, entity_id, deleted_at_utc, expires_at_utc)
                 VALUES ('tag', ?1, ?2, ?3)
                 ON CONFLICT(entity_type, entity_id) DO UPDATE SET
                   deleted_at_utc = excluded.deleted_at_utc,
                   expires_at_utc = excluded.expires_at_utc",
            )
            .bind(entity_id)
            .bind(&now_iso)
            .bind(&expires_at)
            .execute(&mut **tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
        }
        ("note_tag", "upsert") => {
            let note_id = payload
                .get("note_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "note_tag missing note_id".to_string())?;
            let tag_id = payload
                .get("tag_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "note_tag missing tag_id".to_string())?;
            sqlx::query("INSERT OR IGNORE INTO note_tags (note_id, tag_id) VALUES (?1, ?2)")
                .bind(note_id)
                .bind(tag_id)
                .execute(&mut **tx)
                .await
                .map_err(|e| format_sqlite_error(&e))?;
        }
        ("note_tag", "delete") => {
            let note_id = payload
                .get("note_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let tag_id = payload
                .get("tag_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            sqlx::query("DELETE FROM note_tags WHERE note_id = ?1 AND tag_id = ?2")
                .bind(note_id)
                .bind(tag_id)
                .execute(&mut **tx)
                .await
                .map_err(|e| format_sqlite_error(&e))?;
        }
        ("reminder", "upsert") => {
            let title = payload
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("Reminder");
            let description = payload
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let due_at_utc = payload
                .get("due_at_utc")
                .and_then(|v| v.as_str())
                .unwrap_or(fallback_ts);
            let timezone = payload
                .get("timezone")
                .and_then(|v| v.as_str())
                .unwrap_or("UTC");
            let priority = crate::reminders::normalize_priority(
                payload
                    .get("priority")
                    .and_then(|v| v.as_str())
                    .unwrap_or("normal"),
            )?;
            let recurrence = crate::reminders::normalize_recurrence(
                payload
                    .get("recurrence")
                    .and_then(|v| v.as_str())
                    .unwrap_or("never"),
            )?;
            let status = payload
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("pending");
            let created_at = payload
                .get("created_at")
                .and_then(|v| v.as_str())
                .unwrap_or(fallback_ts);
            let updated_at = payload
                .get("updated_at")
                .and_then(|v| v.as_str())
                .unwrap_or(fallback_ts);
            let completed_at = payload.get("completed_at").and_then(|v| v.as_str());
            let last_notified_at = payload.get("last_notified_at").and_then(|v| v.as_str());
            let snoozed_until_utc = payload.get("snoozed_until_utc").and_then(|v| v.as_str());

            sqlx::query(
                "INSERT INTO reminders (id, title, description, due_at_utc, timezone, priority, recurrence, status, created_at, updated_at, completed_at, last_notified_at, snoozed_until_utc)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT(id) DO UPDATE SET
                   title = excluded.title,
                   description = excluded.description,
                   due_at_utc = excluded.due_at_utc,
                   timezone = excluded.timezone,
                   priority = excluded.priority,
                   recurrence = excluded.recurrence,
                   status = excluded.status,
                   updated_at = excluded.updated_at,
                   completed_at = excluded.completed_at,
                   last_notified_at = excluded.last_notified_at,
                   snoozed_until_utc = excluded.snoozed_until_utc",
            )
            .bind(entity_id)
            .bind(title)
            .bind(description)
            .bind(due_at_utc)
            .bind(timezone)
            .bind(&priority)
            .bind(&recurrence)
            .bind(status)
            .bind(created_at)
            .bind(updated_at)
            .bind(completed_at)
            .bind(last_notified_at)
            .bind(snoozed_until_utc)
            .execute(&mut **tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
        }
        ("reminder", "delete") => {
            sqlx::query("DELETE FROM reminders WHERE id = ?1")
                .bind(entity_id)
                .execute(&mut **tx)
                .await
                .map_err(|e| format_sqlite_error(&e))?;
            sqlx::query(
                "INSERT INTO sync_tombstones (entity_type, entity_id, deleted_at_utc, expires_at_utc)
                 VALUES ('reminder', ?1, ?2, ?3)
                 ON CONFLICT(entity_type, entity_id) DO UPDATE SET
                   deleted_at_utc = excluded.deleted_at_utc,
                   expires_at_utc = excluded.expires_at_utc",
            )
            .bind(entity_id)
            .bind(&now_iso)
            .bind(&expires_at)
            .execute(&mut **tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
        }
        _ => {
            return Err(format!(
                "Unsupported domain operation: {entity_type}/{operation_type}"
            ));
        }
    }

    Ok(())
}

pub async fn apply_remote_operation_idempotent_in_pool(
    pool: &SqlitePool,
    op: &SyncOperation,
    local_snapshot: JsonValue,
    now_utc: DateTime<Utc>,
) -> Result<ApplyOutcome, String> {
    validate_sync_operation(op)?;

    let mut tx = pool.begin().await.map_err(|e| format_sqlite_error(&e))?;

    let already_applied: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sync_applied_ops WHERE operation_id = ?1")
            .bind(&op.operation_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
    if already_applied > 0 {
        return Ok(ApplyOutcome::DuplicateSkipped);
    }

    let now_iso = now_utc.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

    // Check missing dependency or folder-delete-vs-note-assign conflict before mutating
    if op.entity_type == "note" && op.operation_type == "upsert" {
        if let Some(fid) = op.payload.get("folder_id").and_then(|v| v.as_str()) {
            let folder_exists: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM folders WHERE id = ?1")
                    .bind(fid)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|e| format_sqlite_error(&e))?;
            if folder_exists == 0 {
                let folder_tombstoned: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM sync_tombstones WHERE entity_type = 'folder' AND entity_id = ?1",
                )
                .bind(fid)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| format_sqlite_error(&e))?;

                if folder_tombstoned > 0 {
                    let conflict_id = Uuid::new_v4().to_string();
                    let captured_local = capture_local_snapshot_in_tx(
                        &mut tx,
                        &op.entity_type,
                        &op.entity_id,
                        &local_snapshot,
                    )
                    .await?;
                    let local_rev: i64 = sqlx::query_scalar(
                        "SELECT COALESCE((SELECT entity_revision FROM sync_entities WHERE entity_type = ?1 AND entity_id = ?2), 0)",
                    )
                    .bind(&op.entity_type)
                    .bind(&op.entity_id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|e| format_sqlite_error(&e))?;
                    let local_json =
                        serde_json::to_string(&captured_local).map_err(|e| e.to_string())?;
                    let remote_json =
                        serde_json::to_string(&op.payload).map_err(|e| e.to_string())?;

                    sqlx::query(
                        "INSERT INTO sync_conflicts (id, entity_type, entity_id, conflict_kind, local_revision, remote_revision, local_snapshot_json, remote_snapshot_json, remote_operation_id, created_at_utc)
                         VALUES (?1, ?2, ?3, 'folder_delete_note_assign', ?4, ?5, ?6, ?7, ?8, ?9)",
                    )
                    .bind(&conflict_id)
                    .bind(&op.entity_type)
                    .bind(&op.entity_id)
                    .bind(local_rev)
                    .bind(op.entity_revision)
                    .bind(&local_json)
                    .bind(&remote_json)
                    .bind(&op.operation_id)
                    .bind(&now_iso)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| format_sqlite_error(&e))?;

                    sqlx::query(
                        "INSERT INTO sync_applied_ops (operation_id, origin_device_id, device_sequence, entity_type, entity_id, applied_at_utc)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    )
                    .bind(&op.operation_id)
                    .bind(&op.origin_device_id)
                    .bind(op.device_sequence)
                    .bind(&op.entity_type)
                    .bind(&op.entity_id)
                    .bind(&now_iso)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| format_sqlite_error(&e))?;

                    tx.commit().await.map_err(|e| format_sqlite_error(&e))?;
                    return Ok(ApplyOutcome::ConflictRecorded(conflict_id));
                }

                tx.rollback().await.map_err(|e| format_sqlite_error(&e))?;
                return Ok(ApplyOutcome::DeferredMissingDependency(format!(
                    "Missing folder dependency: {fid}"
                )));
            }
        }
    } else if op.entity_type == "note_tag" && op.operation_type == "upsert" {
        let note_id = op
            .payload
            .get("note_id")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let tag_id = op
            .payload
            .get("tag_id")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let note_exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM notes WHERE id = ?1")
            .bind(note_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
        let tag_exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tags WHERE id = ?1")
            .bind(tag_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
        if note_exists == 0 || tag_exists == 0 {
            tx.rollback().await.map_err(|e| format_sqlite_error(&e))?;
            return Ok(ApplyOutcome::DeferredMissingDependency(format!(
                "Missing note_tag dependency: note={note_id} tag={tag_id}"
            )));
        }
    }

    let local_entity = sqlx::query(
        "SELECT entity_revision, deleted_at_utc FROM sync_entities WHERE entity_type = ?1 AND entity_id = ?2",
    )
    .bind(&op.entity_type)
    .bind(&op.entity_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    if let Some(row) = local_entity {
        let local_rev: i64 = row
            .try_get("entity_revision")
            .map_err(|e| format_sqlite_error(&e))?;
        let local_deleted: Option<String> = row
            .try_get("deleted_at_utc")
            .map_err(|e| format_sqlite_error(&e))?;

        if local_rev > op.base_revision {
            let conflict_id = Uuid::new_v4().to_string();
            let conflict_kind = if op.operation_type == "delete" || local_deleted.is_some() {
                "delete_edit"
            } else {
                "edit_edit"
            };
            let captured_local = capture_local_snapshot_in_tx(
                &mut tx,
                &op.entity_type,
                &op.entity_id,
                &local_snapshot,
            )
            .await?;
            let local_json =
                serde_json::to_string(&captured_local).map_err(|e| e.to_string())?;
            let remote_json = serde_json::to_string(&op.payload).map_err(|e| e.to_string())?;

            sqlx::query(
                "INSERT INTO sync_conflicts (id, entity_type, entity_id, conflict_kind, local_revision, remote_revision, local_snapshot_json, remote_snapshot_json, remote_operation_id, created_at_utc)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )
            .bind(&conflict_id)
            .bind(&op.entity_type)
            .bind(&op.entity_id)
            .bind(conflict_kind)
            .bind(local_rev)
            .bind(op.entity_revision)
            .bind(&local_json)
            .bind(&remote_json)
            .bind(&op.operation_id)
            .bind(&now_iso)
            .execute(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;

            sqlx::query(
                "INSERT INTO sync_applied_ops (operation_id, origin_device_id, device_sequence, entity_type, entity_id, applied_at_utc)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .bind(&op.operation_id)
            .bind(&op.origin_device_id)
            .bind(op.device_sequence)
            .bind(&op.entity_type)
            .bind(&op.entity_id)
            .bind(&now_iso)
            .execute(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;

            tx.commit().await.map_err(|e| format_sqlite_error(&e))?;
            return Ok(ApplyOutcome::ConflictRecorded(conflict_id));
        }
    }

    // Apply domain mutation inside the same transaction (never enqueueing into sync_outbox)
    apply_domain_operation_in_tx(
        &mut tx,
        &op.entity_type,
        &op.entity_id,
        &op.operation_type,
        &op.payload,
        &op.created_at_utc,
        now_utc,
    )
    .await?;

    let sync_uuid = Uuid::new_v4().to_string();
    let deleted_at = if op.operation_type == "delete" {
        Some(now_iso.clone())
    } else {
        None
    };

    sqlx::query(
        "INSERT INTO sync_entities (entity_type, entity_id, sync_uuid, entity_revision, last_synced_revision, deleted_at_utc, updated_at_utc)
         VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6)
         ON CONFLICT(entity_type, entity_id) DO UPDATE SET
           entity_revision = excluded.entity_revision,
           last_synced_revision = excluded.last_synced_revision,
           deleted_at_utc = excluded.deleted_at_utc,
           updated_at_utc = excluded.updated_at_utc",
    )
    .bind(&op.entity_type)
    .bind(&op.entity_id)
    .bind(&sync_uuid)
    .bind(op.entity_revision)
    .bind(&deleted_at)
    .bind(&now_iso)
    .execute(&mut *tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    sqlx::query(
        "INSERT INTO sync_applied_ops (operation_id, origin_device_id, device_sequence, entity_type, entity_id, applied_at_utc)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )
    .bind(&op.operation_id)
    .bind(&op.origin_device_id)
    .bind(op.device_sequence)
    .bind(&op.entity_type)
    .bind(&op.entity_id)
    .bind(&now_iso)
    .execute(&mut *tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    tx.commit().await.map_err(|e| format_sqlite_error(&e))?;
    Ok(ApplyOutcome::Applied)
}

fn dependency_rank(op: &SyncOperation) -> u8 {
    match (op.entity_type.as_str(), op.operation_type.as_str()) {
        ("folder", "upsert") => 1,
        ("tag", "upsert") => 2,
        ("note", "upsert") => 3,
        ("note_tag", "upsert") => 4,
        ("reminder", "upsert") => 5,
        ("note_tag", "delete") => 6,
        ("note", "delete") => 7,
        ("tag", "delete") => 8,
        ("folder", "delete") => 9,
        ("reminder", "delete") => 10,
        _ => 99,
    }
}

pub async fn apply_remote_batch_in_pool(
    pool: &SqlitePool,
    mut ops: Vec<SyncOperation>,
    now_utc: DateTime<Utc>,
) -> Result<BatchApplyReport, String> {
    ops.sort_by(|a, b| {
        dependency_rank(a)
            .cmp(&dependency_rank(b))
            .then_with(|| a.device_sequence.cmp(&b.device_sequence))
    });

    let mut report = BatchApplyReport {
        applied: 0,
        duplicate_skipped: 0,
        conflicts: Vec::new(),
        deferred: Vec::new(),
        rejected: Vec::new(),
    };

    let mut pending = ops;
    loop {
        if pending.is_empty() {
            break;
        }
        let mut next_pending = Vec::new();
        let mut progressed = false;

        for op in pending {
            match apply_remote_operation_idempotent_in_pool(pool, &op, JsonValue::Null, now_utc)
                .await
            {
                Ok(ApplyOutcome::Applied) => {
                    report.applied += 1;
                    progressed = true;
                }
                Ok(ApplyOutcome::DuplicateSkipped) => {
                    report.duplicate_skipped += 1;
                    progressed = true;
                }
                Ok(ApplyOutcome::ConflictRecorded(cid)) => {
                    report.conflicts.push(cid);
                    progressed = true;
                }
                Ok(ApplyOutcome::DeferredMissingDependency(_reason)) => {
                    next_pending.push(op);
                }
                Err(err) => {
                    report.rejected.push((op.operation_id.clone(), err));
                }
            }
        }

        pending = next_pending;
        if !progressed {
            for op in pending {
                report.deferred.push(op.operation_id);
            }
            break;
        }
    }

    Ok(report)
}

pub async fn list_sync_conflicts_in_pool(
    pool: &SqlitePool,
    include_resolved: bool,
) -> Result<Vec<SyncConflictRecord>, String> {
    let sql = if include_resolved {
        "SELECT id, entity_type, entity_id, conflict_kind, local_revision, remote_revision, local_snapshot_json, remote_snapshot_json, remote_operation_id, created_at_utc, resolved_at_utc, resolution
         FROM sync_conflicts ORDER BY created_at_utc DESC"
    } else {
        "SELECT id, entity_type, entity_id, conflict_kind, local_revision, remote_revision, local_snapshot_json, remote_snapshot_json, remote_operation_id, created_at_utc, resolved_at_utc, resolution
         FROM sync_conflicts WHERE resolved_at_utc IS NULL ORDER BY created_at_utc DESC"
    };

    let rows = sqlx::query(sql)
        .fetch_all(pool)
        .await
        .map_err(|e| format_sqlite_error(&e))?;

    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        out.push(SyncConflictRecord {
            id: r.try_get("id").map_err(|e| format_sqlite_error(&e))?,
            entity_type: r
                .try_get("entity_type")
                .map_err(|e| format_sqlite_error(&e))?,
            entity_id: r
                .try_get("entity_id")
                .map_err(|e| format_sqlite_error(&e))?,
            conflict_kind: r
                .try_get("conflict_kind")
                .map_err(|e| format_sqlite_error(&e))?,
            local_revision: r
                .try_get("local_revision")
                .map_err(|e| format_sqlite_error(&e))?,
            remote_revision: r
                .try_get("remote_revision")
                .map_err(|e| format_sqlite_error(&e))?,
            local_snapshot_json: r
                .try_get("local_snapshot_json")
                .map_err(|e| format_sqlite_error(&e))?,
            remote_snapshot_json: r
                .try_get("remote_snapshot_json")
                .map_err(|e| format_sqlite_error(&e))?,
            remote_operation_id: r
                .try_get("remote_operation_id")
                .map_err(|e| format_sqlite_error(&e))?,
            created_at_utc: r
                .try_get("created_at_utc")
                .map_err(|e| format_sqlite_error(&e))?,
            resolved_at_utc: r
                .try_get("resolved_at_utc")
                .map_err(|e| format_sqlite_error(&e))?,
            resolution: r
                .try_get("resolution")
                .map_err(|e| format_sqlite_error(&e))?,
        });
    }
    Ok(out)
}

pub async fn resolve_conflict_in_pool(
    pool: &SqlitePool,
    conflict_id: &str,
    choice: ResolutionChoice,
    now_utc: DateTime<Utc>,
) -> Result<Option<String>, String> {
    let mut tx = pool.begin().await.map_err(|e| format_sqlite_error(&e))?;
    let now_iso = now_utc.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

    let row = sqlx::query(
        "SELECT id, entity_type, entity_id, conflict_kind, local_revision, remote_revision, local_snapshot_json, remote_snapshot_json, resolved_at_utc
         FROM sync_conflicts WHERE id = ?1",
    )
    .bind(conflict_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?
    .ok_or_else(|| format!("Conflict not found: {conflict_id}"))?;

    let resolved_at: Option<String> = row
        .try_get("resolved_at_utc")
        .map_err(|e| format_sqlite_error(&e))?;
    if resolved_at.is_some() {
        return Err(format!("Conflict already resolved: {conflict_id}"));
    }

    let entity_type: String = row
        .try_get("entity_type")
        .map_err(|e| format_sqlite_error(&e))?;
    let entity_id: String = row
        .try_get("entity_id")
        .map_err(|e| format_sqlite_error(&e))?;
    let conflict_kind: String = row
        .try_get("conflict_kind")
        .map_err(|e| format_sqlite_error(&e))?;
    let local_rev: i64 = row
        .try_get("local_revision")
        .map_err(|e| format_sqlite_error(&e))?;
    let remote_rev: i64 = row
        .try_get("remote_revision")
        .map_err(|e| format_sqlite_error(&e))?;
    let remote_snapshot_json: String = row
        .try_get("remote_snapshot_json")
        .map_err(|e| format_sqlite_error(&e))?;

    let next_rev = local_rev.max(remote_rev) + 1;
    let mut created_duplicate_id: Option<String> = None;

    match choice {
        ResolutionChoice::Defer => {
            sqlx::query("UPDATE sync_conflicts SET resolution = 'deferred' WHERE id = ?1")
                .bind(conflict_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| format_sqlite_error(&e))?;
            tx.commit().await.map_err(|e| format_sqlite_error(&e))?;
            return Ok(None);
        }
        ResolutionChoice::KeepLocal => {
            let local_snap =
                capture_local_snapshot_in_tx(&mut tx, &entity_type, &entity_id, &JsonValue::Null)
                    .await?;
            let is_deleted = local_snap.is_null();
            let op_type = if is_deleted { "delete" } else { "upsert" };
            let payload = if is_deleted {
                serde_json::json!({ "permanent": true })
            } else {
                local_snap
            };
            let deleted_at = if is_deleted {
                Some(now_iso.clone())
            } else {
                None
            };

            let base_before_enqueue = local_rev.max(remote_rev);
            let sync_uuid = Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO sync_entities (entity_type, entity_id, sync_uuid, entity_revision, last_synced_revision, deleted_at_utc, updated_at_utc)
                 VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6)
                 ON CONFLICT(entity_type, entity_id) DO UPDATE SET
                   entity_revision = excluded.entity_revision,
                   deleted_at_utc = excluded.deleted_at_utc,
                   updated_at_utc = excluded.updated_at_utc",
            )
            .bind(&entity_type)
            .bind(&entity_id)
            .bind(&sync_uuid)
            .bind(base_before_enqueue)
            .bind(&deleted_at)
            .bind(&now_iso)
            .execute(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;

            enqueue_operation_in_tx(
                &mut tx,
                &entity_type,
                &entity_id,
                op_type,
                payload,
                now_utc,
            )
            .await?;

            sqlx::query(
                "UPDATE sync_conflicts SET resolved_at_utc = ?1, resolution = 'keep_local' WHERE id = ?2",
            )
            .bind(&now_iso)
            .bind(conflict_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
        }
        ResolutionChoice::KeepRemote => {
            let remote_payload: JsonValue =
                serde_json::from_str(&remote_snapshot_json).map_err(|e| e.to_string())?;
            let is_remote_delete = conflict_kind == "delete_edit"
                && (remote_payload.get("permanent").and_then(|v| v.as_bool()) == Some(true)
                    || remote_payload.as_object().map(|m| m.is_empty()).unwrap_or(false));
            let op_type = if is_remote_delete { "delete" } else { "upsert" };

            let mut applied_payload = remote_payload.clone();
            if conflict_kind == "folder_delete_note_assign" {
                if let Some(obj) = applied_payload.as_object_mut() {
                    obj.insert("folder_id".into(), JsonValue::Null);
                }
            }

            apply_domain_operation_in_tx(
                &mut tx,
                &entity_type,
                &entity_id,
                op_type,
                &applied_payload,
                &now_iso,
                now_utc,
            )
            .await?;

            let deleted_at = if is_remote_delete {
                Some(now_iso.clone())
            } else {
                None
            };
            let sync_uuid = Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO sync_entities (entity_type, entity_id, sync_uuid, entity_revision, last_synced_revision, deleted_at_utc, updated_at_utc)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(entity_type, entity_id) DO UPDATE SET
                   entity_revision = excluded.entity_revision,
                   last_synced_revision = excluded.last_synced_revision,
                   deleted_at_utc = excluded.deleted_at_utc,
                   updated_at_utc = excluded.updated_at_utc",
            )
            .bind(&entity_type)
            .bind(&entity_id)
            .bind(&sync_uuid)
            .bind(next_rev)
            .bind(remote_rev)
            .bind(&deleted_at)
            .bind(&now_iso)
            .execute(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;

            sqlx::query(
                "UPDATE sync_conflicts SET resolved_at_utc = ?1, resolution = 'keep_remote' WHERE id = ?2",
            )
            .bind(&now_iso)
            .bind(conflict_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
        }
        ResolutionChoice::KeepBoth => {
            if !matches!(entity_type.as_str(), "note" | "reminder") {
                return Err(format!(
                    "KeepBoth is not permitted for entity_type '{entity_type}'"
                ));
            }
            let remote_payload: JsonValue =
                serde_json::from_str(&remote_snapshot_json).map_err(|e| e.to_string())?;
            if remote_payload.as_object().map(|m| m.is_empty()).unwrap_or(true) {
                return Err("Cannot KeepBoth when remote snapshot is empty/deleted".into());
            }

            let new_id = Uuid::new_v4().to_string();
            let mut dup_payload = remote_payload.clone();
            if let Some(obj) = dup_payload.as_object_mut() {
                obj.insert("id".into(), JsonValue::String(new_id.clone()));
                if conflict_kind == "folder_delete_note_assign" {
                    obj.insert("folder_id".into(), JsonValue::Null);
                }
            }

            apply_domain_operation_in_tx(
                &mut tx,
                &entity_type,
                &new_id,
                "upsert",
                &dup_payload,
                &now_iso,
                now_utc,
            )
            .await?;

            enqueue_operation_in_tx(
                &mut tx,
                &entity_type,
                &new_id,
                "upsert",
                dup_payload,
                now_utc,
            )
            .await?;

            // Bump original local entity revision so replay/convergence stays clean
            let local_snap =
                capture_local_snapshot_in_tx(&mut tx, &entity_type, &entity_id, &JsonValue::Null)
                    .await?;
            if !local_snap.is_null() {
                let base_before_enqueue = local_rev.max(remote_rev);
                sqlx::query(
                    "UPDATE sync_entities SET entity_revision = ?1, updated_at_utc = ?2 WHERE entity_type = ?3 AND entity_id = ?4",
                )
                .bind(base_before_enqueue)
                .bind(&now_iso)
                .bind(&entity_type)
                .bind(&entity_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| format_sqlite_error(&e))?;

                enqueue_operation_in_tx(
                    &mut tx,
                    &entity_type,
                    &entity_id,
                    "upsert",
                    local_snap,
                    now_utc,
                )
                .await?;
            }

            sqlx::query(
                "UPDATE sync_conflicts SET resolved_at_utc = ?1, resolution = 'keep_both' WHERE id = ?2",
            )
            .bind(&now_iso)
            .bind(conflict_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;

            created_duplicate_id = Some(new_id);
        }
    }

    tx.commit().await.map_err(|e| format_sqlite_error(&e))?;
    Ok(created_duplicate_id)
}

#[tauri::command]
pub async fn list_sync_conflicts<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    include_resolved: Option<bool>,
) -> Result<Vec<SyncConflictRecord>, String> {
    let db_path = resolve_db_path(&app)?;
    let pool = open_sqlite_pool(&db_path).await?;
    let res = list_sync_conflicts_in_pool(&pool, include_resolved.unwrap_or(false)).await;
    pool.close().await;
    res
}

#[tauri::command]
pub async fn resolve_sync_conflict<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    conflict_id: String,
    choice: ResolutionChoice,
) -> Result<Option<String>, String> {
    let db_path = resolve_db_path(&app)?;
    let pool = open_sqlite_pool(&db_path).await?;
    let res = resolve_conflict_in_pool(&pool, &conflict_id, choice, Utc::now()).await;
    pool.close().await;
    res
}

#[tauri::command]
pub async fn apply_remote_sync_batch<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    ops: Vec<SyncOperation>,
) -> Result<BatchApplyReport, String> {
    let db_path = resolve_db_path(&app)?;
    let pool = open_sqlite_pool(&db_path).await?;
    let res = apply_remote_batch_in_pool(&pool, ops, Utc::now()).await;
    pool.close().await;
    res
}

#[tauri::command]
pub async fn run_sync_migration_v3<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
) -> Result<i64, String> {
    let db_path = resolve_db_path(&app)?;
    let pool = open_sqlite_pool(&db_path).await?;
    let res = migrate_to_v3_in_pool(&pool).await;
    pool.close().await;
    res
}

#[tauri::command]
pub async fn get_sync_outbox_stats<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
) -> Result<(i64, i64), String> {
    let db_path = resolve_db_path(&app)?;
    let pool = open_sqlite_pool(&db_path).await?;
    let pending: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sync_outbox WHERE status IN ('pending', 'retry')",
    )
    .fetch_one(&pool)
    .await
    .unwrap_or(0);
    let conflicts: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sync_conflicts WHERE resolved_at_utc IS NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap_or(0);
    pool.close().await;
    Ok((pending, conflicts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reminders::{ensure_reminder_schema, save_reminder_in_pool, ReminderInput};
    use crate::{save_note_in_pool, AtomicNoteInput};
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    async fn setup_v2_db(name: &str) -> (SqlitePool, PathBuf, PathBuf) {
        let mut dir = std::env::temp_dir();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        dir.push(format!("memodesk_sync_{name}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("memodesk.db");
        let pool = open_sqlite_pool(&db_path).await.unwrap();

        for stmt in [
            "CREATE TABLE IF NOT EXISTS folders (id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, color TEXT NOT NULL DEFAULT '#7886a5', created_at TEXT NOT NULL, updated_at TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS notes (id TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT '', content TEXT NOT NULL DEFAULT '', folder_id TEXT REFERENCES folders(id) ON DELETE SET NULL, is_pinned INTEGER NOT NULL DEFAULT 0, is_archived INTEGER NOT NULL DEFAULT 0, deleted_at TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS tags (id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, created_at TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS note_tags (note_id TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE, tag_id TEXT NOT NULL REFERENCES tags(id) ON DELETE CASCADE, PRIMARY KEY(note_id, tag_id))",
        ] {
            sqlx::query(stmt).execute(&pool).await.unwrap();
        }
        ensure_reminder_schema(&pool).await.unwrap();
        sqlx::query("PRAGMA user_version = 2").execute(&pool).await.unwrap();

        (pool, db_path, dir)
    }

    #[test]
    fn stage1_migration_preserves_records_and_enforces_uuid_uniqueness() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("mig_preserve").await;

            sqlx::query("INSERT INTO folders (id, name, color, created_at, updated_at) VALUES ('f1', 'Work', '#7886a5', '2026-11-26T00:00:00Z', '2026-11-26T00:00:00Z')")
                .execute(&pool).await.unwrap();
            sqlx::query("INSERT INTO notes (id, title, content, folder_id, created_at, updated_at) VALUES ('n1', 'Existing Note', '<p>Keep</p>', 'f1', '2026-11-26T00:00:00Z', '2026-11-26T00:00:00Z')")
                .execute(&pool).await.unwrap();
            sqlx::query("INSERT INTO tags (id, name, created_at) VALUES ('t1', 'alpha', '2026-11-26T00:00:00Z')")
                .execute(&pool).await.unwrap();
            sqlx::query("INSERT INTO note_tags (note_id, tag_id) VALUES ('n1', 't1')")
                .execute(&pool).await.unwrap();
            save_reminder_in_pool(
                &pool,
                ReminderInput {
                    id: "r1".into(),
                    title: "Existing Reminder".into(),
                    description: "".into(),
                    due_at_utc: "2026-12-01T10:00:00.000Z".into(),
                    timezone: "UTC".into(),
                    priority: "normal".into(),
                    recurrence: "never".into(),
                },
                Utc::now(),
            ).await.unwrap();

            // 1. v2-to-v3 migration
            let ver = migrate_to_v3_in_pool(&pool).await.unwrap();
            assert_eq!(ver, 3);
            let db_ver: i64 = sqlx::query_scalar("PRAGMA user_version").fetch_one(&pool).await.unwrap();
            assert_eq!(db_ver, 3);

            // 2. Existing record preservation
            let note_title: String = sqlx::query_scalar("SELECT title FROM notes WHERE id = 'n1'").fetch_one(&pool).await.unwrap();
            assert_eq!(note_title, "Existing Note");
            let rem_title: String = sqlx::query_scalar("SELECT title FROM reminders WHERE id = 'r1'").fetch_one(&pool).await.unwrap();
            assert_eq!(rem_title, "Existing Reminder");

            // 3. UUID uniqueness across backfilled sync_entities
            let total_entities: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_entities").fetch_one(&pool).await.unwrap();
            let distinct_uuids: i64 = sqlx::query_scalar("SELECT COUNT(DISTINCT sync_uuid) FROM sync_entities").fetch_one(&pool).await.unwrap();
            assert_eq!(total_entities, 5);
            assert_eq!(distinct_uuids, 5);

            let dup_uuid: String = sqlx::query_scalar("SELECT sync_uuid FROM sync_entities LIMIT 1").fetch_one(&pool).await.unwrap();
            let dup_err = sqlx::query("INSERT INTO sync_entities (entity_type, entity_id, sync_uuid, updated_at_utc) VALUES ('note', 'n_dup', ?1, '2026-11-26T00:00:00Z')")
                .bind(&dup_uuid)
                .execute(&pool)
                .await
                .unwrap_err();
            assert!(dup_err.to_string().to_lowercase().contains("unique"));

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage1_outbox_persistence_retry_ack_dedup_and_fk_integrity() {
        tauri::async_runtime::block_on(async {
            let (pool, db_path, dir) = setup_v2_db("outbox_ops").await;
            migrate_to_v3_in_pool(&pool).await.unwrap();

            // 4. Operation creation (note + reminder)
            save_note_in_pool(
                &pool,
                AtomicNoteInput {
                    id: "n_sync".into(),
                    title: "Sync Note".into(),
                    content: "<p>Body</p>".into(),
                    folder_id: None,
                    is_pinned: 0,
                    is_archived: 0,
                    deleted_at: None,
                    created_at: "2026-11-26T01:00:00.000Z".into(),
                    updated_at: "2026-11-26T01:00:01.000Z".into(),
                    tags: vec!["sync".into()],
                },
            ).await.unwrap();

            save_reminder_in_pool(
                &pool,
                ReminderInput {
                    id: "r_sync".into(),
                    title: "Sync Rem".into(),
                    description: "".into(),
                    due_at_utc: "2026-12-02T09:00:00.000Z".into(),
                    timezone: "UTC".into(),
                    priority: "high".into(),
                    recurrence: "daily".into(),
                },
                Utc::now(),
            ).await.unwrap();

            // 6. Outbox persistence after restart (close and reopen pool)
            pool.close().await;
            let pool2 = open_sqlite_pool(&db_path).await.unwrap();
            let pending = get_pending_outbox_in_pool(&pool2, 20).await.unwrap();
            assert_eq!(pending.len(), 2);
            assert_eq!(pending[0].entity_type, "note");
            assert_eq!(pending[0].device_sequence, 1);
            assert_eq!(pending[1].entity_type, "reminder");
            assert_eq!(pending[1].device_sequence, 2);

            // 7. Failed operation retry + ack
            mark_outbox_retry_in_pool(&pool2, &pending[0].operation_id, "network timeout", "2026-11-26T02:00:00Z").await.unwrap();
            let retry_count: i64 = sqlx::query_scalar("SELECT retry_count FROM sync_outbox WHERE operation_id = ?1")
                .bind(&pending[0].operation_id)
                .fetch_one(&pool2).await.unwrap();
            assert_eq!(retry_count, 1);
            ack_outbox_operation_in_pool(&pool2, &pending[0].operation_id).await.unwrap();
            let synced_rev: i64 = sqlx::query_scalar("SELECT last_synced_revision FROM sync_entities WHERE entity_type = 'note' AND entity_id = 'n_sync'")
                .fetch_one(&pool2).await.unwrap();
            assert_eq!(synced_rev, 1);

            // 5 & 8. Operation deduplication, applied tracking, and conflict recording
            let remote_op = SyncOperation {
                operation_id: "remote-op-1".into(),
                workspace_id: pending[0].workspace_id.clone(),
                entity_type: "note".into(),
                entity_id: "n_remote".into(),
                operation_type: "upsert".into(),
                origin_device_id: "other-device".into(),
                device_sequence: 1,
                base_revision: 0,
                entity_revision: 1,
                created_at_utc: "2026-11-26T01:10:00.000Z".into(),
                schema_version: 1,
                payload: serde_json::json!({"title": "From Cloud"}),
            };
            assert_eq!(
                apply_remote_operation_idempotent_in_pool(&pool2, &remote_op, serde_json::json!({}), Utc::now()).await.unwrap(),
                ApplyOutcome::Applied
            );
            assert_eq!(
                apply_remote_operation_idempotent_in_pool(&pool2, &remote_op, serde_json::json!({}), Utc::now()).await.unwrap(),
                ApplyOutcome::DuplicateSkipped
            );

            // Concurrent conflict on n_sync (local rev=1, remote base_revision=0)
            let conflict_op = SyncOperation {
                operation_id: "remote-op-conflict".into(),
                workspace_id: pending[0].workspace_id.clone(),
                entity_type: "note".into(),
                entity_id: "n_sync".into(),
                operation_type: "upsert".into(),
                origin_device_id: "other-device".into(),
                device_sequence: 2,
                base_revision: 0,
                entity_revision: 1,
                created_at_utc: "2026-11-26T01:11:00.000Z".into(),
                schema_version: 1,
                payload: serde_json::json!({"title": "Concurrent Remote"}),
            };
            match apply_remote_operation_idempotent_in_pool(&pool2, &conflict_op, serde_json::json!({"title": "Sync Note"}), Utc::now()).await.unwrap() {
                ApplyOutcome::ConflictRecorded(_) => {}
                other => panic!("Expected ConflictRecorded, got {other:?}"),
            }

            // 9. Foreign-key integrity
            let fk_err = sqlx::query(
                "INSERT INTO sync_outbox (operation_id, workspace_id, entity_type, entity_id, operation_type, origin_device_id, device_sequence, base_revision, entity_revision, payload_json, created_at_utc)
                 VALUES ('bad-op', 'non-existent-ws', 'note', 'n1', 'upsert', 'dev', 99, 0, 1, '{}', '2026-11-26T00:00:00Z')",
            ).execute(&pool2).await.unwrap_err();
            assert!(fk_err.to_string().to_lowercase().contains("foreign key"));

            pool2.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage1_migration_rollback_on_failure_leaves_v2_intact() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("mig_rollback").await;

            // Pre-create sync_workspace with a trigger that aborts insert to simulate mid-migration failure
            sqlx::query("CREATE TABLE sync_workspace (workspace_id TEXT PRIMARY KEY, local_device_id TEXT NOT NULL, last_device_sequence INTEGER NOT NULL DEFAULT 0, auto_sync_enabled INTEGER NOT NULL DEFAULT 0, schema_version INTEGER NOT NULL DEFAULT 3, created_at_utc TEXT NOT NULL, updated_at_utc TEXT NOT NULL)")
                .execute(&pool).await.unwrap();
            sqlx::query("CREATE TRIGGER abort_ws_insert BEFORE INSERT ON sync_workspace BEGIN SELECT RAISE(ABORT, 'simulated migration failure'); END;")
                .execute(&pool).await.unwrap();

            let err = migrate_to_v3_in_pool(&pool).await.unwrap_err();
            assert!(err.contains("simulated migration failure"));

            let ver: i64 = sqlx::query_scalar("PRAGMA user_version").fetch_one(&pool).await.unwrap();
            assert_eq!(ver, 2);

            let outbox_exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='sync_outbox'")
                .fetch_one(&pool).await.unwrap();
            assert_eq!(outbox_exists, 0);

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage1_1_folder_create_delete_and_note_detach_atomicity() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("s11_folders").await;
            migrate_to_v3_in_pool(&pool).await.unwrap();

            // 1. Folder creation and outbox atomicity
            let folder = crate::create_folder_in_pool(
                &pool,
                "f_work".into(),
                "  Work  ".into(),
                "#7886a5".into(),
                "2026-11-26T03:00:00.000Z".into(),
            )
            .await
            .unwrap();
            assert_eq!(folder.name, "Work");

            // Assign a note to the folder
            save_note_in_pool(
                &pool,
                AtomicNoteInput {
                    id: "n_in_folder".into(),
                    title: "Folder Note".into(),
                    content: "<p>Inside folder</p>".into(),
                    folder_id: Some("f_work".into()),
                    is_pinned: 0,
                    is_archived: 0,
                    deleted_at: None,
                    created_at: "2026-11-26T03:00:01.000Z".into(),
                    updated_at: "2026-11-26T03:00:01.000Z".into(),
                    tags: vec!["tag1".into()],
                },
            )
            .await
            .unwrap();

            // 2. Folder deletion, outbox atomicity, and safe note detachment
            crate::delete_folder_in_pool(&pool, "f_work").await.unwrap();

            let note_folder: Option<String> =
                sqlx::query_scalar("SELECT folder_id FROM notes WHERE id = 'n_in_folder'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(note_folder, None);

            let outbox = get_pending_outbox_in_pool(&pool, 10).await.unwrap();
            assert_eq!(outbox.len(), 3);
            assert_eq!(outbox[0].entity_type, "folder");
            assert_eq!(outbox[0].operation_type, "upsert");
            assert_eq!(outbox[2].entity_type, "folder");
            assert_eq!(outbox[2].entity_id, "f_work");
            assert_eq!(outbox[2].operation_type, "delete");

            let tomb_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sync_tombstones WHERE entity_type = 'folder' AND entity_id = 'f_work'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(tomb_count, 1);

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage1_1_trash_restore_and_permanent_delete_semantics() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("s11_trash_perm").await;
            migrate_to_v3_in_pool(&pool).await.unwrap();

            // Create note with tag
            save_note_in_pool(
                &pool,
                AtomicNoteInput {
                    id: "n_life".into(),
                    title: "Lifecycle Note".into(),
                    content: "<p>Body</p>".into(),
                    folder_id: None,
                    is_pinned: 0,
                    is_archived: 0,
                    deleted_at: None,
                    created_at: "2026-11-26T03:00:00.000Z".into(),
                    updated_at: "2026-11-26T03:00:00.000Z".into(),
                    tags: vec!["important".into()],
                },
            )
            .await
            .unwrap();

            let stable_uuid: String = sqlx::query_scalar(
                "SELECT sync_uuid FROM sync_entities WHERE entity_type = 'note' AND entity_id = 'n_life'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();

            // 4. Trash operation uses 'upsert' and creates NO tombstone
            save_note_in_pool(
                &pool,
                AtomicNoteInput {
                    id: "n_life".into(),
                    title: "Lifecycle Note".into(),
                    content: "<p>Body</p>".into(),
                    folder_id: None,
                    is_pinned: 0,
                    is_archived: 0,
                    deleted_at: Some("2026-11-26T03:01:00.000Z".into()),
                    created_at: "2026-11-26T03:00:00.000Z".into(),
                    updated_at: "2026-11-26T03:01:00.000Z".into(),
                    tags: vec!["important".into()],
                },
            )
            .await
            .unwrap();

            let tomb_after_trash: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_tombstones")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(tomb_after_trash, 0);

            // 5. Restore operation uses 'upsert' with deleted_at = null
            save_note_in_pool(
                &pool,
                AtomicNoteInput {
                    id: "n_life".into(),
                    title: "Lifecycle Note".into(),
                    content: "<p>Body</p>".into(),
                    folder_id: None,
                    is_pinned: 0,
                    is_archived: 0,
                    deleted_at: None,
                    created_at: "2026-11-26T03:00:00.000Z".into(),
                    updated_at: "2026-11-26T03:02:00.000Z".into(),
                    tags: vec!["important".into()],
                },
            )
            .await
            .unwrap();

            // 3 & 6. Permanent deletion uses 'delete', cascades note_tags, and preserves sync_uuid in tombstone
            crate::delete_note_permanently_in_pool(&pool, "n_life").await.unwrap();

            let note_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM notes WHERE id = 'n_life'")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(note_count, 0);

            let nt_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM note_tags WHERE note_id = 'n_life'")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(nt_count, 0);

            let tomb_uuid: String = sqlx::query_scalar(
                "SELECT sync_uuid FROM sync_tombstones WHERE entity_type = 'note' AND entity_id = 'n_life'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(tomb_uuid, stable_uuid);

            let outbox = get_pending_outbox_in_pool(&pool, 10).await.unwrap();
            assert_eq!(outbox.len(), 4);
            assert_eq!(outbox[1].operation_type, "upsert"); // Trash
            assert_eq!(outbox[1].payload["deleted_at"], "2026-11-26T03:01:00.000Z");
            assert_eq!(outbox[2].operation_type, "upsert"); // Restore
            assert!(outbox[2].payload["deleted_at"].is_null());
            assert_eq!(outbox[3].operation_type, "delete"); // Permanent delete
            assert_eq!(outbox[3].entity_revision, 4);

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage1_1_failed_transaction_rolls_back_domain_and_sync_outbox() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("s11_rollback").await;
            migrate_to_v3_in_pool(&pool).await.unwrap();

            // Abort sync_outbox insert to verify domain folder insert also rolls back
            sqlx::query(
                "CREATE TRIGGER abort_outbox_insert BEFORE INSERT ON sync_outbox
                 BEGIN
                   SELECT RAISE(ABORT, 'simulated outbox failure');
                 END;",
            )
            .execute(&pool)
            .await
            .unwrap();

            let err = crate::create_folder_in_pool(
                &pool,
                "f_fail".into(),
                "FailFolder".into(),
                "#7886a5".into(),
                "2026-11-26T03:00:00.000Z".into(),
            )
            .await
            .unwrap_err();
            assert!(err.contains("simulated outbox failure"));

            let folder_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM folders WHERE id = 'f_fail'")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(folder_count, 0);

            let outbox_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_outbox")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(outbox_count, 0);

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    fn make_remote_op(
        op_id: &str,
        workspace_id: &str,
        entity_type: &str,
        entity_id: &str,
        operation_type: &str,
        seq: i64,
        base_rev: i64,
        entity_rev: i64,
        payload: JsonValue,
    ) -> SyncOperation {
        SyncOperation {
            operation_id: op_id.into(),
            workspace_id: workspace_id.into(),
            entity_type: entity_type.into(),
            entity_id: entity_id.into(),
            operation_type: operation_type.into(),
            origin_device_id: "remote-device-b".into(),
            device_sequence: seq,
            base_revision: base_rev,
            entity_revision: entity_rev,
            created_at_utc: "2026-11-26T04:00:00.000Z".into(),
            schema_version: SYNC_ENVELOPE_SCHEMA_VERSION,
            payload,
        }
    }

    #[test]
    fn stage2_01_remote_note_create_and_update() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("s2_01_note").await;
            migrate_to_v3_in_pool(&pool).await.unwrap();
            let ws_id: String =
                sqlx::query_scalar("SELECT workspace_id FROM sync_workspace LIMIT 1")
                    .fetch_one(&pool)
                    .await
                    .unwrap();

            let op1 = make_remote_op(
                "op-n-1",
                &ws_id,
                "note",
                "n_cloud_1",
                "upsert",
                1,
                0,
                1,
                serde_json::json!({"title": "Cloud Title 1", "content": "Body 1", "tags": ["work"]}),
            );
            assert_eq!(
                apply_remote_operation_idempotent_in_pool(&pool, &op1, JsonValue::Null, Utc::now())
                    .await
                    .unwrap(),
                ApplyOutcome::Applied
            );

            let op2 = make_remote_op(
                "op-n-2",
                &ws_id,
                "note",
                "n_cloud_1",
                "upsert",
                2,
                1,
                2,
                serde_json::json!({"title": "Cloud Title 2", "content": "Body 2", "tags": ["work", "urgent"]}),
            );
            assert_eq!(
                apply_remote_operation_idempotent_in_pool(&pool, &op2, JsonValue::Null, Utc::now())
                    .await
                    .unwrap(),
                ApplyOutcome::Applied
            );

            let (title, content): (String, String) =
                sqlx::query_as("SELECT title, content FROM notes WHERE id = 'n_cloud_1'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(title, "Cloud Title 2");
            assert_eq!(content, "Body 2");

            let tag_cnt: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM note_tags WHERE note_id = 'n_cloud_1'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(tag_cnt, 2);

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage2_02_remote_folder_and_tag_apply() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("s2_02_folder_tag").await;
            migrate_to_v3_in_pool(&pool).await.unwrap();
            let ws_id: String =
                sqlx::query_scalar("SELECT workspace_id FROM sync_workspace LIMIT 1")
                    .fetch_one(&pool)
                    .await
                    .unwrap();

            let f_op = make_remote_op(
                "op-f-1",
                &ws_id,
                "folder",
                "f_cloud",
                "upsert",
                1,
                0,
                1,
                serde_json::json!({"name": "CloudProjects", "color": "#ff8800"}),
            );
            let t_op = make_remote_op(
                "op-t-1",
                &ws_id,
                "tag",
                "t_cloud",
                "upsert",
                2,
                0,
                1,
                serde_json::json!({"name": "SyncedTag"}),
            );

            assert_eq!(
                apply_remote_operation_idempotent_in_pool(&pool, &f_op, JsonValue::Null, Utc::now())
                    .await
                    .unwrap(),
                ApplyOutcome::Applied
            );
            assert_eq!(
                apply_remote_operation_idempotent_in_pool(&pool, &t_op, JsonValue::Null, Utc::now())
                    .await
                    .unwrap(),
                ApplyOutcome::Applied
            );

            let fname: String =
                sqlx::query_scalar("SELECT name FROM folders WHERE id = 'f_cloud'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            let tname: String = sqlx::query_scalar("SELECT name FROM tags WHERE id = 't_cloud'")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(fname, "CloudProjects");
            assert_eq!(tname, "syncedtag");

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage2_03_remote_reminder_apply_preserves_local_occurrences() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("s2_03_rem").await;
            migrate_to_v3_in_pool(&pool).await.unwrap();
            let ws_id: String =
                sqlx::query_scalar("SELECT workspace_id FROM sync_workspace LIMIT 1")
                    .fetch_one(&pool)
                    .await
                    .unwrap();

            let r_op = make_remote_op(
                "op-r-1",
                &ws_id,
                "reminder",
                "r_cloud",
                "upsert",
                1,
                0,
                1,
                serde_json::json!({
                    "title": "Standup",
                    "description": "Daily sync",
                    "due_at_utc": "2026-12-01T09:00:00.000Z",
                    "priority": "high",
                    "recurrence": "daily",
                    "status": "pending"
                }),
            );
            assert_eq!(
                apply_remote_operation_idempotent_in_pool(&pool, &r_op, JsonValue::Null, Utc::now())
                    .await
                    .unwrap(),
                ApplyOutcome::Applied
            );

            let (title, priority): (String, String) =
                sqlx::query_as("SELECT title, priority FROM reminders WHERE id = 'r_cloud'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(title, "Standup");
            assert_eq!(priority, "high");

            let occ_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM reminder_occurrences")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(occ_count, 0);

            // reminder_occurrence entity type must be rejected
            let bad_occ = make_remote_op(
                "op-occ-1",
                &ws_id,
                "reminder_occurrence",
                "occ_1",
                "upsert",
                2,
                0,
                1,
                serde_json::json!({}),
            );
            assert!(
                apply_remote_operation_idempotent_in_pool(&pool, &bad_occ, JsonValue::Null, Utc::now())
                    .await
                    .is_err()
            );

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage2_04_duplicate_remote_op_idempotent() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("s2_04_dup").await;
            migrate_to_v3_in_pool(&pool).await.unwrap();
            let ws_id: String =
                sqlx::query_scalar("SELECT workspace_id FROM sync_workspace LIMIT 1")
                    .fetch_one(&pool)
                    .await
                    .unwrap();

            let op = make_remote_op(
                "op-dup-1",
                &ws_id,
                "note",
                "n_dup",
                "upsert",
                1,
                0,
                1,
                serde_json::json!({"title": "Once"}),
            );
            assert_eq!(
                apply_remote_operation_idempotent_in_pool(&pool, &op, JsonValue::Null, Utc::now())
                    .await
                    .unwrap(),
                ApplyOutcome::Applied
            );
            assert_eq!(
                apply_remote_operation_idempotent_in_pool(&pool, &op, JsonValue::Null, Utc::now())
                    .await
                    .unwrap(),
                ApplyOutcome::DuplicateSkipped
            );

            let cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM notes WHERE id = 'n_dup'")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(cnt, 1);

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage2_05_concurrent_note_edit_conflict() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("s2_05_conflict").await;
            migrate_to_v3_in_pool(&pool).await.unwrap();
            let ws_id: String =
                sqlx::query_scalar("SELECT workspace_id FROM sync_workspace LIMIT 1")
                    .fetch_one(&pool)
                    .await
                    .unwrap();

            save_note_in_pool(
                &pool,
                AtomicNoteInput {
                    id: "n_ce".into(),
                    title: "Local Edit".into(),
                    content: "Local Body".into(),
                    folder_id: None,
                    is_pinned: 0,
                    is_archived: 0,
                    deleted_at: None,
                    created_at: "2026-11-26T04:00:00.000Z".into(),
                    updated_at: "2026-11-26T04:00:00.000Z".into(),
                    tags: vec![],
                },
            )
            .await
            .unwrap();

            let remote_op = make_remote_op(
                "op-ce-1",
                &ws_id,
                "note",
                "n_ce",
                "upsert",
                1,
                0,
                1,
                serde_json::json!({"title": "Remote Edit", "content": "Remote Body"}),
            );
            let outcome =
                apply_remote_operation_idempotent_in_pool(&pool, &remote_op, JsonValue::Null, Utc::now())
                    .await
                    .unwrap();
            assert!(matches!(outcome, ApplyOutcome::ConflictRecorded(_)));

            let conflicts = list_sync_conflicts_in_pool(&pool, false).await.unwrap();
            assert_eq!(conflicts.len(), 1);
            assert_eq!(conflicts[0].conflict_kind, "edit_edit");
            assert!(conflicts[0].local_snapshot_json.contains("Local Edit"));

            // Local note must remain untouched until resolved
            let title: String = sqlx::query_scalar("SELECT title FROM notes WHERE id = 'n_ce'")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(title, "Local Edit");

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage2_06_delete_vs_edit_conflict() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("s2_06_del_edit").await;
            migrate_to_v3_in_pool(&pool).await.unwrap();
            let ws_id: String =
                sqlx::query_scalar("SELECT workspace_id FROM sync_workspace LIMIT 1")
                    .fetch_one(&pool)
                    .await
                    .unwrap();

            save_note_in_pool(
                &pool,
                AtomicNoteInput {
                    id: "n_de".into(),
                    title: "Local Alive".into(),
                    content: "Keep me".into(),
                    folder_id: None,
                    is_pinned: 0,
                    is_archived: 0,
                    deleted_at: None,
                    created_at: "2026-11-26T04:00:00.000Z".into(),
                    updated_at: "2026-11-26T04:00:00.000Z".into(),
                    tags: vec![],
                },
            )
            .await
            .unwrap();

            let remote_del = make_remote_op(
                "op-de-1",
                &ws_id,
                "note",
                "n_de",
                "delete",
                1,
                0,
                1,
                serde_json::json!({"permanent": true}),
            );
            let outcome = apply_remote_operation_idempotent_in_pool(
                &pool,
                &remote_del,
                JsonValue::Null,
                Utc::now(),
            )
            .await
            .unwrap();
            assert!(matches!(outcome, ApplyOutcome::ConflictRecorded(_)));

            let conflicts = list_sync_conflicts_in_pool(&pool, false).await.unwrap();
            assert_eq!(conflicts.len(), 1);
            assert_eq!(conflicts[0].conflict_kind, "delete_edit");

            let cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM notes WHERE id = 'n_de'")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(cnt, 1);

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage2_07_resolve_keep_local() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("s2_07_keep_local").await;
            migrate_to_v3_in_pool(&pool).await.unwrap();
            let ws_id: String =
                sqlx::query_scalar("SELECT workspace_id FROM sync_workspace LIMIT 1")
                    .fetch_one(&pool)
                    .await
                    .unwrap();

            save_note_in_pool(
                &pool,
                AtomicNoteInput {
                    id: "n_kl".into(),
                    title: "Local Wins".into(),
                    content: "Local".into(),
                    folder_id: None,
                    is_pinned: 0,
                    is_archived: 0,
                    deleted_at: None,
                    created_at: "2026-11-26T04:00:00.000Z".into(),
                    updated_at: "2026-11-26T04:00:00.000Z".into(),
                    tags: vec![],
                },
            )
            .await
            .unwrap();

            let remote_op = make_remote_op(
                "op-kl-1",
                &ws_id,
                "note",
                "n_kl",
                "upsert",
                1,
                0,
                1,
                serde_json::json!({"title": "Remote Loses", "content": "Remote"}),
            );
            let cid = match apply_remote_operation_idempotent_in_pool(
                &pool,
                &remote_op,
                JsonValue::Null,
                Utc::now(),
            )
            .await
            .unwrap()
            {
                ApplyOutcome::ConflictRecorded(id) => id,
                other => panic!("Expected ConflictRecorded, got {other:?}"),
            };

            resolve_conflict_in_pool(&pool, &cid, ResolutionChoice::KeepLocal, Utc::now())
                .await
                .unwrap();

            let unresolved = list_sync_conflicts_in_pool(&pool, false).await.unwrap();
            assert!(unresolved.is_empty());

            let title: String = sqlx::query_scalar("SELECT title FROM notes WHERE id = 'n_kl'")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(title, "Local Wins");

            let rev: i64 = sqlx::query_scalar(
                "SELECT entity_revision FROM sync_entities WHERE entity_type='note' AND entity_id='n_kl'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(rev, 2);

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage2_08_resolve_keep_remote() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("s2_08_keep_remote").await;
            migrate_to_v3_in_pool(&pool).await.unwrap();
            let ws_id: String =
                sqlx::query_scalar("SELECT workspace_id FROM sync_workspace LIMIT 1")
                    .fetch_one(&pool)
                    .await
                    .unwrap();

            save_note_in_pool(
                &pool,
                AtomicNoteInput {
                    id: "n_kr".into(),
                    title: "Local Loses".into(),
                    content: "Local".into(),
                    folder_id: None,
                    is_pinned: 0,
                    is_archived: 0,
                    deleted_at: None,
                    created_at: "2026-11-26T04:00:00.000Z".into(),
                    updated_at: "2026-11-26T04:00:00.000Z".into(),
                    tags: vec![],
                },
            )
            .await
            .unwrap();

            let remote_op = make_remote_op(
                "op-kr-1",
                &ws_id,
                "note",
                "n_kr",
                "upsert",
                1,
                0,
                1,
                serde_json::json!({"title": "Remote Wins", "content": "Remote Body"}),
            );
            let cid = match apply_remote_operation_idempotent_in_pool(
                &pool,
                &remote_op,
                JsonValue::Null,
                Utc::now(),
            )
            .await
            .unwrap()
            {
                ApplyOutcome::ConflictRecorded(id) => id,
                other => panic!("Expected ConflictRecorded, got {other:?}"),
            };

            resolve_conflict_in_pool(&pool, &cid, ResolutionChoice::KeepRemote, Utc::now())
                .await
                .unwrap();

            let title: String = sqlx::query_scalar("SELECT title FROM notes WHERE id = 'n_kr'")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(title, "Remote Wins");

            // Replaying same remote op must still be skipped idempotently
            assert_eq!(
                apply_remote_operation_idempotent_in_pool(
                    &pool,
                    &remote_op,
                    JsonValue::Null,
                    Utc::now()
                )
                .await
                .unwrap(),
                ApplyOutcome::DuplicateSkipped
            );

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage2_09_resolve_keep_both_creates_distinct_note() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("s2_09_keep_both").await;
            migrate_to_v3_in_pool(&pool).await.unwrap();
            let ws_id: String =
                sqlx::query_scalar("SELECT workspace_id FROM sync_workspace LIMIT 1")
                    .fetch_one(&pool)
                    .await
                    .unwrap();

            save_note_in_pool(
                &pool,
                AtomicNoteInput {
                    id: "n_kb".into(),
                    title: "Local Version".into(),
                    content: "A".into(),
                    folder_id: None,
                    is_pinned: 0,
                    is_archived: 0,
                    deleted_at: None,
                    created_at: "2026-11-26T04:00:00.000Z".into(),
                    updated_at: "2026-11-26T04:00:00.000Z".into(),
                    tags: vec![],
                },
            )
            .await
            .unwrap();

            let remote_op = make_remote_op(
                "op-kb-1",
                &ws_id,
                "note",
                "n_kb",
                "upsert",
                1,
                0,
                1,
                serde_json::json!({"title": "Remote Version", "content": "B"}),
            );
            let cid = match apply_remote_operation_idempotent_in_pool(
                &pool,
                &remote_op,
                JsonValue::Null,
                Utc::now(),
            )
            .await
            .unwrap()
            {
                ApplyOutcome::ConflictRecorded(id) => id,
                other => panic!("Expected ConflictRecorded, got {other:?}"),
            };

            let dup_id =
                resolve_conflict_in_pool(&pool, &cid, ResolutionChoice::KeepBoth, Utc::now())
                    .await
                    .unwrap()
                    .expect("KeepBoth must return new duplicate note ID");
            assert_ne!(dup_id, "n_kb");

            let total_notes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM notes")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(total_notes, 2);

            let dup_title: String = sqlx::query_scalar("SELECT title FROM notes WHERE id = ?1")
                .bind(&dup_id)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(dup_title, "Remote Version");

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage2_10_invalid_payload_rejected() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("s2_10_invalid").await;
            migrate_to_v3_in_pool(&pool).await.unwrap();
            let ws_id: String =
                sqlx::query_scalar("SELECT workspace_id FROM sync_workspace LIMIT 1")
                    .fetch_one(&pool)
                    .await
                    .unwrap();

            // Missing required 'title' for note upsert
            let bad_op = make_remote_op(
                "op-bad-1",
                &ws_id,
                "note",
                "n_bad",
                "upsert",
                1,
                0,
                1,
                serde_json::json!({"content": "No title"}),
            );
            let err = apply_remote_operation_idempotent_in_pool(
                &pool,
                &bad_op,
                JsonValue::Null,
                Utc::now(),
            )
            .await
            .unwrap_err();
            assert!(err.contains("title"));

            // Must not record as applied
            let applied: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM sync_applied_ops WHERE operation_id='op-bad-1'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(applied, 0);

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage2_11_unsupported_schema_version_rejected() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("s2_11_schema").await;
            migrate_to_v3_in_pool(&pool).await.unwrap();
            let ws_id: String =
                sqlx::query_scalar("SELECT workspace_id FROM sync_workspace LIMIT 1")
                    .fetch_one(&pool)
                    .await
                    .unwrap();

            let mut op = make_remote_op(
                "op-sv-99",
                &ws_id,
                "note",
                "n_sv",
                "upsert",
                1,
                0,
                1,
                serde_json::json!({"title": "Future"}),
            );
            op.schema_version = 99;
            let err =
                apply_remote_operation_idempotent_in_pool(&pool, &op, JsonValue::Null, Utc::now())
                    .await
                    .unwrap_err();
            assert!(err.contains("Unsupported schema_version"));

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage2_12_remote_apply_no_outbox_loop() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("s2_12_noloop").await;
            migrate_to_v3_in_pool(&pool).await.unwrap();
            let ws_id: String =
                sqlx::query_scalar("SELECT workspace_id FROM sync_workspace LIMIT 1")
                    .fetch_one(&pool)
                    .await
                    .unwrap();

            let ops = vec![
                make_remote_op(
                    "op-nl-1",
                    &ws_id,
                    "folder",
                    "f_nl",
                    "upsert",
                    1,
                    0,
                    1,
                    serde_json::json!({"name": "RemoteFolder"}),
                ),
                make_remote_op(
                    "op-nl-2",
                    &ws_id,
                    "note",
                    "n_nl",
                    "upsert",
                    2,
                    0,
                    1,
                    serde_json::json!({"title": "RemoteNote", "folder_id": "f_nl", "tags": ["t1"]}),
                ),
            ];
            let report = apply_remote_batch_in_pool(&pool, ops, Utc::now()).await.unwrap();
            assert_eq!(report.applied, 2);

            let outbox_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_outbox")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(outbox_cnt, 0);

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage2_13_failed_remote_apply_rolls_back() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("s2_13_rollback").await;
            migrate_to_v3_in_pool(&pool).await.unwrap();
            let ws_id: String =
                sqlx::query_scalar("SELECT workspace_id FROM sync_workspace LIMIT 1")
                    .fetch_one(&pool)
                    .await
                    .unwrap();

            // Abort sync_applied_ops insert after notes insert to prove full rollback
            sqlx::query(
                "CREATE TRIGGER abort_applied_ops BEFORE INSERT ON sync_applied_ops
                 BEGIN
                   SELECT RAISE(ABORT, 'simulated remote apply failure');
                 END;",
            )
            .execute(&pool)
            .await
            .unwrap();

            let op = make_remote_op(
                "op-rb-1",
                &ws_id,
                "note",
                "n_rb",
                "upsert",
                1,
                0,
                1,
                serde_json::json!({"title": "Should Rollback"}),
            );
            let err =
                apply_remote_operation_idempotent_in_pool(&pool, &op, JsonValue::Null, Utc::now())
                    .await
                    .unwrap_err();
            assert!(err.contains("simulated remote apply failure"));

            let note_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM notes WHERE id = 'n_rb'")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(note_cnt, 0);

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage2_14_restart_preserves_pending_outbox_and_retry() {
        tauri::async_runtime::block_on(async {
            let (pool1, db_path, dir) = setup_v2_db("s2_14_restart").await;
            migrate_to_v3_in_pool(&pool1).await.unwrap();

            save_note_in_pool(
                &pool1,
                AtomicNoteInput {
                    id: "n_rst".into(),
                    title: "Pending Across Restart".into(),
                    content: "Offline".into(),
                    folder_id: None,
                    is_pinned: 0,
                    is_archived: 0,
                    deleted_at: None,
                    created_at: "2026-11-26T04:00:00.000Z".into(),
                    updated_at: "2026-11-26T04:00:00.000Z".into(),
                    tags: vec![],
                },
            )
            .await
            .unwrap();

            let pending1 = get_pending_outbox_in_pool(&pool1, 10).await.unwrap();
            assert_eq!(pending1.len(), 1);
            mark_outbox_retry_in_pool(
                &pool1,
                &pending1[0].operation_id,
                "network offline",
                "2026-11-26T04:05:00.000Z",
            )
            .await
            .unwrap();
            pool1.close().await;

            // Simulate app restart by reopening the same SQLite database
            let pool2 = open_sqlite_pool(&db_path).await.unwrap();
            let pending2 = get_pending_outbox_in_pool(&pool2, 10).await.unwrap();
            assert_eq!(pending2.len(), 1);
            assert_eq!(pending2[0].operation_id, pending1[0].operation_id);

            ack_outbox_operation_in_pool(&pool2, &pending2[0].operation_id)
                .await
                .unwrap();
            let pending_after = get_pending_outbox_in_pool(&pool2, 10).await.unwrap();
            assert!(pending_after.is_empty());

            pool2.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn stage2_15_operation_ordering_and_missing_dependency_handling() {
        tauri::async_runtime::block_on(async {
            let (pool, _db_path, dir) = setup_v2_db("s2_15_order").await;
            migrate_to_v3_in_pool(&pool).await.unwrap();
            let ws_id: String =
                sqlx::query_scalar("SELECT workspace_id FROM sync_workspace LIMIT 1")
                    .fetch_one(&pool)
                    .await
                    .unwrap();

            // 1. Out-of-order batch: note arrives before its folder in input vec
            let note_op = make_remote_op(
                "op-ord-note",
                &ws_id,
                "note",
                "n_ord",
                "upsert",
                1,
                0,
                1,
                serde_json::json!({"title": "Ordered Note", "folder_id": "f_ord"}),
            );
            let folder_op = make_remote_op(
                "op-ord-folder",
                &ws_id,
                "folder",
                "f_ord",
                "upsert",
                2,
                0,
                1,
                serde_json::json!({"name": "OrderedFolder"}),
            );
            let orphan_note_op = make_remote_op(
                "op-ord-orphan",
                &ws_id,
                "note",
                "n_orphan",
                "upsert",
                3,
                0,
                1,
                serde_json::json!({"title": "Missing Folder Note", "folder_id": "f_never_arrived"}),
            );

            let report = apply_remote_batch_in_pool(
                &pool,
                vec![note_op, orphan_note_op, folder_op],
                Utc::now(),
            )
            .await
            .unwrap();
            assert_eq!(report.applied, 2);
            assert_eq!(report.deferred, vec!["op-ord-orphan".to_string()]);

            let fid: Option<String> =
                sqlx::query_scalar("SELECT folder_id FROM notes WHERE id = 'n_ord'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(fid.as_deref(), Some("f_ord"));

            // 2. Folder deleted locally vs remote note assigned to that folder -> conflict recorded
            crate::create_folder_in_pool(
                &pool,
                "f_del_local".into(),
                "TempFolder".into(),
                "#7886a5".into(),
                "2026-11-26T04:00:00.000Z".into(),
            )
            .await
            .unwrap();
            crate::delete_folder_in_pool(&pool, "f_del_local".into())
                .await
                .unwrap();

            let remote_note_in_deleted_folder = make_remote_op(
                "op-fdel-note",
                &ws_id,
                "note",
                "n_fdel",
                "upsert",
                4,
                0,
                1,
                serde_json::json!({"title": "Assigned to Deleted Folder", "folder_id": "f_del_local"}),
            );
            let outcome = apply_remote_operation_idempotent_in_pool(
                &pool,
                &remote_note_in_deleted_folder,
                JsonValue::Null,
                Utc::now(),
            )
            .await
            .unwrap();
            assert!(matches!(outcome, ApplyOutcome::ConflictRecorded(_)));

            let conflicts = list_sync_conflicts_in_pool(&pool, false).await.unwrap();
            assert_eq!(conflicts[0].conflict_kind, "folder_delete_note_assign");

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }
}
