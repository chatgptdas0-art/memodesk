import Database from '@tauri-apps/plugin-sql';
import { invoke } from '@tauri-apps/api/core';
import { nowIso } from './core.js';

let db;
let previewMode = false;
let testAdapter = null;
let writeChain = Promise.resolve();
const previewKey = 'memodesk-preview-v1';

export const MIGRATIONS = [
  {
    version: 1,
    name: 'initial_schema_v1',
    statements: [
      `CREATE TABLE IF NOT EXISTS folders (id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, color TEXT NOT NULL DEFAULT '#7886a5', created_at TEXT NOT NULL, updated_at TEXT NOT NULL)`,
      `CREATE TABLE IF NOT EXISTS notes (id TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT '', content TEXT NOT NULL DEFAULT '', folder_id TEXT REFERENCES folders(id) ON DELETE SET NULL, is_pinned INTEGER NOT NULL DEFAULT 0, is_archived INTEGER NOT NULL DEFAULT 0, deleted_at TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL)`,
      `CREATE TABLE IF NOT EXISTS tags (id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, created_at TEXT NOT NULL)`,
      `CREATE TABLE IF NOT EXISTS note_tags (note_id TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE, tag_id TEXT NOT NULL REFERENCES tags(id) ON DELETE CASCADE, PRIMARY KEY(note_id, tag_id))`,
      `CREATE INDEX IF NOT EXISTS idx_notes_updated ON notes(updated_at DESC)`,
      `CREATE INDEX IF NOT EXISTS idx_notes_folder ON notes(folder_id)`,
      `CREATE INDEX IF NOT EXISTS idx_notes_deleted ON notes(deleted_at)`,
    ],
  },
  {
    version: 2,
    name: 'reminders_v2',
    statements: [
      `CREATE TABLE IF NOT EXISTS reminders (id TEXT PRIMARY KEY, title TEXT NOT NULL, description TEXT NOT NULL DEFAULT '', due_at_utc TEXT NOT NULL, timezone TEXT NOT NULL DEFAULT 'UTC', priority TEXT NOT NULL DEFAULT 'normal', recurrence TEXT NOT NULL DEFAULT 'never', status TEXT NOT NULL DEFAULT 'scheduled', created_at TEXT NOT NULL, updated_at TEXT NOT NULL, completed_at TEXT, last_notified_at TEXT, snoozed_until_utc TEXT)`,
      `CREATE TABLE IF NOT EXISTS reminder_occurrences (id TEXT PRIMARY KEY, reminder_id TEXT NOT NULL REFERENCES reminders(id) ON DELETE CASCADE, scheduled_for_utc TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'pending', notified_at TEXT, snoozed_until_utc TEXT, completed_at TEXT, created_at TEXT NOT NULL, UNIQUE(reminder_id, scheduled_for_utc))`,
      `CREATE INDEX IF NOT EXISTS idx_reminders_due ON reminders(due_at_utc)`,
      `CREATE INDEX IF NOT EXISTS idx_reminders_status ON reminders(status)`,
      `CREATE INDEX IF NOT EXISTS idx_occurrences_reminder ON reminder_occurrences(reminder_id, scheduled_for_utc)`,
    ],
  },
  {
    version: 3,
    name: 'sync_foundation_v3',
    statements: [
      `CREATE TABLE IF NOT EXISTS sync_workspace (workspace_id TEXT PRIMARY KEY, local_device_id TEXT NOT NULL, last_device_sequence INTEGER NOT NULL DEFAULT 0, auto_sync_enabled INTEGER NOT NULL DEFAULT 0, schema_version INTEGER NOT NULL DEFAULT 3, created_at_utc TEXT NOT NULL, updated_at_utc TEXT NOT NULL)`,
      `CREATE TABLE IF NOT EXISTS sync_devices (device_id TEXT PRIMARY KEY, device_name TEXT NOT NULL, platform TEXT NOT NULL, last_seen_utc TEXT NOT NULL, created_at_utc TEXT NOT NULL)`,
      `CREATE TABLE IF NOT EXISTS sync_entities (entity_type TEXT NOT NULL, entity_id TEXT NOT NULL, sync_uuid TEXT NOT NULL UNIQUE, entity_revision INTEGER NOT NULL DEFAULT 1, last_synced_revision INTEGER NOT NULL DEFAULT 0, last_synced_hash TEXT, deleted_at_utc TEXT, updated_at_utc TEXT NOT NULL, PRIMARY KEY (entity_type, entity_id))`,
      `CREATE TABLE IF NOT EXISTS sync_outbox (operation_id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL REFERENCES sync_workspace(workspace_id) ON DELETE CASCADE, entity_type TEXT NOT NULL, entity_id TEXT NOT NULL, operation_type TEXT NOT NULL, origin_device_id TEXT NOT NULL, device_sequence INTEGER NOT NULL, base_revision INTEGER NOT NULL, entity_revision INTEGER NOT NULL, payload_json TEXT NOT NULL, created_at_utc TEXT NOT NULL, schema_version INTEGER NOT NULL DEFAULT 1, status TEXT NOT NULL DEFAULT 'pending', retry_count INTEGER NOT NULL DEFAULT 0, last_error TEXT, next_retry_at_utc TEXT, UNIQUE(origin_device_id, device_sequence))`,
      `CREATE TABLE IF NOT EXISTS sync_applied_ops (operation_id TEXT PRIMARY KEY, origin_device_id TEXT NOT NULL, device_sequence INTEGER NOT NULL, entity_type TEXT NOT NULL, entity_id TEXT NOT NULL, applied_at_utc TEXT NOT NULL)`,
      `CREATE TABLE IF NOT EXISTS sync_conflicts (id TEXT PRIMARY KEY, entity_type TEXT NOT NULL, entity_id TEXT NOT NULL, conflict_kind TEXT NOT NULL, local_revision INTEGER NOT NULL, remote_revision INTEGER NOT NULL, local_snapshot_json TEXT NOT NULL, remote_snapshot_json TEXT NOT NULL, remote_operation_id TEXT NOT NULL, created_at_utc TEXT NOT NULL, resolved_at_utc TEXT, resolution TEXT)`,
      `CREATE TABLE IF NOT EXISTS sync_tombstones (entity_type TEXT NOT NULL, entity_id TEXT NOT NULL, sync_uuid TEXT NOT NULL, deleted_at_utc TEXT NOT NULL, purge_after_utc TEXT NOT NULL, PRIMARY KEY (entity_type, entity_id))`,
      `CREATE TABLE IF NOT EXISTS sync_providers (provider TEXT PRIMARY KEY, connected INTEGER NOT NULL DEFAULT 0, account_label TEXT, remote_root_id TEXT, last_sync_utc TEXT, last_error TEXT, updated_at_utc TEXT NOT NULL)`,
      `CREATE TABLE IF NOT EXISTS sync_cursors (provider TEXT NOT NULL REFERENCES sync_providers(provider) ON DELETE CASCADE, cursor_key TEXT NOT NULL, cursor_value TEXT NOT NULL, updated_at_utc TEXT NOT NULL, PRIMARY KEY (provider, cursor_key))`,
      `CREATE INDEX IF NOT EXISTS idx_sync_outbox_status ON sync_outbox(status, device_sequence)`,
      `CREATE INDEX IF NOT EXISTS idx_sync_outbox_entity ON sync_outbox(entity_type, entity_id)`,
      `CREATE INDEX IF NOT EXISTS idx_sync_conflicts_open ON sync_conflicts(resolved_at_utc)`,
      `CREATE INDEX IF NOT EXISTS idx_sync_tombstones_purge ON sync_tombstones(purge_after_utc)`,
    ],
  },
];

