export function stripHtml(html) {
  const withoutTags = String(html ?? '').replace(/<[^>]*>/g, ' ');
  const decoded = withoutTags
    .replace(/&nbsp;/gi, ' ')
    .replace(/&amp;/gi, '&')
    .replace(/&lt;/gi, '<')
    .replace(/&gt;/gi, '>')
    .replace(/&quot;/gi, '"')
    .replace(/&#39;|&#x27;/gi, "'");
  return decoded.replace(/\s+/g, ' ').trim();
}
export function makeNoteTitle(title, body = '') {
  const clean = String(title ?? '').trim();
  if (clean) return clean.slice(0, 180);
  const plain = stripHtml(body);
  return plain ? plain.slice(0, 60) : 'Untitled note';
}
export function countWords(text) {
  const normalized = String(text ?? '').trim();
  return normalized ? normalized.split(/\s+/u).length : 0;
}
export function filterNotes(notes, query, view = 'all', folderId = null) {
  const q = String(query ?? '').trim().toLocaleLowerCase();
  return notes.filter(note => {
    if (view === 'trash' && !note.deleted_at) return false;
    if (view !== 'trash' && note.deleted_at) return false;
    if (view === 'pinned' && !note.is_pinned) return false;
    if (view === 'archive' && !note.is_archived) return false;
    if (view !== 'archive' && view !== 'trash' && note.is_archived) return false;
    if (folderId && note.folder_id !== folderId) return false;
    if (!q) return true;
    const plainBody = stripHtml(note.content);
    return [note.title, plainBody, ...(note.tags || []).map(t => t.name)]
      .join(' ')
      .toLocaleLowerCase()
      .includes(q);
  }).sort((a, b) => (b.updated_at || '').localeCompare(a.updated_at || ''));
}
export function escapeHtml(value) {
  return String(value ?? '').replace(/[&<>"']/g, ch => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[ch]);
}
export function sanitizeRichHtml(html) {
  const doc = new DOMParser().parseFromString(String(html ?? ''), 'text/html');
  const allowed = new Set(['B','STRONG','I','EM','U','P','BR','DIV','UL','OL','LI','H2','H3','BLOCKQUOTE','CODE','PRE']);
  const walk = node => { for (const child of [...node.childNodes]) {
    if (child.nodeType === Node.ELEMENT_NODE) {
      if (!allowed.has(child.tagName)) { child.replaceWith(...child.childNodes); continue; }
      for (const attr of [...child.attributes]) child.removeAttribute(attr.name);
      walk(child);
    } else if (child.nodeType !== Node.TEXT_NODE) child.remove();
  }};
  walk(doc.body); return doc.body.innerHTML;
}
export function nowIso() { return new Date().toISOString(); }
export function formatNoteDate(iso) {
  if (!iso) return 'Created just now';
  const date = new Date(iso); if (Number.isNaN(date.getTime())) return 'Recently edited';
  return new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric', year: 'numeric' }).format(date);
}
