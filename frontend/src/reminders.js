export function classifyReminder(reminder, nowMs = Date.now()) {
  if (!reminder) return 'upcoming';
  if (reminder.status === 'completed') return 'completed';
  const effectiveIso = reminder.snoozed_until_utc || reminder.due_at_utc;
  const dueMs = new Date(effectiveIso).getTime();
  if (Number.isNaN(dueMs)) return 'upcoming';
  const diff = nowMs - dueMs;
  if (diff > 60_000) return 'overdue';
  if (diff >= 0) return 'due';
  return 'upcoming';
}

export function filterReminders(reminders, filter = 'all', nowMs = Date.now()) {
  const list = Array.isArray(reminders) ? reminders : [];
  return list
    .filter(r => {
      const bucket = classifyReminder(r, nowMs);
      if (filter === 'all') return bucket !== 'completed';
      return bucket === filter;
    })
    .sort((a, b) => {
      const aTime = a.snoozed_until_utc || a.due_at_utc || '';
      const bTime = b.snoozed_until_utc || b.due_at_utc || '';
      return aTime.localeCompare(bTime);
    });
}

export function localDateTimeToUtcIso(dateStr, timeStr) {
  if (!dateStr || !timeStr) {
    throw new Error('Date and time are required.');
  }
  const local = new Date(`${dateStr}T${timeStr}`);
  if (Number.isNaN(local.getTime())) {
    throw new Error('Invalid date or time.');
  }
  return local.toISOString();
}

export function utcIsoToLocalInputs(iso) {
  const d = iso ? new Date(iso) : new Date(Date.now() + 3600_000);
  const valid = Number.isNaN(d.getTime()) ? new Date(Date.now() + 3600_000) : d;
  const pad = n => String(n).padStart(2, '0');
  return {
    date: `${valid.getFullYear()}-${pad(valid.getMonth() + 1)}-${pad(valid.getDate())}`,
    time: `${pad(valid.getHours())}:${pad(valid.getMinutes())}`,
  };
}

export function getLocalTimezone() {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
  } catch {
    return 'UTC';
  }
}

export function formatReminderDue(iso) {
  if (!iso) return '';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return new Intl.DateTimeFormat(undefined, {
    month: 'short',
    day: 'numeric',
    year: 'numeric',
    hour: 'numeric',
    minute: '2-digit',
  }).format(d);
}