export function __setTestAdapter(adapter) {
  testAdapter = adapter;
  db = adapter ? adapter.db : undefined;
  previewMode = false;
  writeChain = Promise.resolve();
}

function previewLoad() {
  try {
    return JSON.parse(localStorage.getItem(previewKey)) || { notes: [], folders: [] };
  } catch {
    return { notes: [], folders: [] };
  }
}

function previewSave(data) {
  localStorage.setItem(previewKey, JSON.stringify(data));
}

export function normalizeSqliteError(err, context = '') {
  const msg = String(err?.message ?? err ?? 'Unknown database error');
  const lower = msg.toLowerCase();
  if (lower.includes('database is locked') || lower.includes('sqlite_busy') || lower.includes('temporarily locked')) {
    return new Error('Database is temporarily locked. Please retry.');
  }
  if (context === 'folder' && lower.includes('unique constraint')) {
    return new Error('A folder with this name already exists.');
  }
  return err instanceof Error ? err : new Error(msg);
}

function withWriteLock(fn) {
  const next = writeChain.then(fn, fn);
  writeChain = next.catch(() => {});
  return next;
}

async function applyConnectionPragmas(executor) {
  await executor.execute('PRAGMA foreign_keys = ON');
  await executor.execute('PRAGMA journal_mode = WAL');
  await executor.execute('PRAGMA busy_timeout = 5000');
}

