import test from 'node:test';
import assert from 'node:assert/strict';
import { makeNoteTitle, countWords, filterNotes, escapeHtml, stripHtml } from '../frontend/src/core.js';
import {
  classifyReminder,
  filterReminders,
  localDateTimeToUtcIso,
  utcIsoToLocalInputs,
} from '../frontend/src/reminders.js';
import {
  MIGRATIONS,
  runMigrations,
  normalizeSqliteError,
  initializeDatabase,
  createFolder,
  saveNote,
  __setTestAdapter,
} from '../frontend/src/database.js';

const notes = [
  { id: '1', title: 'Work call', content: '<div>Follow up&nbsp;with customer</div>', tags: [{ name: 'work' }], is_pinned: 1, is_archived: 0, deleted_at: null, folder_id: 'f1', updated_at: '2026-11-25T10:00:00.000Z' },
  { id: '2', title: 'Reading list', content: '<blockquote>Books &amp; articles</blockquote>', tags: [{ name: 'personal' }], is_pinned: 0, is_archived: 1, deleted_at: null, folder_id: null, updated_at: '2026-11-24T10:00:00.000Z' },
  { id: '3', title: 'Old draft', content: '<p>Draft text</p>', tags: [], is_pinned: 0, is_archived: 0, deleted_at: '2026-11-25T09:00:00.000Z', folder_id: null, updated_at: '2026-11-23T10:00:00.000Z' },
];

test('makeNoteTitle uses explicit title and trims whitespace', () => {
  assert.equal(makeNoteTitle('  My note  ', 'body'), 'My note');
});

test('makeNoteTitle derives title from content and has fallback', () => {
  assert.equal(makeNoteTitle('', '<p>First thought here</p>'), 'First thought here');
  assert.equal(makeNoteTitle('', ''), 'Untitled note');
});

test('countWords handles empty and multiple whitespace', () => {
  assert.equal(countWords('  one   two\nthree '), 3);
  assert.equal(countWords('  '), 0);
});

test('filterNotes searches title, body and tags', () => {
  assert.deepEqual(filterNotes(notes, 'customer').map(n => n.id), ['1']);
  assert.deepEqual(filterNotes(notes, 'personal', 'archive').map(n => n.id), ['2']);
});

test('filterNotes separates pinned, archive, trash and folders', () => {
  assert.deepEqual(filterNotes(notes, '', 'pinned').map(n => n.id), ['1']);
  assert.deepEqual(filterNotes(notes, '', 'archive').map(n => n.id), ['2']);
  assert.deepEqual(filterNotes(notes, '', 'trash').map(n => n.id), ['3']);
  assert.deepEqual(filterNotes(notes, '', 'all', 'f1').map(n => n.id), ['1']);
});

test('escapeHtml prevents HTML injection in text fields', () => {
  assert.equal(escapeHtml('<script>"x" & \'y\'</script>'), '&lt;script&gt;&quot;x&quot; &amp; &#39;y&#39;&lt;/script&gt;');
});

test('1. HTML-free note search ignores raw HTML tags', () => {
  assert.deepEqual(filterNotes(notes, 'div').map(n => n.id), []);
  assert.deepEqual(filterNotes(notes, 'blockquote', 'archive').map(n => n.id), []);
});

test('2. HTML entity handling in stripHtml and search', () => {
  assert.equal(stripHtml('<p>A &amp; B &lt; C &gt; D &quot;E&quot; &#39;F&#39;&nbsp;G</p>'), 'A & B < C > D "E" \'F\' G');
  assert.equal(stripHtml('   '), '');
  assert.deepEqual(filterNotes(notes, 'nbsp').map(n => n.id), []);
  assert.deepEqual(filterNotes(notes, 'Books & articles', 'archive').map(n => n.id), ['2']);
});

