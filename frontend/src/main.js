import { getCurrentWindow } from '@tauri-apps/api/window';
import { listen } from '@tauri-apps/api/event';
import { isPermissionGranted, requestPermission } from '@tauri-apps/plugin-notification';
import {
  initializeDatabase,
  getNotes,
  getFolders,
  createFolder,
  saveNote,
  removeNotePermanently,
  deleteFolder,
  getReminders,
  saveReminder,
  deleteReminder,
  snoozeReminder,
  completeReminder,
  checkDueReminders,
  getLaunchAtStartup,
  setLaunchAtStartup,
} from './database.js';
import { filterNotes, countWords, makeNoteTitle, sanitizeRichHtml, formatNoteDate, nowIso } from './core.js';
import {
  classifyReminder,
  filterReminders,
  localDateTimeToUtcIso,
  utcIsoToLocalInputs,
  getLocalTimezone,
  formatReminderDue,
} from './reminders.js';

const $ = id => document.getElementById(id);
const state = {
  notes: [],
  folders: [],
  reminders: [],
  reminderFilter: 'all',
  selectedId: null,
  view: 'all',
  folderId: null,
  query: '',
  saveTimer: null,
  dirtyRevision: 0,
  savedRevision: 0,
  activeSavePromise: null,
  sort: 'updated',
  keepInTray: localStorage.getItem('memodesk-keep-in-tray') !== 'false',
};
let isClosing = false;

const viewMeta = {
  all: ['All notes', 'Capture ideas. Keep everything in order.'],
  pinned: ['Pinned notes', 'Your most important thoughts, close at hand.'],
  archive: ['Archive', 'A quiet place for notes you want to keep.'],
  trash: ['Trash', 'Deleted notes stay here until permanently removed.'],
  reminders: ['Reminders', 'Upcoming schedules, overdue alerts, and recurring reminders.'],
};

function toast(message) {
  const el = $('toast');
  el.textContent = message;
  el.classList.add('show');
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => el.classList.remove('show'), 2400);
}

function selectedNote() {
  return state.notes.find(n => n.id === state.selectedId);
}