export async function runMigrations(executor, options = {}) {
  const migrations = options.migrations || MIGRATIONS;
  const rows = await executor.select('PRAGMA user_version');
  const currentVersion = Number(rows?.[0]?.user_version ?? 0);
  const pending = migrations
    .filter(m => m.version > currentVersion)
    .sort((a, b) => a.version - b.version);

  if (pending.length === 0) {
    return { fromVersion: currentVersion, toVersion: currentVersion, applied: [] };
  }

  const targetVersion = pending[pending.length - 1].version;
  if (currentVersion > 0 && typeof options.onBeforeUpgrade === 'function') {
    await options.onBeforeUpgrade(currentVersion, targetVersion);
  }

  const applied = [];
  for (const migration of pending) {
    for (const stmt of migration.statements) {
      await executor.execute(stmt);
    }
    await executor.execute(`PRAGMA user_version = ${Number(migration.version)}`);
    applied.push(migration.version);
  }

  return { fromVersion: currentVersion, toVersion: targetVersion, applied };
}

async function ensureDb() {
  if (testAdapter) {
    if (!db) {
      db = await testAdapter.load('sqlite:memodesk.db');
      await applyConnectionPragmas(db);
    }
    return db;
  }
  if (previewMode) return null;
  if (!db) {
    db = await Database.load('sqlite:memodesk.db');
    await applyConnectionPragmas(db);
  }
  return db;
}

async function withDbRetry(operation, context = '') {
  try {
    const conn = await ensureDb();
    return await operation(conn);
  } catch (err) {
    const msg = String(err?.message ?? err ?? '').toLowerCase();
    if (msg.includes('closed') || msg.includes('not loaded') || msg.includes('database not')) {
      db = undefined;
      try {
        const conn = await ensureDb();
        return await operation(conn);
      } catch (retryErr) {
        throw normalizeSqliteError(retryErr, context);
      }
    }
    throw normalizeSqliteError(err, context);
  }
}

export async function initializeDatabase() {
  if (!testAdapter && (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window))) {
    previewMode = true;
    return { mode: 'browser-preview' };
  }

  return withDbRetry(async conn => {
    await applyConnectionPragmas(conn);
    const v1v2Migrations = MIGRATIONS.filter(m => m.version <= 2);
    const migrationResult = await runMigrations(conn, {
      migrations: v1v2Migrations,
      onBeforeUpgrade: async (fromVer, toVer) => {
        if (testAdapter?.backup) {
          await testAdapter.backup(`v${fromVer}_to_v${toVer}`);
        } else {
          await invoke('backup_database', { reason: `v${fromVer}_to_v${toVer}` });
        }
      },
    });
    const rows = await conn.select('PRAGMA user_version');
    const curVer = Number(rows?.[0]?.user_version ?? 0);
    if (curVer < 3 && !testAdapter) {
      await invoke('backup_database', { reason: `v${curVer}_to_v3` });
      await invoke('run_sync_migration_v3');
      migrationResult.toVersion = 3;
      migrationResult.applied.push(3);
    }
    return { mode: 'sqlite', migration: migrationResult };
  });
}

export async function getFolders() {
  if (previewMode) return previewLoad().folders.sort((a, b) => a.name.localeCompare(b.name));
  return withDbRetry(conn => conn.select('SELECT * FROM folders ORDER BY name COLLATE NOCASE'));
}

