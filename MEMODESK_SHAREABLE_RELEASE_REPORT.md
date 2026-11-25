# MEMODESK v1.1.0 — SHAREABLE WINDOWS RELEASE REPORT

**Date:** 2026-11-26  
**Role:** Senior Software Architect & Lead Developer  
**Target OS:** Windows 10/11 x64  
**Status:** Shareable Release Package Ready  

---

## 1. Shareable Package Inventory

- **Release Directory:** `D:\my creation\MemoDesk_Phase1_Source\memodesk\MemoDesk_v1.1.0_Shared_Release\`
- **Shareable Archive:** [MemoDesk_v1.1.0_Shared_Release.zip](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/MemoDesk_v1.1.0_Shared_Release.zip) (`3,361,497` bytes)

### Verified Archive Contents (5 files only)
| File | Size (bytes) | Purpose |
| :--- | :---: | :--- |
| `MemoDesk_1.1.0_x64-setup.exe` | `3,375,544` | Verified v1.1.0 NSIS Windows x64 installer (reused without rebuild). |
| [README_BN.txt](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/MemoDesk_v1.1.0_Shared_Release/README_BN.txt) | `6,445` | End-user guide in Bangla (download, install, Start Menu, notes, reminders, tray, uninstall, data location, SmartScreen). |
| [README_EN.txt](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/MemoDesk_v1.1.0_Shared_Release/README_EN.txt) | `3,032` | Equivalent end-user guide in English. |
| [RELEASE_NOTES.txt](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/MemoDesk_v1.1.0_Shared_Release/RELEASE_NOTES.txt) | `1,312` | v1.1.0 changelog and compatibility notes. |
| [SHA256SUMS.txt](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/MemoDesk_v1.1.0_Shared_Release/SHA256SUMS.txt) | `96` | SHA-256 checksum manifest. |

---

## 2. Security & Integrity Verification

- **SHA-256 Checksum (`MemoDesk_1.1.0_x64-setup.exe`):**
  `2b55bb5b530ea27d59a6407c494a00eb06474afd2da42f902e1ceaf20adb59fd` (`Match: True`)
- **Code Signing Status:** **Unsigned.** No Authenticode certificate is attached. Both `README_BN.txt` and `README_EN.txt` clearly document the Windows SmartScreen *"Unknown publisher"* warning without instructing users to disable antivirus or Windows security settings.

---

## 3. User Data Isolation Verification

- **No Developer Data Packaged:** Verified `MemoDesk_v1.1.0_Shared_Release.zip` contains only the 5 release files above — zero `.db`, `.db-wal`, `.db-shm`, `.bak`, test notes, development logs, API keys, or credentials. `tauri.conf.json` has no `bundle.resources` embedding any database.
- **Per-User Database Path:** `src-tauri/src/lib.rs` (`resolve_db_path`) and `tauri-plugin-sql` (`sqlite:memodesk.db`) resolve the SQLite database to `app.path().app_config_dir()` (`C:\Users\<username>\AppData\Roaming\com.memodesk.desktop\memodesk.db`), isolating each Windows user account automatically.
- **Upgrade & Uninstall Safety:** Verified during v1.1.0 upgrade installation that pre-existing user notes were preserved, an automatic pre-migration backup was created, and NSIS uninstall removes `%LOCALAPPDATA%\MemoDesk` without deleting `%APPDATA%\com.memodesk.desktop\memodesk.db`.

---

## 4. Multi-User Account Testing Limitation

- Checked local Windows accounts via `Get-LocalUser`: only `arupf` is enabled (`Administrator`, `DefaultAccount`, `Guest`, and `WDAGUtilityAccount` are disabled).
- Therefore, **live installation under a second Windows user account could not be executed in this environment**. Per-user isolation is verified by code inspection (`app_config_dir()`), archive inspection, and single-user clean/upgrade installation tests (`v1.0.0` clean install + `v1.1.0` upgrade).