function escapeText(v) {
  return String(v ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

function plainText(html) {
  const el = document.createElement('div');
  el.innerHTML = html || '';
  return el.textContent || '';
}

async function refresh() {
  const [notes, folders, reminders] = await Promise.all([getNotes(), getFolders(), getReminders()]);
  state.notes = notes;
  state.folders = folders;
  state.reminders = reminders;
  if (state.selectedId && !selectedNote()) state.selectedId = null;
  renderFolders();
  renderList();
  renderAlertCenter();
  renderReminders();
  if (state.view === 'reminders') showReminderCenter();
  else if (state.selectedId) loadEditor(selectedNote());
  else showWelcome();
}

async function refreshReminders() {
  state.reminders = await getReminders();
  renderAlertCenter();
  renderReminders();
}

function renderAlertCenter() {
  const alertEl = $('alertCenter');
  const dueOrOverdue = state.reminders.filter(r => {
    const b = classifyReminder(r);
    return b === 'overdue' || b === 'due';
  });
  $('reminderCount').textContent = dueOrOverdue.length;
  if (dueOrOverdue.length === 0) {
    alertEl.classList.add('hidden');
    alertEl.innerHTML = '';
    return;
  }
  alertEl.classList.remove('hidden');
  alertEl.innerHTML = dueOrOverdue
    .slice(0, 3)
    .map(r => {
      const bucket = classifyReminder(r);
      return `<div class="alert-row" data-alert-id="${r.id}">
        <div><span class="alert-badge">${bucket === 'overdue' ? 'Overdue' : 'Due'}</span><strong>${escapeText(r.title)}</strong> <span class="reminder-meta">(${escapeText(formatReminderDue(r.snoozed_until_utc || r.due_at_utc))})</span></div>
        <div class="alert-actions">
          <button type="button" class="mini-btn" data-alert-snooze="${r.id}">Snooze 10m</button>
          <button type="button" class="mini-btn accent" data-alert-complete="${r.id}">Complete</button>
        </div>
      </div>`;
    })
    .join('');

  alertEl.querySelectorAll('[data-alert-snooze]').forEach(btn =>
    btn.addEventListener('click', async () => {
      await snoozeReminder(btn.dataset.alertSnooze, 10);
      await refreshReminders();
      toast('Reminder snoozed 10 minutes');
    })
  );
  alertEl.querySelectorAll('[data-alert-complete]').forEach(btn =>
    btn.addEventListener('click', async () => {
      await completeReminder(btn.dataset.alertComplete);
      await refreshReminders();
      toast('Reminder completed');
    })
  );
}

function renderReminders() {
  const overdue = filterReminders(state.reminders, 'overdue');
  const due = filterReminders(state.reminders, 'due');
  const upcoming = filterReminders(state.reminders, 'upcoming');
  const completed = filterReminders(state.reminders, 'completed');

  $('remOverdueCount').textContent = overdue.length;
  $('remDueCount').textContent = due.length;
  $('remUpcomingCount').textContent = upcoming.length;
  $('remCompletedCount').textContent = completed.length;

  document.querySelectorAll('[data-rem-filter]').forEach(b =>
    b.classList.toggle('active', b.dataset.remFilter === state.reminderFilter)
  );

  const visible = filterReminders(state.reminders, state.reminderFilter);
  const listEl = $('reminderList');
  if (visible.length === 0) {
    listEl.innerHTML = `<div class="empty-reminders">No reminders in this view. Click <strong>＋ New reminder</strong> to schedule one.</div>`;
    return;
  }

  listEl.innerHTML = visible
    .map(r => {
      const bucket = classifyReminder(r);
      const effectiveDue = r.snoozed_until_utc || r.due_at_utc;
      const recLabel = r.recurrence && r.recurrence !== 'never' ? ` · Repeats ${r.recurrence}` : '';
      const snoozeLabel = r.snoozed_until_utc ? ' (Snoozed)' : '';
      return `<article class="reminder-card ${bucket}" data-reminder-id="${r.id}">
        <div class="reminder-main">
          <div class="reminder-top">
            <span class="rem-pill ${bucket}">${bucket === 'due' ? 'Due now' : bucket}</span>
            <span class="rem-pill prio-${escapeText(r.priority)}">${escapeText(r.priority)}</span>
          </div>
          <strong>${escapeText(r.title)}</strong>
          ${r.description ? `<p>${escapeText(r.description)}</p>` : ''}
          <div class="reminder-meta">${escapeText(formatReminderDue(effectiveDue))}${snoozeLabel} · ${escapeText(r.timezone)}${escapeText(recLabel)}</div>
        </div>
        <div class="reminder-actions">
          ${bucket !== 'completed' ? `<button type="button" class="mini-btn" data-rem-snooze="${r.id}">Snooze 10m</button>` : ''}
          ${bucket !== 'completed' ? `<button type="button" class="mini-btn accent" data-rem-complete="${r.id}">Complete</button>` : ''}
          <button type="button" class="mini-btn" data-rem-edit="${r.id}">Edit</button>
          <button type="button" class="mini-btn danger" data-rem-delete="${r.id}">Delete</button>
        </div>
      </article>`;
    })
    .join('');

  listEl.querySelectorAll('[data-rem-snooze]').forEach(btn =>
    btn.addEventListener('click', async () => {
      await snoozeReminder(btn.dataset.remSnooze, 10);
      await refreshReminders();
      toast('Reminder snoozed 10 minutes');
    })
  );
  listEl.querySelectorAll('[data-rem-complete]').forEach(btn =>
    btn.addEventListener('click', async () => {
      await completeReminder(btn.dataset.remComplete);
      await refreshReminders();
      toast('Reminder completed');
    })
  );
  listEl.querySelectorAll('[data-rem-edit]').forEach(btn =>
    btn.addEventListener('click', () => {
      const rem = state.reminders.find(x => x.id === btn.dataset.remEdit);
      if (rem) openReminderDialog(rem);
    })
  );
  listEl.querySelectorAll('[data-rem-delete]').forEach(btn =>
    btn.addEventListener('click', async () => {
      const rem = state.reminders.find(x => x.id === btn.dataset.remDelete);
      if (rem && confirm(`Delete reminder “${rem.title}”?`)) {
        await deleteReminder(rem.id);
        await refreshReminders();
        toast('Reminder deleted');
      }
    })
  );
}

function openReminderDialog(existing = null) {
  $('reminderDialogTitle').textContent = existing ? 'Edit reminder' : 'Create reminder';
  $('reminderId').value = existing?.id || '';
  $('reminderTitle').value = existing?.title || '';
  $('reminderDescription').value = existing?.description || '';
  const local = utcIsoToLocalInputs(existing ? existing.snoozed_until_utc || existing.due_at_utc : null);
  $('reminderDate').value = local.date;
  $('reminderTime').value = local.time;
  $('reminderPriority').value = existing?.priority || 'normal';
  $('reminderRecurrence').value = existing?.recurrence || 'never';
  $('reminderDialog').showModal();
  $('reminderTitle').focus();
}

function showReminderCenter() {
  $('welcomePanel').classList.add('hidden');
  $('editor').classList.add('hidden');
  $('reminderCenter').classList.remove('hidden');
  renderReminders();
}

function renderFolders() {
  const c = $('folderList');
  c.innerHTML = state.folders.length
    ? state.folders
        .map(
          f =>
            `<button class="folder-item ${state.folderId === f.id ? 'selected' : ''}" data-folder="${f.id}"><span class="folder-dot"></span><span>${escapeText(f.name)}</span><span class="folder-more" data-delete-folder="${f.id}" title="Delete folder">···</span></button>`
        )
        .join('')
    : '<div class="empty-side">No folders yet</div>';
  c.querySelectorAll('[data-folder]').forEach(b =>
    b.addEventListener('click', async e => {
      if (e.target.closest('[data-delete-folder]')) return;
      await flushSave();
      state.folderId = b.dataset.folder;
      state.view = 'all';
      state.selectedId = null;
      updateNavigation();
      renderList();
      showWelcome();
    })
  );
  c.querySelectorAll('[data-delete-folder]').forEach(b =>
    b.addEventListener('click', async e => {
      e.stopPropagation();
      const f = state.folders.find(x => x.id === b.dataset.deleteFolder);
      if (confirm(`Delete folder “${f.name}”? Notes will remain in All notes.`)) {
        await deleteFolder(f.id);
        if (state.folderId === f.id) state.folderId = null;
        await refresh();
        toast('Folder deleted');
      }
    })
  );
}

function updateNavigation() {
  document.querySelectorAll('.nav-item[data-view]').forEach(b => b.classList.toggle('active', b.dataset.view === state.view && !state.folderId));
  document.querySelectorAll('.folder-item').forEach(b => b.classList.toggle('selected', b.dataset.folder === state.folderId));
  const m = viewMeta[state.view] || ['Folder', 'Notes in this folder.'];
  $('viewTitle').textContent = state.folderId ? state.folders.find(f => f.id === state.folderId)?.name || 'Folder' : m[0];
  $('viewSubtitle').textContent = state.folderId ? 'A focused space for related notes.' : m[1];
}

function renderList() {
  updateNavigation();
  let filtered = filterNotes(state.notes, state.query, state.view, state.folderId);
  if (state.sort === 'created') filtered = filtered.sort((a, b) => (b.created_at || '').localeCompare(a.created_at || ''));
  $('allCount').textContent = state.notes.filter(n => !n.deleted_at && !n.is_archived).length;
  $('resultCount').textContent = `${filtered.length} ${filtered.length === 1 ? 'NOTE' : 'NOTES'}`;
  $('notesList').innerHTML = filtered
    .map(n => {
      const text = plainText(n.content).replace(/\s+/g, ' ').trim();
      const tags = (n.tags || []).slice(0, 2).map(t => `<span class="mini-tag">#${escapeText(t.name)}</span>`).join('');
      return `<button class="note-card ${n.id === state.selectedId ? 'selected' : ''}" data-note="${n.id}"><div class="note-card-top"><span class="note-card-date">${escapeText(formatNoteDate(n.updated_at))}</span>${n.is_pinned ? '<span class="pin-mark">◇</span>' : ''}</div><strong>${escapeText(n.title || 'Untitled note')}</strong><p>${escapeText(text || 'No additional text')}</p><div class="note-card-bottom"><div>${tags}</div><span class="card-more">${n.is_archived ? 'ARCHIVED' : ''}</span></div></button>`;
    })
    .join('');
  $('listEmpty').classList.toggle('visible', filtered.length === 0);
  $('notesList').querySelectorAll('[data-note]').forEach(b => b.addEventListener('click', () => selectNote(b.dataset.note)));
}

function showWelcome() {
  $('reminderCenter').classList.add('hidden');
  $('welcomePanel').classList.remove('hidden');
  $('editor').classList.add('hidden');
}

function loadEditor(n) {
  if (!n) return showWelcome();
  $('reminderCenter').classList.add('hidden');
  $('welcomePanel').classList.add('hidden');
  $('editor').classList.remove('hidden');
  $('noteTitle').value = n.title || '';
  $('noteBody').innerHTML = sanitizeRichHtml(n.content || '');
  $('noteDate').textContent = `Edited ${formatNoteDate(n.updated_at)}`;
  $('pinNote').classList.toggle('toggled', !!n.is_pinned);
  $('pinNote').textContent = n.is_pinned ? '◆' : '◇';
  $('archiveNote').classList.toggle('toggled', !!n.is_archived);
  $('deleteNote').title = n.deleted_at ? 'Delete permanently' : 'Move to trash';
  $('restoreNote').classList.toggle('hidden', !n.deleted_at);
  renderTags(n.tags || []);
  updateCounts();
  setSaved();
}

async function selectNote(id) {
  await flushSave();
  state.selectedId = id;
  state.dirtyRevision = 0;
  state.savedRevision = 0;
  renderList();
  loadEditor(selectedNote());
}

async function createNote() {
  await flushSave();
  const t = nowIso();
  const n = {
    id: crypto.randomUUID(),
    title: '',
    content: '',
    folder_id: state.folderId || null,
    is_pinned: 0,
    is_archived: 0,
    deleted_at: null,
    created_at: t,
    updated_at: t,
    tags: [],
  };
  const saved = await saveNote(n);
  state.notes.unshift(saved);
  state.selectedId = saved.id;
  state.dirtyRevision = 0;
  state.savedRevision = 0;
  state.view = 'all';
  state.query = '';
  $('searchInput').value = '';
  renderList();
  loadEditor(saved);
  $('noteTitle').focus();
}

function setSaving() {
  $('saveStatus').textContent = 'Saving…';
  $('saveDot').classList.add('saving');
}

function setSaved() {
  $('saveStatus').textContent = 'Saved locally';
  $('saveDot').classList.remove('saving');
}

function updateCounts() {
  const text = plainText($('noteBody').innerHTML);
  const words = countWords(text);
  $('wordCount').textContent = `${words} ${words === 1 ? 'word' : 'words'}`;
  $('charCount').textContent = `${text.length} characters`;
}

function collectTags() {
  return [...$('tagChips').querySelectorAll('.tag-chip')].map(e => ({ name: e.dataset.tag }));
}

function scheduleSave() {
  if (!selectedNote()) return;
  state.dirtyRevision += 1;
  setSaving();
  updateCounts();
  clearTimeout(state.saveTimer);
  state.saveTimer = setTimeout(() => {
    state.saveTimer = null;
    void persistEditor();
  }, 500);
}

async function persistEditor() {
  if (state.activeSavePromise) {
    await state.activeSavePromise;
    if (state.dirtyRevision <= state.savedRevision) return;
  }

  const run = (async () => {
    while (state.dirtyRevision > state.savedRevision) {
      const current = selectedNote();
      if (!current) break;

      const targetRevision = state.dirtyRevision;
      const targetId = current.id;
      const content = sanitizeRichHtml($('noteBody').innerHTML);
      const draft = {
        ...current,
        title: makeNoteTitle($('noteTitle').value, content),
        content,
        tags: collectTags(),
      };

      const saved = await saveNote(draft);
      const i = state.notes.findIndex(x => x.id === targetId);
      if (i >= 0) {
        state.notes[i] = { ...state.notes[i], ...saved };
      }
      state.savedRevision = Math.max(state.savedRevision, targetRevision);

      if (state.dirtyRevision === state.savedRevision && state.selectedId === targetId) {
        setSaved();
        $('noteDate').textContent = `Edited ${formatNoteDate(saved.updated_at)}`;
        renderList();
      }
    }
  })();

  state.activeSavePromise = run;
  try {
    await run;
  } catch (e) {
    $('saveStatus').textContent = 'Save failed';
    toast(`Could not save: ${e.message}`);
    throw e;
  } finally {
    if (state.activeSavePromise === run) {
      state.activeSavePromise = null;
    }
  }
}

async function flushSave() {
  if (state.saveTimer) {
    clearTimeout(state.saveTimer);
    state.saveTimer = null;
  }
  if (state.activeSavePromise) {
    await state.activeSavePromise;
  }
  if (selectedNote() && state.dirtyRevision > state.savedRevision) {
    await persistEditor();
  }
}

function renderTags(tags) {
  $('tagChips').innerHTML = tags
    .map(t => `<span class="tag-chip" data-tag="${escapeText(t.name)}">#${escapeText(t.name)}<button type="button" aria-label="Remove tag">×</button></span>`)
    .join('');
  $('tagChips')
    .querySelectorAll('button')
    .forEach(b =>
      b.addEventListener('click', () => {
        b.parentElement.remove();
        scheduleSave();
      })
    );
}

function addTag(v) {
  const name = v.trim().replace(/^#/, '').toLowerCase();
  if (!name) return;
  const tags = collectTags();
  if (tags.some(t => t.name === name)) return;
  tags.push({ name });
  renderTags(tags);
  scheduleSave();
}

async function toggleField(field) {
  const n = selectedNote();
  if (!n) return;
  await flushSave();
  const updated = { ...n, [field]: n[field] ? 0 : 1, tags: collectTags() };
  const saved = await saveNote(updated);
  Object.assign(n, saved);
  loadEditor(n);
  renderList();
  toast(field === 'is_pinned' ? (n.is_pinned ? 'Note pinned' : 'Note unpinned') : n.is_archived ? 'Note archived' : 'Note restored');
}

async function moveToTrash() {
  const n = selectedNote();
  if (!n) return;
  if (!confirm(`Move “${n.title || 'Untitled note'}” to Trash?`)) return;
  await flushSave();
  n.deleted_at = nowIso();
  await saveNote(n);
  state.selectedId = null;
  await refresh();
  toast('Moved to Trash');
}

async function restoreNote() {
  const n = selectedNote();
  if (!n) return;
  n.deleted_at = null;
  await saveNote(n);
  state.selectedId = null;
  state.view = 'all';
  await refresh();
  toast('Note restored');
}

async function deletePermanently() {
  const n = selectedNote();
  if (!n) return;
  if (!confirm('Permanently delete this note? This cannot be undone.')) return;
  clearTimeout(state.saveTimer);
  state.saveTimer = null;
  state.dirtyRevision = 0;
  state.savedRevision = 0;
  await removeNotePermanently(n.id);
  state.selectedId = null;
  await refresh();
  toast('Note permanently deleted');
}

async function duplicateNote() {
  const n = selectedNote();
  if (!n) return;
  await flushSave();
  const t = nowIso();
  const copy = {
    ...n,
    id: crypto.randomUUID(),
    title: `${n.title || 'Untitled note'} (copy)`,
    is_pinned: 0,
    is_archived: 0,
    deleted_at: null,
    created_at: t,
    updated_at: t,
    tags: [...(n.tags || [])],
  };
  const saved = await saveNote(copy);
  state.notes.unshift(saved);
  state.selectedId = saved.id;
  state.dirtyRevision = 0;
  state.savedRevision = 0;
  loadEditor(saved);
  renderList();
  toast('Note duplicated');
}

function bindEvents() {
  $('newNote').addEventListener('click', createNote);
  $('emptyCreate').addEventListener('click', createNote);
  $('welcomeCreate').addEventListener('click', createNote);
  $('searchInput').addEventListener('input', e => {
    state.query = e.target.value;
    renderList();
  });
  document.querySelectorAll('.nav-item[data-view]').forEach(b =>
    b.addEventListener('click', async () => {
      await flushSave();
      state.view = b.dataset.view;
      state.folderId = null;
      state.selectedId = null;
      renderList();
      if (state.view === 'reminders') showReminderCenter();
      else showWelcome();
    })
  );
  $('newReminder').addEventListener('click', () => openReminderDialog());
  document.querySelectorAll('[data-rem-filter]').forEach(b =>
    b.addEventListener('click', () => {
      state.reminderFilter = b.dataset.remFilter;
      renderReminders();
    })
  );
  $('reminderForm').addEventListener('submit', async e => {
    if (e.submitter?.value === 'cancel') return;
    e.preventDefault();
    try {
      const dueUtc = localDateTimeToUtcIso($('reminderDate').value, $('reminderTime').value);
      await saveReminder({
        id: $('reminderId').value || crypto.randomUUID(),
        title: $('reminderTitle').value,
        description: $('reminderDescription').value,
        due_at_utc: dueUtc,
        timezone: getLocalTimezone(),
        priority: $('reminderPriority').value,
        recurrence: $('reminderRecurrence').value,
      });
      $('reminderDialog').close();
      await refreshReminders();
      toast('Reminder saved');
    } catch (err) {
      toast(err.message);
    }
  });
  $('keepInTrayToggle').checked = state.keepInTray;
  $('keepInTrayToggle').addEventListener('change', e => {
    state.keepInTray = e.target.checked;
    localStorage.setItem('memodesk-keep-in-tray', String(state.keepInTray));
  });
  $('launchStartupToggle').addEventListener('change', async e => {
    try {
      await setLaunchAtStartup(e.target.checked);
      toast(e.target.checked ? 'Launch at startup enabled' : 'Launch at startup disabled');
    } catch (err) {
      e.target.checked = !e.target.checked;
      toast(err.message);
    }
  });
  $('noteTitle').addEventListener('input', scheduleSave);
  $('noteBody').addEventListener('input', scheduleSave);
  $('noteBody').addEventListener('paste', e => {
    e.preventDefault();
    document.execCommand('insertText', false, e.clipboardData?.getData('text/plain') || '');
  });
  document.querySelectorAll('[data-command]').forEach(b => {
    b.addEventListener('mousedown', e => e.preventDefault());
    b.addEventListener('click', () => {
      $('noteBody').focus();
      document.execCommand(b.dataset.command, false, b.dataset.value || null);
      scheduleSave();
    });
  });
  $('pinNote').addEventListener('click', () => toggleField('is_pinned'));
  $('archiveNote').addEventListener('click', () => toggleField('is_archived'));
  $('deleteNote').addEventListener('click', () => (selectedNote()?.deleted_at ? deletePermanently() : moveToTrash()));
  $('restoreNote').addEventListener('click', restoreNote);
  $('duplicateNote').addEventListener('click', duplicateNote);
  $('tagInput').addEventListener('keydown', e => {
    if (e.key === 'Enter' || e.key === ',') {
      e.preventDefault();
      addTag(e.target.value);
      e.target.value = '';
    }
  });
  $('addFolder').addEventListener('click', () => {
    $('folderName').value = '';
    $('folderDialog').showModal();
    $('folderName').focus();
  });
  $('folderForm').addEventListener('submit', async e => {
    if (e.submitter?.value === 'cancel') return;
    e.preventDefault();
    try {
      await createFolder($('folderName').value);
      $('folderDialog').close();
      await refresh();
      toast('Folder created');
    } catch (err) {
      toast(err.message);
    }
  });
  $('settingsButton').addEventListener('click', () => $('settingsDialog').showModal());
  $('sortButton').addEventListener('click', () => {
    state.sort = state.sort === 'updated' ? 'created' : 'updated';
    $('sortButton').innerHTML = `${state.sort === 'updated' ? 'Recently edited' : 'Date created'} <span>⌄</span>`;
    renderList();
  });
  $('mobileMenu').addEventListener('click', () => document.querySelector('.sidebar').classList.toggle('mobile-open'));
  document.addEventListener('keydown', e => {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'n') {
      e.preventDefault();
      createNote();
    }
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
      e.preventDefault();
      $('searchInput').focus();
      $('searchInput').select();
    }
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
      e.preventDefault();
      void flushSave();
    }
    if ((e.ctrlKey || e.metaKey) && ['b', 'i', 'u'].includes(e.key.toLowerCase()) && document.activeElement === $('noteBody')) {
      e.preventDefault();
      document.execCommand({ b: 'bold', i: 'italic', u: 'underline' }[e.key.toLowerCase()]);
      scheduleSave();
    }
  });

  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'hidden') {
      void flushSave().catch(() => {});
    }
  });
  window.addEventListener('beforeunload', () => {
    if (!('__TAURI_INTERNALS__' in window)) {
      void flushSave().catch(() => {});
    }
  });
}