export async function createFolder(name) {
  const clean = String(name).trim();
  if (!clean) throw new Error('Folder name is required.');
  const timestamp = nowIso();
  const folder = { id: crypto.randomUUID(), name: clean, color: '#7886a5', created_at: timestamp, updated_at: timestamp };
  if (previewMode) {
    const data = previewLoad();
    if (data.folders.some(f => f.name.toLowerCase() === clean.toLowerCase())) {
      throw new Error('A folder with this name already exists.');
    }
    data.folders.push(folder);
    previewSave(data);
    return folder;
  }
  return withWriteLock(async () => {
    try {
      if (testAdapter?.createFolderAtomic) {
        return await testAdapter.createFolderAtomic(folder);
      }
      if (testAdapter?.db) {
        await testAdapter.db.execute(
          'INSERT INTO folders (id,name,color,created_at,updated_at) VALUES (?,?,?,?,?)',
          [folder.id, folder.name, folder.color, folder.created_at, folder.updated_at]
        );
        return folder;
      }
      return await invoke('create_folder_atomic', {
        id: folder.id,
        name: folder.name,
        color: folder.color,
        timestamp: folder.created_at,
      });
    } catch (err) {
      throw normalizeSqliteError(err, 'folder');
    }
  });
}

export async function getNotes() {
  if (previewMode) return previewLoad().notes.map(n => ({ ...n, tags: n.tags || [] }));
  return withDbRetry(async conn => {
    const notes = await conn.select(
      `SELECT n.*, GROUP_CONCAT(t.name, '|||') AS tag_names
       FROM notes n
       LEFT JOIN note_tags nt ON nt.note_id=n.id
       LEFT JOIN tags t ON t.id=nt.tag_id
       GROUP BY n.id
       ORDER BY n.updated_at DESC`
    );
    return notes.map(n => ({
      ...n,
      tags: n.tag_names ? n.tag_names.split('|||').map(name => ({ name })) : [],
    }));
  });
}

export async function saveNote(note) {
  const timestamp = nowIso();
  const normalizedTags = [];
  const seen = new Set();
  for (const tag of note.tags || []) {
    const name = String(tag?.name ?? tag).trim().toLowerCase();
    if (name && !seen.has(name)) {
      seen.add(name);
      normalizedTags.push(name);
    }
  }

  const data = {
    ...note,
    title: String(note.title ?? '').trim() || 'Untitled note',
    content: note.content ?? '',
    folder_id: note.folder_id || null,
    is_pinned: note.is_pinned ? 1 : 0,
    is_archived: note.is_archived ? 1 : 0,
    deleted_at: note.deleted_at || null,
    created_at: note.created_at || timestamp,
    updated_at: timestamp,
    tags: normalizedTags.map(name => ({ name })),
  };

  if (previewMode) {
    const state = previewLoad();
    const i = state.notes.findIndex(n => n.id === data.id);
    if (i < 0) state.notes.unshift(data);
    else state.notes[i] = { ...state.notes[i], ...data };
    previewSave(state);
    return data;
  }

  return withWriteLock(async () => {
    try {
      const payload = {
        id: data.id,
        title: data.title,
        content: data.content,
        folder_id: data.folder_id,
        is_pinned: data.is_pinned,
        is_archived: data.is_archived,
        deleted_at: data.deleted_at,
        created_at: data.created_at,
        updated_at: data.updated_at,
        tags: normalizedTags,
      };
      const result = testAdapter?.saveNoteAtomic
        ? await testAdapter.saveNoteAtomic(payload)
        : await invoke('save_note_atomic', { note: payload });
      return {
        ...data,
        title: result.title,
        created_at: result.created_at,
        updated_at: result.updated_at,
        tags: (result.tags || []).map(name => ({ name })),
      };
    } catch (err) {
      throw normalizeSqliteError(err, 'note');
    }
  });
}

export async function removeNotePermanently(id) {
  if (previewMode) {
    const d = previewLoad();
    d.notes = d.notes.filter(n => n.id !== id);
    previewSave(d);
    return;
  }
  return withWriteLock(async () => {
    try {
      if (testAdapter?.deleteNotePermanentlyAtomic) {
        await testAdapter.deleteNotePermanentlyAtomic(id);
        return;
      }
      await invoke('delete_note_permanently_atomic', { id });
    } catch (err) {
      throw normalizeSqliteError(err, 'note');
    }
  });
}