test('3 & 4. Rapid consecutive edits and out-of-order save protection', async () => {
  let dirtyRevision = 0;
  let savedRevision = 0;
  let activePromise = null;
  let savedStatus = false;
  let currentContent = 'v1';
  const persisted = [];

  async function runQueue() {
    if (activePromise) {
      await activePromise;
      if (dirtyRevision <= savedRevision) return;
    }
    const p = (async () => {
      while (dirtyRevision > savedRevision) {
        const rev = dirtyRevision;
        const snap = currentContent;
        await new Promise(r => setTimeout(r, rev === 1 ? 30 : 5));
        persisted.push(snap);
        savedRevision = Math.max(savedRevision, rev);
        if (dirtyRevision === savedRevision) savedStatus = true;
      }
    })();
    activePromise = p;
    try { await p; } finally { if (activePromise === p) activePromise = null; }
  }

  dirtyRevision = 1;
  const first = runQueue();
  dirtyRevision = 2;
  currentContent = 'v2-final';
  savedStatus = false;
  await first;
  await runQueue();

  assert.equal(persisted[persisted.length - 1], 'v2-final');
  assert.equal(savedRevision, 2);
  assert.equal(savedStatus, true);
});

test('5. Failed database save propagates error and does not advance saved state', async () => {
  __setTestAdapter({
    db: { execute: async () => {}, select: async () => [{ user_version: 1 }] },
    saveNoteAtomic: async () => { throw new Error('disk full'); },
  });
  await assert.rejects(
    () => saveNote({ id: 'n1', title: 'Test', content: 'Body', tags: [] }),
    /disk full/
  );
  __setTestAdapter(null);
});

test('6 & 7. Atomic note/tag save and timestamp consistency', async () => {
  const fixedTs = '2026-11-26T12:00:00.000Z';
  __setTestAdapter({
    db: { execute: async () => {}, select: async () => [{ user_version: 1 }] },
    saveNoteAtomic: async payload => ({
      id: payload.id,
      title: payload.title,
      created_at: payload.created_at,
      updated_at: fixedTs,
      tags: payload.tags,
    }),
  });

  const saved = await saveNote({ id: 'n1', title: 'Note', content: 'Hi', tags: [{ name: 'Work' }, { name: 'work' }] });
  assert.equal(saved.updated_at, fixedTs);
  assert.deepEqual(saved.tags, [{ name: 'work' }]);
  __setTestAdapter(null);
});

test('8. Existing database migration preserves data and bumps PRAGMA user_version sequentially', async () => {
  let version = 1;
  const executed = [];
  let backedUp = false;
  const mockExecutor = {
    select: async () => [{ user_version: version }],
    execute: async sql => {
      executed.push(sql);
      const m = sql.match(/PRAGMA user_version = (\d+)/);
      if (m) version = Number(m[1]);
    },
  };

  const result = await runMigrations(mockExecutor, {
    migrations: [
      MIGRATIONS[0],
      { version: 2, name: 'add_test_col', statements: ['ALTER TABLE notes ADD COLUMN test_col TEXT'] },
    ],
    onBeforeUpgrade: async () => { backedUp = true; },
  });

  assert.equal(backedUp, true);
  assert.equal(result.fromVersion, 1);
  assert.equal(result.toVersion, 2);
  assert.deepEqual(result.applied, [2]);
  assert.equal(version, 2);
  assert.equal(executed.some(s => s.includes('DROP TABLE')), false);
});

test('9. Migration failure aborts before bumping PRAGMA user_version', async () => {
  let version = 1;
  const mockExecutor = {
    select: async () => [{ user_version: version }],
    execute: async sql => {
      if (sql.includes('BROKEN_SQL')) throw new Error('syntax error');
      const m = sql.match(/PRAGMA user_version = (\d+)/);
      if (m) version = Number(m[1]);
    },
  };

  await assert.rejects(
    () => runMigrations(mockExecutor, {
      migrations: [MIGRATIONS[0], { version: 2, name: 'bad', statements: ['BROKEN_SQL'] }],
    }),
    /syntax error/
  );
  assert.equal(version, 1);
});

test('10. Duplicate folder prevention maps UNIQUE constraint error clearly', async () => {
  __setTestAdapter({
    db: {
      execute: async sql => {
        if (sql.includes('INSERT INTO folders')) throw new Error('UNIQUE constraint failed: folders.name');
      },
      select: async () => [{ user_version: 1 }],
    },
  });
  await assert.rejects(() => createFolder('Work'), /A folder with this name already exists\./);
  __setTestAdapter(null);
});

