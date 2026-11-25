mod reminders;
mod sync;

use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, WindowEvent};
#[cfg(windows)]
use winreg::enums::*;
#[cfg(windows)]
use winreg::RegKey;

static EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AtomicNoteInput {
    pub id: String,
    pub title: String,
    pub content: String,
    pub folder_id: Option<String>,
    pub is_pinned: i64,
    pub is_archived: i64,
    pub deleted_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AtomicNoteResult {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    pub tags: Vec<String>,
}

pub(crate) fn format_sqlite_error(err: &sqlx::Error) -> String {
    let msg = err.to_string();
    let lower = msg.to_lowercase();
    if lower.contains("database is locked") || lower.contains("sqlite_busy") {
        return "Database is temporarily locked. Please retry.".to_string();
    }
    msg
}

pub(crate) async fn open_sqlite_pool(db_path: &Path) -> Result<SqlitePool, String> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Failed to create DB directory: {e}"))?;
    }
    let opts = SqliteConnectOptions::new()
        .filename(db_path)
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_millis(5000));

    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .map_err(|e| format_sqlite_error(&e))
}

pub(crate) fn resolve_db_path<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("Failed to resolve app config dir: {e}"))?;
    Ok(dir.join("memodesk.db"))
}

pub async fn save_note_in_pool(
    pool: &SqlitePool,
    note: AtomicNoteInput,
) -> Result<AtomicNoteResult, String> {
    let mut tx = pool.begin().await.map_err(|e| format_sqlite_error(&e))?;

    let clean_title = {
        let trimmed = note.title.trim();
        if trimmed.is_empty() {
            "Untitled note".to_string()
        } else {
            trimmed.to_string()
        }
    };
    let folder_id = note
        .folder_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let deleted_at = note
        .deleted_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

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
    .bind(&note.id)
    .bind(&clean_title)
    .bind(&note.content)
    .bind(&folder_id)
    .bind(if note.is_pinned != 0 { 1i64 } else { 0i64 })
    .bind(if note.is_archived != 0 { 1i64 } else { 0i64 })
    .bind(&deleted_at)
    .bind(&note.created_at)
    .bind(&note.updated_at)
    .execute(&mut *tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    sqlx::query("DELETE FROM note_tags WHERE note_id = ?1")
        .bind(&note.id)
        .execute(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;

    let mut seen = HashSet::new();
    let mut saved_tags = Vec::new();
    for raw_tag in note.tags {
        let name = raw_tag.trim().to_lowercase();
        if name.is_empty() || !seen.insert(name.clone()) {
            continue;
        }
        let tag_id = format!("tag-{}-{}", name, note.updated_at);
        sqlx::query(
            "INSERT INTO tags (id, name, created_at) VALUES (?1, ?2, ?3) ON CONFLICT(name) DO NOTHING",
        )
        .bind(&tag_id)
        .bind(&name)
        .bind(&note.updated_at)
        .execute(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;

        let row = sqlx::query("SELECT id FROM tags WHERE name = ?1")
            .bind(&name)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;
        let existing_tag_id: String = row.try_get("id").map_err(|e| format_sqlite_error(&e))?;

        sqlx::query("INSERT OR IGNORE INTO note_tags (note_id, tag_id) VALUES (?1, ?2)")
            .bind(&note.id)
            .bind(&existing_tag_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;

        saved_tags.push(name);
    }

    let note_payload = serde_json::json!({
        "id": &note.id,
        "title": &clean_title,
        "content": &note.content,
        "folder_id": &folder_id,
        "is_pinned": if note.is_pinned != 0 { 1 } else { 0 },
        "is_archived": if note.is_archived != 0 { 1 } else { 0 },
        "deleted_at": &deleted_at,
        "created_at": &note.created_at,
        "updated_at": &note.updated_at,
        "tags": &saved_tags,
    });
    let now_dt = chrono::DateTime::parse_from_rfc3339(&note.updated_at)
        .map(|d| d.with_timezone(&chrono::Utc))
        .unwrap_or_else(|_| chrono::Utc::now());
    sync::enqueue_operation_in_tx(&mut tx, "note", &note.id, "upsert", note_payload, now_dt).await?;

    tx.commit().await.map_err(|e| format_sqlite_error(&e))?;

    Ok(AtomicNoteResult {
        id: note.id,
        title: clean_title,
        created_at: note.created_at,
        updated_at: note.updated_at,
        tags: saved_tags,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FolderRecord {
    pub id: String,
    pub name: String,
    pub color: String,
    pub created_at: String,
    pub updated_at: String,
}

pub async fn create_folder_in_pool(
    pool: &SqlitePool,
    id: String,
    name: String,
    color: String,
    timestamp: String,
) -> Result<FolderRecord, String> {
    let clean = name.trim().to_string();
    if clean.is_empty() {
        return Err("Folder name is required.".to_string());
    }
    let mut tx = pool.begin().await.map_err(|e| format_sqlite_error(&e))?;

    if let Err(e) = sqlx::query(
        "INSERT INTO folders (id, name, color, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)",
    )
    .bind(&id)
    .bind(&clean)
    .bind(&color)
    .bind(&timestamp)
    .bind(&timestamp)
    .execute(&mut *tx)
    .await
    {
        let msg = format_sqlite_error(&e);
        if msg.to_lowercase().contains("unique constraint") {
            return Err("A folder with this name already exists.".to_string());
        }
        return Err(msg);
    }

    let payload = serde_json::json!({
        "id": &id,
        "name": &clean,
        "color": &color,
        "created_at": &timestamp,
        "updated_at": &timestamp,
    });
    let now_dt = chrono::DateTime::parse_from_rfc3339(&timestamp)
        .map(|d| d.with_timezone(&chrono::Utc))
        .unwrap_or_else(|_| chrono::Utc::now());
    sync::enqueue_operation_in_tx(&mut tx, "folder", &id, "upsert", payload, now_dt).await?;

    tx.commit().await.map_err(|e| format_sqlite_error(&e))?;

    Ok(FolderRecord {
        id,
        name: clean,
        color,
        created_at: timestamp.clone(),
        updated_at: timestamp,
    })
}

pub async fn delete_folder_in_pool(pool: &SqlitePool, id: &str) -> Result<(), String> {
    let mut tx = pool.begin().await.map_err(|e| format_sqlite_error(&e))?;
    let existing = sqlx::query("SELECT name FROM folders WHERE id = ?1")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;

    let result = sqlx::query("DELETE FROM folders WHERE id = ?1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;

    if result.rows_affected() > 0 {
        let name: String = existing
            .and_then(|r| r.try_get("name").ok())
            .unwrap_or_default();
        sync::enqueue_operation_in_tx(
            &mut tx,
            "folder",
            id,
            "delete",
            serde_json::json!({ "id": id, "name": name }),
            chrono::Utc::now(),
        )
        .await?;
    }

    tx.commit().await.map_err(|e| format_sqlite_error(&e))?;
    Ok(())
}

pub async fn delete_note_permanently_in_pool(pool: &SqlitePool, id: &str) -> Result<(), String> {
    let mut tx = pool.begin().await.map_err(|e| format_sqlite_error(&e))?;
    let existing = sqlx::query("SELECT title FROM notes WHERE id = ?1")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;

    let result = sqlx::query("DELETE FROM notes WHERE id = ?1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;

    if result.rows_affected() > 0 {
        let title: String = existing
            .and_then(|r| r.try_get("title").ok())
            .unwrap_or_default();
        sync::enqueue_operation_in_tx(
            &mut tx,
            "note",
            id,
            "delete",
            serde_json::json!({ "id": id, "title": title, "deleted_permanently": true }),
            chrono::Utc::now(),
        )
        .await?;
    }

    tx.commit().await.map_err(|e| format_sqlite_error(&e))?;
    Ok(())
}

#[tauri::command]
async fn create_folder_atomic<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    id: String,
    name: String,
    color: String,
    timestamp: String,
) -> Result<FolderRecord, String> {
    let db_path = resolve_db_path(&app)?;
    let pool = open_sqlite_pool(&db_path).await?;
    let res = create_folder_in_pool(&pool, id, name, color, timestamp).await;
    pool.close().await;
    res
}

#[tauri::command]
async fn delete_folder_atomic<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    id: String,
) -> Result<(), String> {
    let db_path = resolve_db_path(&app)?;
    let pool = open_sqlite_pool(&db_path).await?;
    let res = delete_folder_in_pool(&pool, &id).await;
    pool.close().await;
    res
}

#[tauri::command]
async fn delete_note_permanently_atomic<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    id: String,
) -> Result<(), String> {
    let db_path = resolve_db_path(&app)?;
    let pool = open_sqlite_pool(&db_path).await?;
    let res = delete_note_permanently_in_pool(&pool, &id).await;
    pool.close().await;
    res
}

#[tauri::command]
async fn save_note_atomic<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    note: AtomicNoteInput,
) -> Result<AtomicNoteResult, String> {
    let db_path = resolve_db_path(&app)?;
    let pool = open_sqlite_pool(&db_path).await?;
    let res = save_note_in_pool(&pool, note).await;
    pool.close().await;
    res
}

pub async fn backup_database_at(db_path: &Path, target_path: &Path) -> Result<String, String> {
    if !db_path.exists() {
        return Err(format!("Source database does not exist: {}", db_path.display()));
    }
    if let Some(parent) = target_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create backup directory: {e}"))?;
    }

    let file_name = target_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "Invalid backup target path".to_string())?;
    let temp_path = target_path.with_file_name(format!("{file_name}.tmp"));
    if temp_path.exists() {
        let _ = std::fs::remove_file(&temp_path);
    }

    let pool = open_sqlite_pool(db_path).await?;
    let vacuum_res = sqlx::query("VACUUM INTO ?1")
        .bind(temp_path.to_string_lossy().as_ref())
        .execute(&pool)
        .await;
    pool.close().await;

    if let Err(e) = vacuum_res {
        let _ = std::fs::remove_file(&temp_path);
        return Err(format!("SQLite VACUUM INTO backup failed: {}", format_sqlite_error(&e)));
    }

    // Verify staged backup independently before replacing any existing backup
    let verify_opts = SqliteConnectOptions::new()
        .filename(&temp_path)
        .read_only(true)
        .busy_timeout(Duration::from_millis(5000));
    let verify_pool = match SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(verify_opts)
        .await
    {
        Ok(p) => p,
        Err(e) => {
            let _ = std::fs::remove_file(&temp_path);
            return Err(format!("Failed to open staged backup for verification: {}", format_sqlite_error(&e)));
        }
    };

    let integrity: Result<String, sqlx::Error> =
        sqlx::query_scalar("PRAGMA integrity_check")
            .fetch_one(&verify_pool)
            .await;
    verify_pool.close().await;

    match integrity {
        Ok(status) if status.eq_ignore_ascii_case("ok") => {}
        Ok(status) => {
            let _ = std::fs::remove_file(&temp_path);
            return Err(format!("Staged backup failed integrity check: {status}"));
        }
        Err(e) => {
            let _ = std::fs::remove_file(&temp_path);
            return Err(format!("Staged backup verification error: {}", format_sqlite_error(&e)));
        }
    }

    std::fs::rename(&temp_path, target_path).map_err(|e| {
        let _ = std::fs::remove_file(&temp_path);
        format!("Failed to finalize backup file: {e}")
    })?;

    Ok(target_path.to_string_lossy().to_string())
}

#[tauri::command]
async fn backup_database<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    reason: String,
) -> Result<String, String> {
    let db_path = resolve_db_path(&app)?;
    if !db_path.exists() {
        return Ok(String::new());
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let safe_reason: String = reason
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let backup_name = format!("memodesk.db.bak.{safe_reason}.{stamp}");
    let backup_path = db_path.with_file_name(backup_name);
    backup_database_at(&db_path, &backup_path).await
}

#[tauri::command]
fn get_launch_at_startup() -> Result<bool, String> {
    #[cfg(windows)]
    {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let Ok(run_key) = hkcu.open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Run") else {
            return Ok(false);
        };
        let val: Result<String, _> = run_key.get_value("MemoDesk");
        return Ok(val.is_ok());
    }
    #[cfg(not(windows))]
    Ok(false)
}

#[tauri::command]
fn set_launch_at_startup(enabled: bool) -> Result<bool, String> {
    #[cfg(windows)]
    {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (run_key, _) = hkcu
            .create_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Run")
            .map_err(|e| format!("Failed to open Windows Run key: {e}"))?;
        if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("Failed to resolve executable path: {e}"))?;
            let cmd = format!("\"{}\"", exe.to_string_lossy());
            run_key
                .set_value("MemoDesk", &cmd)
                .map_err(|e| format!("Failed to enable startup launch: {e}"))?;
        } else {
            let _ = run_key.delete_value("MemoDesk");
        }
        return Ok(enabled);
    }
    #[cfg(not(windows))]
    Ok(false)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_sql::Builder::default().build())
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            let open_item = MenuItem::with_id(app, "open", "Open MemoDesk", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit MemoDesk", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open_item, &quit_item])?;

            let mut tray_builder = TrayIconBuilder::with_id("memodesk-tray")
                .menu(&menu)
                .tooltip("MemoDesk")
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => {
                        if let Some(win) = app.get_webview_window("main") {
                            let _ = win.show();
                            let _ = win.unminimize();
                            let _ = win.set_focus();
                        }
                    }
                    "quit" => {
                        EXIT_REQUESTED.store(true, Ordering::SeqCst);
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        if let Some(win) = tray.app_handle().get_webview_window("main") {
                            let _ = win.show();
                            let _ = win.unminimize();
                            let _ = win.set_focus();
                        }
                    }
                });

            if let Some(icon) = app.default_window_icon().cloned() {
                tray_builder = tray_builder.icon(icon);
            }
            tray_builder.build(app)?;

            reminders::spawn_reminder_scheduler(app.handle().clone());
            Ok(())
        })
        .on_window_event(|_window, event| {
            if let WindowEvent::CloseRequested { .. } = event {
                if EXIT_REQUESTED.load(Ordering::SeqCst) {
                    return;
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            save_note_atomic,
            create_folder_atomic,
            delete_folder_atomic,
            delete_note_permanently_atomic,
            backup_database,
            get_launch_at_startup,
            set_launch_at_startup,
            sync::run_sync_migration_v3,
            sync::get_sync_outbox_stats,
            sync::list_sync_conflicts,
            sync::resolve_sync_conflict,
            sync::apply_remote_sync_batch,
            reminders::list_reminders,
            reminders::save_reminder,
            reminders::delete_reminder,
            reminders::snooze_reminder,
            reminders::complete_reminder,
            reminders::check_due_reminders
        ])
        .run(tauri::generate_context!())
        .expect("error while running MemoDesk");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    async fn setup_test_pool(test_name: &str) -> (SqlitePool, PathBuf) {
        let mut dir = std::env::temp_dir();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        dir.push(format!("memodesk_test_{test_name}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("memodesk.db");
        let pool = open_sqlite_pool(&db_path).await.unwrap();

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS folders (id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, color TEXT NOT NULL DEFAULT '#7886a5', created_at TEXT NOT NULL, updated_at TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS notes (id TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT '', content TEXT NOT NULL DEFAULT '', folder_id TEXT REFERENCES folders(id) ON DELETE SET NULL, is_pinned INTEGER NOT NULL DEFAULT 0, is_archived INTEGER NOT NULL DEFAULT 0, deleted_at TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS tags (id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, created_at TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS note_tags (note_id TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE, tag_id TEXT NOT NULL REFERENCES tags(id) ON DELETE CASCADE, PRIMARY KEY(note_id, tag_id))",
        )
        .execute(&pool)
        .await
        .unwrap();

        (pool, dir)
    }

    #[test]
    fn atomic_save_commits_note_and_tags_and_enables_wal() {
        tauri::async_runtime::block_on(async {
        let (pool, dir) = setup_test_pool("commit").await;

        let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(journal_mode.to_lowercase(), "wal");

        let busy_timeout: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(busy_timeout, 5000);

        let result = save_note_in_pool(
            &pool,
            AtomicNoteInput {
                id: "n1".into(),
                title: "Initial Title".into(),
                content: "<p>Hello</p>".into(),
                folder_id: None,
                is_pinned: 1,
                is_archived: 0,
                deleted_at: None,
                created_at: "2026-11-26T00:00:00.000Z".into(),
                updated_at: "2026-11-26T00:00:01.000Z".into(),
                tags: vec!["Work".into(), "work".into(), "urgent".into()],
            },
        )
        .await
        .unwrap();

        assert_eq!(result.tags, vec!["work", "urgent"]);

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM note_tags WHERE note_id = 'n1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 2);

        pool.close().await;
        let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn atomic_save_rolls_back_note_when_tag_insert_fails() {
        tauri::async_runtime::block_on(async {
        let (pool, dir) = setup_test_pool("rollback").await;

        save_note_in_pool(
            &pool,
            AtomicNoteInput {
                id: "n1".into(),
                title: "Original Safe Title".into(),
                content: "<p>Original</p>".into(),
                folder_id: None,
                is_pinned: 0,
                is_archived: 0,
                deleted_at: None,
                created_at: "2026-11-26T00:00:00.000Z".into(),
                updated_at: "2026-11-26T00:00:00.000Z".into(),
                tags: vec!["keep".into()],
            },
        )
        .await
        .unwrap();

        // Install a trigger that aborts tag insertion for 'forbidden'
        sqlx::query(
            "CREATE TRIGGER abort_forbidden_tag BEFORE INSERT ON tags
             WHEN NEW.name = 'forbidden'
             BEGIN
               SELECT RAISE(ABORT, 'simulated tag failure');
             END;",
        )
        .execute(&pool)
        .await
        .unwrap();

        let err = save_note_in_pool(
            &pool,
            AtomicNoteInput {
                id: "n1".into(),
                title: "Corrupted Partial Title".into(),
                content: "<p>Changed</p>".into(),
                folder_id: None,
                is_pinned: 0,
                is_archived: 0,
                deleted_at: None,
                created_at: "2026-11-26T00:00:00.000Z".into(),
                updated_at: "2026-11-26T00:05:00.000Z".into(),
                tags: vec!["forbidden".into()],
            },
        )
        .await
        .unwrap_err();

        assert!(err.contains("simulated tag failure"));

        // Verify note title and existing tag were rolled back intact!
        let title: String = sqlx::query_scalar("SELECT title FROM notes WHERE id = 'n1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(title, "Original Safe Title");

        let tag_name: String = sqlx::query_scalar(
            "SELECT t.name FROM note_tags nt JOIN tags t ON t.id = nt.tag_id WHERE nt.note_id = 'n1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(tag_name, "keep");

        pool.close().await;
        let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn wal_backup_captures_uncheckpointed_wal_transactions_and_relationships() {
        tauri::async_runtime::block_on(async {
        let (pool, dir) = setup_test_pool("wal_backup").await;
        let db_path = dir.join("memodesk.db");
        let wal_path = dir.join("memodesk.db-wal");
        let backup_path = dir.join("memodesk.db.bak.test");

        // Disable auto-checkpoint so committed writes remain in -wal
        sqlx::query("PRAGMA wal_autocheckpoint = 0")
            .execute(&pool)
            .await
            .unwrap();

        sqlx::query(
            "INSERT INTO folders (id, name, color, created_at, updated_at) VALUES ('f1', 'Projects', '#7886a5', '2026-11-26T00:00:00Z', '2026-11-26T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();

        save_note_in_pool(
            &pool,
            AtomicNoteInput {
                id: "n_wal".into(),
                title: "WAL Committed Note".into(),
                content: "<p>Uncheckpointed WAL payload</p>".into(),
                folder_id: Some("f1".into()),
                is_pinned: 1,
                is_archived: 0,
                deleted_at: None,
                created_at: "2026-11-26T00:00:00.000Z".into(),
                updated_at: "2026-11-26T00:01:00.000Z".into(),
                tags: vec!["wal-tag".into(), "phase-d1".into()],
            },
        )
        .await
        .unwrap();

        // Confirm uncheckpointed WAL data exists on disk while pool stays open
        let wal_meta = fs::metadata(&wal_path).expect("-wal file should exist");
        assert!(wal_meta.len() > 0, "Expected non-empty -wal file before backup");

        let created_path = backup_database_at(&db_path, &backup_path).await.unwrap();
        assert_eq!(PathBuf::from(&created_path), backup_path);
        assert!(backup_path.exists());

        // Open backup independently and verify all records and relationships exist
        let verify_opts = SqliteConnectOptions::new()
            .filename(&backup_path)
            .read_only(true);
        let backup_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(verify_opts)
            .await
            .unwrap();

        let title: String = sqlx::query_scalar("SELECT title FROM notes WHERE id = 'n_wal'")
            .fetch_one(&backup_pool)
            .await
            .unwrap();
        assert_eq!(title, "WAL Committed Note");

        let folder_name: String = sqlx::query_scalar(
            "SELECT f.name FROM notes n JOIN folders f ON f.id = n.folder_id WHERE n.id = 'n_wal'",
        )
        .fetch_one(&backup_pool)
        .await
        .unwrap();
        assert_eq!(folder_name, "Projects");

        let tag_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM note_tags nt JOIN tags t ON t.id = nt.tag_id WHERE nt.note_id = 'n_wal'",
        )
        .fetch_one(&backup_pool)
        .await
        .unwrap();
        assert_eq!(tag_count, 2);

        backup_pool.close().await;
        pool.close().await;
        let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn failed_backup_does_not_overwrite_previous_valid_backup_and_reports_error() {
        tauri::async_runtime::block_on(async {
        let (pool, dir) = setup_test_pool("backup_fail").await;
        let db_path = dir.join("memodesk.db");
        let backup_path = dir.join("memodesk.db.bak.keep");

        save_note_in_pool(
            &pool,
            AtomicNoteInput {
                id: "n_valid".into(),
                title: "Valid Backup Note".into(),
                content: "<p>Keep me</p>".into(),
                folder_id: None,
                is_pinned: 0,
                is_archived: 0,
                deleted_at: None,
                created_at: "2026-11-26T00:00:00.000Z".into(),
                updated_at: "2026-11-26T00:00:00.000Z".into(),
                tags: vec![],
            },
        )
        .await
        .unwrap();

        backup_database_at(&db_path, &backup_path).await.unwrap();
        pool.close().await;

        // Attempt backup from a missing source DB to the same target path
        let missing_db = dir.join("does_not_exist.db");
        let err = backup_database_at(&missing_db, &backup_path).await.unwrap_err();
        assert!(err.contains("does not exist"));

        // Attempt backup from a corrupt source file to the same target path
        let corrupt_db = dir.join("corrupt.db");
        fs::write(&corrupt_db, b"not a sqlite file").unwrap();
        let err2 = backup_database_at(&corrupt_db, &backup_path).await.unwrap_err();
        assert!(!err2.is_empty());

        // Verify no leftover .tmp file and previous valid backup is untouched
        assert!(!dir.join("memodesk.db.bak.keep.tmp").exists());
        let verify_opts = SqliteConnectOptions::new()
            .filename(&backup_path)
            .read_only(true);
        let backup_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(verify_opts)
            .await
            .unwrap();
        let title: String = sqlx::query_scalar("SELECT title FROM notes WHERE id = 'n_valid'")
            .fetch_one(&backup_pool)
            .await
            .unwrap();
        assert_eq!(title, "Valid Backup Note");

        backup_pool.close().await;
        let _ = fs::remove_dir_all(dir);
        });
    }
}
