# MEMODESK — WINDOWS INSTALLER & RELEASE REPORT

**Date:** 2026-11-26  
**Role:** Senior Software Architect & Lead Developer  
**Application Version:** `1.0.0`  
**Target OS:** Windows 10/11 x64  
**Status:** Release Complete — Installer Built, Installed, Launched via Start Menu, and Persistence Verified  

---

## 1. Files Changed

| File | Change |
| :--- | :--- |
| [MEMODESK_PHASE1_STABLE_BASELINE.md](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/MEMODESK_PHASE1_STABLE_BASELINE.md) | Created Stage 1 stable baseline record. |
| [package.json](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/package.json) | Bumped `version` from `0.1.0` to `1.0.0`. |
| [src-tauri/Cargo.toml](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/src-tauri/Cargo.toml) | Bumped `version` from `0.1.0` to `1.0.0`. |
| [src-tauri/tauri.conf.json](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/src-tauri/tauri.conf.json) | Bumped `version` to `1.0.0` and added explicit `bundle.icon` array (`icons/32x32.png`, `icons/128x128.png`, `icons/128x128@2x.png`, `icons/icon.icns`, `icons/icon.ico`) for WiX/MSI + NSIS packaging. |

---

## 2. Production Installer Artifacts & Sizes

- **Primary Windows Installer (NSIS `.exe`):**
  - **Path:** [MemoDesk_1.0.0_x64-setup.exe](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/src-tauri/target/release/bundle/nsis/MemoDesk_1.0.0_x64-setup.exe)
  - **Size:** `3,044,422` bytes (`2.90 MiB`)
- **Secondary Windows Installer (MSI):**
  - **Path:** [MemoDesk_1.0.0_x64_en-US.msi](file:///D:/my%20creation/MemoDesk_Phase1_Source/memodesk/src-tauri/target/release/bundle/msi/MemoDesk_1.0.0_x64_en-US.msi)
  - **Size:** `4,419,584` bytes (`4.21 MiB`)
- **Compiled Release Binary:**
  - `src-tauri/target/release/memodesk.exe` (`12,387,840` bytes)

---

## 3. Build & Test Results

| Command | Scope | Result |
| :--- | :--- | :--- |
| `npm run check` | V8 syntax validation (`main.js`, `database.js`, `core.js`) | **PASS** (exit `0`) |
| `npm test` | 16 Node tests in `tests/core.test.js` | **PASS** (`16/16`, `142.23ms`) |
| `npm run build:vite` | Vite 8.3.8 production bundle (`dist/`) | **PASS** (`14 modules`, `54ms`–`56ms`) |
| `cargo check` (`src-tauri/`) | Rust compilation | **PASS** (`3.22s`, exit `0`) |
| `cargo test --lib` (`src-tauri/`) | 4 real SQLite integration tests | **PASS** (`4/4`, `0.17s`) |
| `npm run build` (`tauri build`) | Release compile + NSIS `.exe` + WiX `.msi` | **PASS** (exit `0`, 2 bundles) |

*(Note: Initial `tauri build` failed on MSI with `Couldn't find a .ico icon` until `bundle.icon` was explicitly added to `src-tauri/tauri.conf.json`, after which both NSIS and MSI built cleanly.)*

---

## 4. Real Installation & Start Menu Launch Evidence

1. **Silent Installation (`MemoDesk_1.0.0_x64-setup.exe /S`):**
   - Installer exited with code `0`.
   - Installed into `C:\Users\arupf\AppData\Local\MemoDesk\` (`memodesk.exe` `12,387,840` bytes, `uninstall.exe` `79,467` bytes).
2. **Start Menu Shortcut Verified:**
   - `C:\Users\arupf\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\MemoDesk.lnk`
3. **Windows Uninstall Registration Verified (`HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall`):**
   - `DisplayName`: `MemoDesk`
   - `DisplayVersion`: `1.0.0`
   - `Publisher`: `memodesk`
   - `UninstallString`: `"C:\Users\arupf\AppData\Local\MemoDesk\uninstall.exe"`
4. **Launch 1 from Start Menu (`MemoDesk.lnk`):**
   - Production URL confirmed: `http://tauri.localhost/` (offline bundled `dist/`, zero Vite/localhost dev dependency).
   - Existing user data preserved: `["MEMODESK_STAGE_E_PERSISTENCE_TEST"]`.
   - Created `MEMODESK_PRODUCTION_INSTALL_TEST` with body `<p>Production Windows installer persistence verified.</p>` and tag `release-v1` → `{"saveStatus":"Saved locally","allCount":"2","tags":["release-v1"]}`.
   - Console/JS errors: `[]`.
   - Exited cleanly via `WM_CLOSE` (`Launch 1 exited cleanly: True`).
5. **Launch 2 from Start Menu (`MemoDesk.lnk`):**
   - Production URL confirmed: `http://tauri.localhost/`.
   - Restored list: `{"allCount":"2","cards":["MEMODESK_PRODUCTION_INSTALL_TEST","MEMODESK_STAGE_E_PERSISTENCE_TEST"]}`.
   - Restored note: `{"title":"MEMODESK_PRODUCTION_INSTALL_TEST","bodyHtml":"<p>Production Windows installer persistence verified.</p>","tags":["release-v1"]}`.
   - Console/JS errors: `[]`.
   - Exited cleanly via `WM_CLOSE` (`Launch 2 exited cleanly: True`).

---

## 5. Uninstall & Data Safety Behavior

- User SQLite database resides at `C:\Users\arupf\AppData\Roaming\com.memodesk.desktop\memodesk.db` (outside the installation directory `C:\Users\arupf\AppData\Local\MemoDesk`).
- Installing `MemoDesk_1.0.0_x64-setup.exe` preserved all pre-existing data in `memodesk.db`.
- Tauri's standard NSIS uninstaller (`uninstall.exe`) removes application binaries and shortcuts in `%LOCALAPPDATA%\MemoDesk` while preserving `%APPDATA%\com.memodesk.desktop\memodesk.db` unless explicitly removed by the user.

---

## 6. Known Limitations

- **Unsigned Installer / Binary:** No Authenticode code-signing certificate is configured. On external Windows 10/11 machines, Windows SmartScreen may display an *"Unknown publisher"* warning until signed with a trusted certificate.
- **MSI Not Separately Installed:** `MemoDesk_1.0.0_x64_en-US.msi` was built and verified as a valid WiX output, while live installation testing was performed using the primary NSIS installer (`MemoDesk_1.0.0_x64-setup.exe`).
- **Phase 2 Scope:** Reminder Engine features remain intentionally locked out of Phase 1.

---

## 7. Exact Commands Executed

- `npm run check`
- `npm test`
- `npm run build:vite`
- `cargo check`
- `cargo test --lib`
- `npm run build`
- `Start-Process -FilePath "...\MemoDesk_1.0.0_x64-setup.exe" -ArgumentList "/S" -Wait -PassThru`
- `Start-Process -FilePath "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\MemoDesk.lnk"` (Launch 1 & Launch 2)
- `taskkill /PID <pid>` (graceful `WM_CLOSE` for Launch 1 & Launch 2)
