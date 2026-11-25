# MemoDesk — Phase 1 Core Notepad

MemoDesk is an offline-first Windows desktop notes workspace. This repository is the Phase 1 implementation baseline. It includes a professional three-pane UI, local note editing, autosave, folders, tags, pin/archive/trash, duplication, search, and SQLite persistence in Tauri desktop mode.

## Current implementation status

- Phase 1 frontend and database source: implemented.
- Browser preview: uses browser localStorage only as a development preview adapter.
- Desktop mode: uses Tauri 2 + Rust + `tauri-plugin-sql` + SQLite.
- Windows installer: not built in this environment because Rust/Cargo and a Windows build host are unavailable.
- Reminder features: intentionally not implemented in Phase 1; reserved for Phase 2.

## Requirements for a Windows build

Install Node.js 20+ and Rust (stable), then install the Tauri Windows prerequisites documented by Tauri 2 (Microsoft C++ Build Tools and WebView2 runtime). From this folder run:

```powershell
npm install
npm test
npm run check
npm run build
```

Tauri will generate Windows installer targets configured for NSIS and MSI. Build and test on Windows before distributing.

## Development preview

The frontend has no bundler requirement. To preview it in a browser, serve this folder using any local static server. Browser preview data is stored in localStorage and is not the production desktop storage path.

## Data model (schema version 1)

- `folders`: folder metadata.
- `notes`: note body, folder relation, pin/archive/trash flags, timestamps.
- `tags`: normalized tag names.
- `note_tags`: many-to-many relation.

SQLite database: Tauri app data database `sqlite:memodesk.db`.

## Phase 1 scope and known limitations

- Notes support basic rich-text commands (bold, italic, underline, lists, heading, quote).
- Pasted content is converted to plain text to avoid importing unsafe markup.
- Formatting sanitization uses an allowlist before persistence/rendering.
- Note restore from Trash is supported; permanent deletion is confirmation-protected.
- Folder deletion detaches notes rather than deleting them.
- Export/import, backup, calendar, tasks, floating windows, system tray, and reminders are later phases.
- The visual sort selector supports edited-date and created-date ordering.

## Testing

Pure domain logic tests run with Node's built-in test runner. SQLite/Tauri integration and Windows notification lifecycle tests require a native Tauri build environment and are not claimed as passed here.