export async function deleteFolder(id) {
  if (previewMode) {
    const d = previewLoad();
    d.folders = d.folders.filter(f => f.id !== id);
    d.notes = d.notes.map(n => (n.folder_id === id ? { ...n, folder_id: null } : n));
    previewSave(d);
    return;
  }
  return withWriteLock(async () => {
    try {
      if (testAdapter?.deleteFolderAtomic) {
        await testAdapter.deleteFolderAtomic(id);
        return;
      }
      await invoke('delete_folder_atomic', { id });
    } catch (err) {
      throw normalizeSqliteError(err, 'folder');
    }
  });
}

function previewLoadReminders() {
  const data = previewLoad();
  return Array.isArray(data.reminders) ? data.reminders : [];
}

function previewSaveReminders(reminders) {
  const data = previewLoad();
  data.reminders = reminders;
  previewSave(data);
}

export async function getReminders() {
  if (previewMode) {
    return previewLoadReminders().sort((a, b) =>
      (a.snoozed_until_utc || a.due_at_utc).localeCompare(b.snoozed_until_utc || b.due_at_utc)
    );
  }
  return invoke('list_reminders');
}

export async function saveReminder(reminder) {
  if (previewMode) {
    const list = previewLoadReminders();
    const ts = nowIso();
    const rec = {
      id: reminder.id || crypto.randomUUID(),
      title: String(reminder.title ?? '').trim(),
      description: String(reminder.description ?? '').trim(),
      due_at_utc: reminder.due_at_utc,
      timezone: reminder.timezone || 'UTC',
      priority: reminder.priority || 'normal',
      recurrence: reminder.recurrence || 'never',
      status: new Date(reminder.due_at_utc).getTime() <= Date.now() ? 'overdue' : 'scheduled',
      created_at: reminder.created_at || ts,
      updated_at: ts,
      completed_at: null,
      last_notified_at: null,
      snoozed_until_utc: null,
    };
    const idx = list.findIndex(r => r.id === rec.id);
    if (idx < 0) list.push(rec);
    else list[idx] = { ...list[idx], ...rec };
    previewSaveReminders(list);
    return rec;
  }
  return withWriteLock(() => invoke('save_reminder', { reminder }));
}

export async function deleteReminder(id) {
  if (previewMode) {
    previewSaveReminders(previewLoadReminders().filter(r => r.id !== id));
    return;
  }
  return withWriteLock(() => invoke('delete_reminder', { id }));
}

export async function snoozeReminder(id, minutes = 10) {
  if (previewMode) {
    const list = previewLoadReminders();
    const idx = list.findIndex(r => r.id === id);
    if (idx >= 0) {
      list[idx].snoozed_until_utc = new Date(Date.now() + minutes * 60000).toISOString();
      list[idx].status = 'scheduled';
      list[idx].updated_at = nowIso();
      previewSaveReminders(list);
      return list[idx];
    }
    throw new Error('Reminder not found.');
  }
  return withWriteLock(() => invoke('snooze_reminder', { id, minutes }));
}

export async function completeReminder(id) {
  if (previewMode) {
    const list = previewLoadReminders();
    const idx = list.findIndex(r => r.id === id);
    if (idx >= 0) {
      list[idx].status = 'completed';
      list[idx].completed_at = nowIso();
      list[idx].updated_at = nowIso();
      previewSaveReminders(list);
      return list[idx];
    }
    throw new Error('Reminder not found.');
  }
  return withWriteLock(() => invoke('complete_reminder', { id }));
}

export async function checkDueReminders() {
  if (previewMode) return { newly_notified: [], overdue_count: 0 };
  return invoke('check_due_reminders');
}

export async function getLaunchAtStartup() {
  if (previewMode) return false;
  return invoke('get_launch_at_startup');
}

export async function setLaunchAtStartup(enabled) {
  if (previewMode) return false;
  return invoke('set_launch_at_startup', { enabled: !!enabled });
}
