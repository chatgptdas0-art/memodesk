use chrono::{DateTime, Datelike, Duration as ChronoDuration, NaiveDate, TimeZone, Timelike, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};
use std::path::Path;
use tauri::{AppHandle, Emitter, Runtime};
use tauri_plugin_notification::NotificationExt;

use crate::{format_sqlite_error, open_sqlite_pool, resolve_db_path};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReminderRecord {
    pub id: String,
    pub title: String,
    pub description: String,
    pub due_at_utc: String,
    pub timezone: String,
    pub priority: String,
    pub recurrence: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    pub completed_at: Option<String>,
    pub last_notified_at: Option<String>,
    pub snoozed_until_utc: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ReminderInput {
    pub id: String,
    pub title: String,
    pub description: String,
    pub due_at_utc: String,
    pub timezone: String,
    pub priority: String,
    pub recurrence: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DueCheckResult {
    pub newly_notified: Vec<ReminderRecord>,
    pub overdue_count: usize,
}

pub fn normalize_priority(raw: &str) -> Result<String, String> {
    match raw.trim().to_lowercase().as_str() {
        "low" => Ok("low".into()),
        "normal" | "" => Ok("normal".into()),
        "high" => Ok("high".into()),
        other => Err(format!("Invalid priority: {other}")),
    }
}

pub fn normalize_recurrence(raw: &str) -> Result<String, String> {
    match raw.trim().to_lowercase().as_str() {
        "never" | "" => Ok("never".into()),
        "daily" => Ok("daily".into()),
        "weekly" => Ok("weekly".into()),
        "monthly" => Ok("monthly".into()),
        other => Err(format!("Invalid recurrence: {other}")),
    }
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let (next_y, next_m) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    NaiveDate::from_ymd_opt(next_y, next_m, 1)
        .and_then(|d| d.pred_opt())
        .map(|d| d.day())
        .unwrap_or(28)
}

pub fn compute_next_occurrence_utc(
    current_due_utc: &str,
    recurrence: &str,
    now_utc: DateTime<Utc>,
) -> Result<Option<String>, String> {
    let rec = normalize_recurrence(recurrence)?;
    if rec == "never" {
        return Ok(None);
    }
    let mut dt = DateTime::parse_from_rfc3339(current_due_utc)
        .map_err(|e| format!("Invalid due_at_utc timestamp: {e}"))?
        .with_timezone(&Utc);

    loop {
        dt = match rec.as_str() {
            "daily" => dt + ChronoDuration::days(1),
            "weekly" => dt + ChronoDuration::weeks(7 / 7), // 1 week = 7 days
            "monthly" => {
                let (y, m) = if dt.month() == 12 {
                    (dt.year() + 1, 1)
                } else {
                    (dt.year(), dt.month() + 1)
                };
                let max_day = days_in_month(y, m);
                let day = dt.day().min(max_day);
                let naive = NaiveDate::from_ymd_opt(y, m, day)
                    .ok_or_else(|| "Invalid monthly recurrence date".to_string())?
                    .and_hms_nano_opt(dt.hour(), dt.minute(), dt.second(), dt.nanosecond())
                    .ok_or_else(|| "Invalid monthly recurrence time".to_string())?;
                Utc.from_utc_datetime(&naive)
            }
            _ => return Ok(None),
        };
        if dt > now_utc {
            break;
        }
    }

    Ok(Some(dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)))
}

fn row_to_reminder(row: &sqlx::sqlite::SqliteRow) -> Result<ReminderRecord, String> {
    Ok(ReminderRecord {
        id: row.try_get("id").map_err(|e| format_sqlite_error(&e))?,
        title: row.try_get("title").map_err(|e| format_sqlite_error(&e))?,
        description: row.try_get("description").map_err(|e| format_sqlite_error(&e))?,
        due_at_utc: row.try_get("due_at_utc").map_err(|e| format_sqlite_error(&e))?,
        timezone: row.try_get("timezone").map_err(|e| format_sqlite_error(&e))?,
        priority: row.try_get("priority").map_err(|e| format_sqlite_error(&e))?,
        recurrence: row.try_get("recurrence").map_err(|e| format_sqlite_error(&e))?,
        status: row.try_get("status").map_err(|e| format_sqlite_error(&e))?,
        created_at: row.try_get("created_at").map_err(|e| format_sqlite_error(&e))?,
        updated_at: row.try_get("updated_at").map_err(|e| format_sqlite_error(&e))?,
        completed_at: row.try_get("completed_at").map_err(|e| format_sqlite_error(&e))?,
        last_notified_at: row.try_get("last_notified_at").map_err(|e| format_sqlite_error(&e))?,
        snoozed_until_utc: row.try_get("snoozed_until_utc").map_err(|e| format_sqlite_error(&e))?,
    })
}

pub async fn ensure_reminder_schema(pool: &SqlitePool) -> Result<(), String> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS reminders (
            id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            description TEXT NOT NULL DEFAULT '',
            due_at_utc TEXT NOT NULL,
            timezone TEXT NOT NULL DEFAULT 'UTC',
            priority TEXT NOT NULL DEFAULT 'normal',
            recurrence TEXT NOT NULL DEFAULT 'never',
            status TEXT NOT NULL DEFAULT 'scheduled',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            completed_at TEXT,
            last_notified_at TEXT,
            snoozed_until_utc TEXT
        )",
    )
    .execute(pool)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS reminder_occurrences (
            id TEXT PRIMARY KEY,
            reminder_id TEXT NOT NULL REFERENCES reminders(id) ON DELETE CASCADE,
            scheduled_for_utc TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'pending',
            notified_at TEXT,
            snoozed_until_utc TEXT,
            completed_at TEXT,
            created_at TEXT NOT NULL,
            UNIQUE(reminder_id, scheduled_for_utc)
        )",
    )
    .execute(pool)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    sqlx::query("CREATE INDEX IF NOT EXISTS idx_reminders_due ON reminders(due_at_utc)")
        .execute(pool)
        .await
        .map_err(|e| format_sqlite_error(&e))?;
    sqlx::query("CREATE INDEX IF NOT EXISTS idx_reminders_status ON reminders(status)")
        .execute(pool)
        .await
        .map_err(|e| format_sqlite_error(&e))?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_occurrences_reminder ON reminder_occurrences(reminder_id, scheduled_for_utc)",
    )
    .execute(pool)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    Ok(())
}