async function setupShutdownProtection() {
  if (!('__TAURI_INTERNALS__' in window)) return;
  const win = getCurrentWindow();
  await win.onCloseRequested(async event => {
    if (isClosing) return;
    if (state.saveTimer || state.dirtyRevision > state.savedRevision || state.activeSavePromise) {
      try {
        await flushSave();
      } catch {
        event.preventDefault();
        toast('Could not save pending changes before closing.');
        return;
      }
    }
    if (state.keepInTray) {
      event.preventDefault();
      await win.hide();
      return;
    }
    isClosing = true;
  });
}

async function setupRemindersRuntime() {
  if (!('__TAURI_INTERNALS__' in window)) return;
  try {
    const granted = await isPermissionGranted();
    if (!granted) {
      await requestPermission();
    }
  } catch {
    // Notification permission fallback handled gracefully
  }
  try {
    $('launchStartupToggle').checked = await getLaunchAtStartup();
  } catch {
    $('launchStartupToggle').checked = false;
  }
  await listen('reminders:updated', () => {
    void refreshReminders();
  });
  await checkDueReminders();
}

async function boot() {
  try {
    const mode = await initializeDatabase();
    bindEvents();
    await setupShutdownProtection();
    await setupRemindersRuntime();
    await refresh();
    if (mode.mode === 'browser-preview') toast('Browser preview — desktop build uses local SQLite');
  } catch (e) {
    console.error(e);
    document.body.innerHTML = `<main style="padding:40px;color:#fff;font-family:system-ui"><h1>MemoDesk could not start</h1><p>${escapeText(e.message)}</p></main>`;
  }
}

boot();