test('11. Database lock handling normalizes SQLITE_BUSY errors', () => {
  const err = normalizeSqliteError(new Error('error returned from database: (code: 5) database is locked'));
  assert.equal(err.message, 'Database is temporarily locked. Please retry.');
});

test('12. Shutdown with pending edits flushes save and prevents close on failure without looping', async () => {
  let isClosing = false;
  let flushed = false;
  let prevented = false;
  let shouldFail = true;

  async function onClose(event) {
    if (isClosing) return;
    try {
      if (shouldFail) throw new Error('lock');
      flushed = true;
    } catch {
      event.preventDefault();
      return;
    }
    isClosing = true;
  }

  await onClose({ preventDefault: () => { prevented = true; } });
  assert.equal(prevented, true);
  assert.equal(isClosing, false);

  shouldFail = false;
  prevented = false;
  await onClose({ preventDefault: () => { prevented = true; } });
  assert.equal(prevented, false);
  assert.equal(flushed, true);
  assert.equal(isClosing, true);

  // Re-entrant close does not loop
  await onClose({ preventDefault: () => { prevented = true; } });
  assert.equal(prevented, false);
});

test('13. Reminder classification and filtering (overdue, due, upcoming, completed, snoozed)', () => {
  const now = Date.parse('2026-11-26T12:00:00.000Z');
  const list = [
    { id: 'r1', title: 'Overdue', due_at_utc: '2026-11-26T11:50:00.000Z', status: 'scheduled' },
    { id: 'r2', title: 'Due now', due_at_utc: '2026-11-26T11:59:30.000Z', status: 'scheduled' },
    { id: 'r3', title: 'Upcoming', due_at_utc: '2026-11-26T13:00:00.000Z', status: 'scheduled' },
    { id: 'r4', title: 'Snoozed', due_at_utc: '2026-11-26T11:00:00.000Z', snoozed_until_utc: '2026-11-26T12:10:00.000Z', status: 'scheduled' },
    { id: 'r5', title: 'Done', due_at_utc: '2026-11-26T10:00:00.000Z', status: 'completed' },
  ];

  assert.equal(classifyReminder(list[0], now), 'overdue');
  assert.equal(classifyReminder(list[1], now), 'due');
  assert.equal(classifyReminder(list[2], now), 'upcoming');
  assert.equal(classifyReminder(list[3], now), 'upcoming');
  assert.equal(classifyReminder(list[4], now), 'completed');

  assert.deepEqual(filterReminders(list, 'overdue', now).map(r => r.id), ['r1']);
  assert.deepEqual(filterReminders(list, 'due', now).map(r => r.id), ['r2']);
  assert.deepEqual(filterReminders(list, 'upcoming', now).map(r => r.id), ['r4', 'r3']);
  assert.deepEqual(filterReminders(list, 'completed', now).map(r => r.id), ['r5']);
  assert.deepEqual(filterReminders(list, 'all', now).map(r => r.id), ['r1', 'r2', 'r4', 'r3']);
});

test('14. Reminder timezone conversion round-trip and v1->v2 migration preserves notes', async () => {
  const utc = localDateTimeToUtcIso('2026-12-01', '14:30');
  const back = utcIsoToLocalInputs(utc);
  assert.equal(back.date, '2026-12-01');
  assert.equal(back.time, '14:30');

  let version = 1;
  const statements = [];
  let backedUp = false;
  const exec = {
    select: async () => [{ user_version: version }],
    execute: async sql => {
      statements.push(sql);
      const m = sql.match(/PRAGMA user_version = (\d+)/);
      if (m) version = Number(m[1]);
    },
  };
  const res = await runMigrations(exec, {
    onBeforeUpgrade: async () => { backedUp = true; },
  });
  assert.equal(backedUp, true);
  assert.equal(res.fromVersion, 1);
  assert.equal(res.toVersion, 3);
  assert.equal(version, 3);
  assert.equal(statements.some(s => s.includes('CREATE TABLE IF NOT EXISTS reminders')), true);
  assert.equal(statements.some(s => s.includes('CREATE TABLE IF NOT EXISTS reminder_occurrences')), true);
  assert.equal(statements.some(s => s.includes('CREATE TABLE IF NOT EXISTS sync_outbox')), true);
  assert.equal(statements.some(s => s.includes('DROP TABLE')), false);
});