pub async fn list_reminders_in_pool(pool: &SqlitePool) -> Result<Vec<ReminderRecord>, String> {
    let rows = sqlx::query(
        "SELECT * FROM reminders ORDER BY CASE WHEN status = 'completed' THEN 1 ELSE 0 END, COALESCE(snoozed_until_utc, due_at_utc) ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        out.push(row_to_reminder(row)?);
    }
    Ok(out)
}

pub async fn save_reminder_in_pool(
    pool: &SqlitePool,
    input: ReminderInput,
    now_utc: DateTime<Utc>,
) -> Result<ReminderRecord, String> {
    let title = input.title.trim().to_string();
    if title.is_empty() {
        return Err("Reminder title is required.".into());
    }
    let priority = normalize_priority(&input.priority)?;
    let recurrence = normalize_recurrence(&input.recurrence)?;
    let parsed_due = DateTime::parse_from_rfc3339(&input.due_at_utc)
        .map_err(|e| format!("Invalid due date/time: {e}"))?
        .with_timezone(&Utc);
    let due_utc = parsed_due.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let now_iso = now_utc.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let timezone: String = if input.timezone.trim().is_empty() {
        "UTC".into()
    } else {
        input.timezone.trim().into()
    };
    let status = if parsed_due <= now_utc { "overdue" } else { "scheduled" };

    let mut tx = pool.begin().await.map_err(|e| format_sqlite_error(&e))?;

    sqlx::query(
        "INSERT INTO reminders (id, title, description, due_at_utc, timezone, priority, recurrence, status, created_at, updated_at, completed_at, last_notified_at, snoozed_until_utc)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, NULL, NULL, NULL)
         ON CONFLICT(id) DO UPDATE SET
           title = excluded.title,
           description = excluded.description,
           due_at_utc = excluded.due_at_utc,
           timezone = excluded.timezone,
           priority = excluded.priority,
           recurrence = excluded.recurrence,
           status = excluded.status,
           updated_at = excluded.updated_at,
           completed_at = NULL,
           snoozed_until_utc = NULL",
    )
    .bind(&input.id)
    .bind(&title)
    .bind(input.description.trim())
    .bind(&due_utc)
    .bind(&timezone)
    .bind(&priority)
    .bind(&recurrence)
    .bind(status)
    .bind(&now_iso)
    .execute(&mut *tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    let occ_id = format!("occ-{}-{}", input.id, due_utc);
    sqlx::query(
        "INSERT OR IGNORE INTO reminder_occurrences (id, reminder_id, scheduled_for_utc, status, created_at)
         VALUES (?1, ?2, ?3, 'pending', ?4)",
    )
    .bind(&occ_id)
    .bind(&input.id)
    .bind(&due_utc)
    .bind(&now_iso)
    .execute(&mut *tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    let row = sqlx::query("SELECT * FROM reminders WHERE id = ?1")
        .bind(&input.id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;
    let record = row_to_reminder(&row)?;
    let rem_payload = serde_json::to_value(&record).map_err(|e| e.to_string())?;
    crate::sync::enqueue_operation_in_tx(&mut tx, "reminder", &record.id, "upsert", rem_payload, now_utc).await?;

    tx.commit().await.map_err(|e| format_sqlite_error(&e))?;
    Ok(record)
}

pub async fn delete_reminder_in_pool(pool: &SqlitePool, id: &str) -> Result<(), String> {
    let mut tx = pool.begin().await.map_err(|e| format_sqlite_error(&e))?;
    sqlx::query("DELETE FROM reminders WHERE id = ?1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;
    crate::sync::enqueue_operation_in_tx(
        &mut tx,
        "reminder",
        id,
        "delete",
        serde_json::json!({ "id": id }),
        Utc::now(),
    )
    .await?;
    tx.commit().await.map_err(|e| format_sqlite_error(&e))?;
    Ok(())
}

pub async fn snooze_reminder_in_pool(
    pool: &SqlitePool,
    id: &str,
    minutes: i64,
    now_utc: DateTime<Utc>,
) -> Result<ReminderRecord, String> {
    if minutes <= 0 {
        return Err("Snooze duration must be positive.".into());
    }
    let snooze_until = (now_utc + ChronoDuration::minutes(minutes))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let now_iso = now_utc.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

    let mut tx = pool.begin().await.map_err(|e| format_sqlite_error(&e))?;

    let existing = sqlx::query("SELECT * FROM reminders WHERE id = ?1")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?
        .ok_or_else(|| "Reminder not found.".to_string())?;
    let rec = row_to_reminder(&existing)?;
    let prev_effective = rec.snoozed_until_utc.clone().unwrap_or(rec.due_at_utc.clone());

    sqlx::query(
        "UPDATE reminders SET snoozed_until_utc = ?1, status = 'scheduled', updated_at = ?2 WHERE id = ?3",
    )
    .bind(&snooze_until)
    .bind(&now_iso)
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    sqlx::query(
        "UPDATE reminder_occurrences SET status = 'snoozed', snoozed_until_utc = ?1
         WHERE reminder_id = ?2 AND scheduled_for_utc = ?3",
    )
    .bind(&snooze_until)
    .bind(id)
    .bind(&prev_effective)
    .execute(&mut *tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    let occ_id = format!("occ-{}-{}", id, snooze_until);
    sqlx::query(
        "INSERT OR IGNORE INTO reminder_occurrences (id, reminder_id, scheduled_for_utc, status, created_at)
         VALUES (?1, ?2, ?3, 'pending', ?4)",
    )
    .bind(&occ_id)
    .bind(id)
    .bind(&snooze_until)
    .bind(&now_iso)
    .execute(&mut *tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    let updated = sqlx::query("SELECT * FROM reminders WHERE id = ?1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;
    let out = row_to_reminder(&updated)?;
    let rem_payload = serde_json::to_value(&out).map_err(|e| e.to_string())?;
    crate::sync::enqueue_operation_in_tx(&mut tx, "reminder", &out.id, "upsert", rem_payload, now_utc).await?;

    tx.commit().await.map_err(|e| format_sqlite_error(&e))?;
    Ok(out)
}

pub async fn complete_reminder_in_pool(
    pool: &SqlitePool,
    id: &str,
    now_utc: DateTime<Utc>,
) -> Result<ReminderRecord, String> {
    let now_iso = now_utc.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut tx = pool.begin().await.map_err(|e| format_sqlite_error(&e))?;

    let existing = sqlx::query("SELECT * FROM reminders WHERE id = ?1")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?
        .ok_or_else(|| "Reminder not found.".to_string())?;
    let rec = row_to_reminder(&existing)?;
    let active_sched = rec.snoozed_until_utc.clone().unwrap_or(rec.due_at_utc.clone());

    sqlx::query(
        "UPDATE reminder_occurrences SET status = 'completed', completed_at = ?1
         WHERE reminder_id = ?2 AND scheduled_for_utc = ?3",
    )
    .bind(&now_iso)
    .bind(id)
    .bind(&active_sched)
    .execute(&mut *tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    if let Some(next_due) = compute_next_occurrence_utc(&rec.due_at_utc, &rec.recurrence, now_utc)? {
        sqlx::query(
            "UPDATE reminders SET due_at_utc = ?1, status = 'scheduled', snoozed_until_utc = NULL, completed_at = NULL, updated_at = ?2 WHERE id = ?3",
        )
        .bind(&next_due)
        .bind(&now_iso)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;

        let occ_id = format!("occ-{}-{}", id, next_due);
        sqlx::query(
            "INSERT OR IGNORE INTO reminder_occurrences (id, reminder_id, scheduled_for_utc, status, created_at)
             VALUES (?1, ?2, ?3, 'pending', ?4)",
        )
        .bind(&occ_id)
        .bind(id)
        .bind(&next_due)
        .bind(&now_iso)
        .execute(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;
    } else {
        sqlx::query(
            "UPDATE reminders SET status = 'completed', completed_at = ?1, snoozed_until_utc = NULL, updated_at = ?1 WHERE id = ?2",
        )
        .bind(&now_iso)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;
    }

    let updated = sqlx::query("SELECT * FROM reminders WHERE id = ?1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;
    let out = row_to_reminder(&updated)?;
    let rem_payload = serde_json::to_value(&out).map_err(|e| e.to_string())?;
    crate::sync::enqueue_operation_in_tx(&mut tx, "reminder", &out.id, "upsert", rem_payload, now_utc).await?;

    tx.commit().await.map_err(|e| format_sqlite_error(&e))?;
    Ok(out)
}

pub async fn process_due_reminders_in_pool(
    pool: &SqlitePool,
    now_utc: DateTime<Utc>,
) -> Result<DueCheckResult, String> {
    let now_iso = now_utc.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut tx = pool.begin().await.map_err(|e| format_sqlite_error(&e))?;

    let rows = sqlx::query(
        "SELECT * FROM reminders
         WHERE status IN ('scheduled', 'overdue', 'notified')
           AND COALESCE(snoozed_until_utc, due_at_utc) <= ?1",
    )
    .bind(&now_iso)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| format_sqlite_error(&e))?;

    let mut newly_notified = Vec::new();
    let mut overdue_count = 0usize;

    for row in &rows {
        let rec = row_to_reminder(row)?;
        let effective_due = rec.snoozed_until_utc.clone().unwrap_or(rec.due_at_utc.clone());
        let due_dt = DateTime::parse_from_rfc3339(&effective_due)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or(now_utc);
        let is_overdue = (now_utc - due_dt) > ChronoDuration::seconds(60);
        let target_status = if is_overdue { "overdue" } else { "notified" };
        if is_overdue {
            overdue_count += 1;
        }

        let occ_id = format!("occ-{}-{}", rec.id, effective_due);
        sqlx::query(
            "INSERT OR IGNORE INTO reminder_occurrences (id, reminder_id, scheduled_for_utc, status, created_at)
             VALUES (?1, ?2, ?3, 'pending', ?4)",
        )
        .bind(&occ_id)
        .bind(&rec.id)
        .bind(&effective_due)
        .bind(&now_iso)
        .execute(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;

        let existing_notified: Option<String> = sqlx::query_scalar(
            "SELECT notified_at FROM reminder_occurrences WHERE reminder_id = ?1 AND scheduled_for_utc = ?2",
        )
        .bind(&rec.id)
        .bind(&effective_due)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| format_sqlite_error(&e))?;

        if existing_notified.is_none() {
            sqlx::query(
                "UPDATE reminder_occurrences SET notified_at = ?1, status = 'notified'
                 WHERE reminder_id = ?2 AND scheduled_for_utc = ?3",
            )
            .bind(&now_iso)
            .bind(&rec.id)
            .bind(&effective_due)
            .execute(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;

            sqlx::query(
                "UPDATE reminders SET last_notified_at = ?1, status = ?2, updated_at = ?1 WHERE id = ?3",
            )
            .bind(&now_iso)
            .bind(target_status)
            .bind(&rec.id)
            .execute(&mut *tx)
            .await
            .map_err(|e| format_sqlite_error(&e))?;

            let mut updated_rec = rec.clone();
            updated_rec.last_notified_at = Some(now_iso.clone());
            updated_rec.status = target_status.to_string();
            newly_notified.push(updated_rec);
        } else if rec.status != target_status && is_overdue {
            sqlx::query("UPDATE reminders SET status = 'overdue', updated_at = ?1 WHERE id = ?2")
                .bind(&now_iso)
                .bind(&rec.id)
                .execute(&mut *tx)
                .await
                .map_err(|e| format_sqlite_error(&e))?;
        }
    }

    tx.commit().await.map_err(|e| format_sqlite_error(&e))?;
    Ok(DueCheckResult {
        newly_notified,
        overdue_count,
    })
}

async fn with_reminder_pool<F, Fut, T>(db_path: &Path, f: F) -> Result<T, String>
where
    F: FnOnce(SqlitePool) -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    let pool = open_sqlite_pool(db_path).await?;
    ensure_reminder_schema(&pool).await?;
    let res = f(pool.clone()).await;
    pool.close().await;
    res
}

pub async fn run_due_check_and_notify<R: Runtime>(app: &AppHandle<R>) -> Result<DueCheckResult, String> {
    let db_path = resolve_db_path(app)?;
    if !db_path.exists() {
        return Ok(DueCheckResult {
            newly_notified: vec![],
            overdue_count: 0,
        });
    }
    let result = with_reminder_pool(&db_path, |pool| async move {
        process_due_reminders_in_pool(&pool, Utc::now()).await
    })
    .await?;

    for rem in &result.newly_notified {
        let body = if rem.description.is_empty() {
            format!("Reminder due ({} priority)", rem.priority)
        } else {
            rem.description.clone()
        };
        let _ = app
            .notification()
            .builder()
            .title(format!("MemoDesk: {}", rem.title))
            .body(body)
            .show();
    }

    if !result.newly_notified.is_empty() {
        let _ = app.emit("reminders:updated", &result);
    }

    Ok(result)
}

pub fn spawn_reminder_scheduler<R: Runtime>(app: AppHandle<R>) {
    std::thread::spawn(move || loop {
        let _ = tauri::async_runtime::block_on(run_due_check_and_notify(&app));
        std::thread::sleep(std::time::Duration::from_secs(15));
    });
}

#[tauri::command]
pub async fn list_reminders<R: Runtime>(app: AppHandle<R>) -> Result<Vec<ReminderRecord>, String> {
    let db_path = resolve_db_path(&app)?;
    with_reminder_pool(&db_path, |pool| async move {
        let _ = process_due_reminders_in_pool(&pool, Utc::now()).await;
        list_reminders_in_pool(&pool).await
    })
    .await
}

#[tauri::command]
pub async fn save_reminder<R: Runtime>(
    app: AppHandle<R>,
    reminder: ReminderInput,
) -> Result<ReminderRecord, String> {
    let db_path = resolve_db_path(&app)?;
    with_reminder_pool(&db_path, |pool| async move {
        save_reminder_in_pool(&pool, reminder, Utc::now()).await
    })
    .await
}

#[tauri::command]
pub async fn delete_reminder<R: Runtime>(app: AppHandle<R>, id: String) -> Result<(), String> {
    let db_path = resolve_db_path(&app)?;
    with_reminder_pool(&db_path, |pool| async move {
        delete_reminder_in_pool(&pool, &id).await
    })
    .await
}

#[tauri::command]
pub async fn snooze_reminder<R: Runtime>(
    app: AppHandle<R>,
    id: String,
    minutes: i64,
) -> Result<ReminderRecord, String> {
    let db_path = resolve_db_path(&app)?;
    with_reminder_pool(&db_path, |pool| async move {
        snooze_reminder_in_pool(&pool, &id, minutes, Utc::now()).await
    })
    .await
}

#[tauri::command]
pub async fn complete_reminder<R: Runtime>(
    app: AppHandle<R>,
    id: String,
) -> Result<ReminderRecord, String> {
    let db_path = resolve_db_path(&app)?;
    with_reminder_pool(&db_path, |pool| async move {
        complete_reminder_in_pool(&pool, &id, Utc::now()).await
    })
    .await
}

#[tauri::command]
pub async fn check_due_reminders<R: Runtime>(app: AppHandle<R>) -> Result<DueCheckResult, String> {
    run_due_check_and_notify(&app).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    async fn setup_reminder_pool(name: &str) -> (SqlitePool, PathBuf) {
        let mut dir = std::env::temp_dir();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        dir.push(format!("memodesk_rem_{name}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("memodesk.db");
        let pool = open_sqlite_pool(&db_path).await.unwrap();
        ensure_reminder_schema(&pool).await.unwrap();
        (pool, dir)
    }

    #[test]
    fn reminder_crud_snooze_and_duplicate_notification_prevention() {
        tauri::async_runtime::block_on(async {
            let (pool, dir) = setup_reminder_pool("crud_dup").await;
            let t0 = DateTime::parse_from_rfc3339("2026-11-26T10:00:00Z").unwrap().with_timezone(&Utc);
            let due = "2026-11-26T10:05:00.000Z".to_string();

            let created = save_reminder_in_pool(
                &pool,
                ReminderInput {
                    id: "r1".into(),
                    title: "Standup".into(),
                    description: "Daily sync".into(),
                    due_at_utc: due.clone(),
                    timezone: "America/New_York".into(),
                    priority: "high".into(),
                    recurrence: "daily".into(),
                },
                t0,
            )
            .await
            .unwrap();
            assert_eq!(created.status, "scheduled");

            // Simulate wake/tick 10 minutes past due
            let t_past = DateTime::parse_from_rfc3339("2026-11-26T10:15:00Z").unwrap().with_timezone(&Utc);
            let first = process_due_reminders_in_pool(&pool, t_past).await.unwrap();
            assert_eq!(first.newly_notified.len(), 1);
            assert_eq!(first.overdue_count, 1);

            // Second tick / restart must NOT fire duplicate notification!
            let second = process_due_reminders_in_pool(&pool, t_past + ChronoDuration::minutes(1)).await.unwrap();
            assert_eq!(second.newly_notified.len(), 0);
            assert_eq!(second.overdue_count, 1);

            // Snooze 10 minutes
            let snoozed = snooze_reminder_in_pool(&pool, "r1", 10, t_past).await.unwrap();
            assert_eq!(snoozed.status, "scheduled");
            assert!(snoozed.snoozed_until_utc.is_some());

            // Complete recurring daily reminder -> advances due_at_utc to next day
            let completed = complete_reminder_in_pool(&pool, "r1", t_past).await.unwrap();
            assert_eq!(completed.status, "scheduled");
            assert_eq!(completed.due_at_utc, "2026-11-27T10:05:00.000Z");

            // Delete reminder
            delete_reminder_in_pool(&pool, "r1").await.unwrap();
            assert!(list_reminders_in_pool(&pool).await.unwrap().is_empty());

            pool.close().await;
            let _ = fs::remove_dir_all(dir);
        });
    }

    #[test]
    fn monthly_recurrence_clamps_end_of_month_and_weekly_advances() {
        let now = DateTime::parse_from_rfc3339("2026-01-31T09:00:00Z").unwrap().with_timezone(&Utc);
        let next_month = compute_next_occurrence_utc("2026-01-31T09:00:00.000Z", "monthly", now).unwrap().unwrap();
        assert_eq!(next_month, "2026-02-28T09:00:00.000Z");

        let next_week = compute_next_occurrence_utc("2026-01-31T09:00:00.000Z", "weekly", now).unwrap().unwrap();
        assert_eq!(next_week, "2026-02-07T09:00:00.000Z");
    }
}
