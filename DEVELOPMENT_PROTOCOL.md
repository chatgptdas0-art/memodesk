# MemoDesk Development Protocol

This project follows the user's Universal Development Protocol.

## Mandatory workflow for every phase

1. **Autonomous context gathering:** inspect all relevant source files, data flows, schemas, and dependent modules before changing files.
2. **Multi-file synchronization:** update UI, state, database schema, backend contracts, documentation, and tests together when a feature crosses boundaries.
3. **Proactive debugging:** resolve syntax errors, lint failures, test failures, and build failures before reporting completion; do not hide failures.
4. **Framework and platform compliance:** follow Tauri 2 security boundaries, least-privilege capabilities, safe input handling, and Windows lifecycle requirements.
5. **Complete implementation:** no fake buttons, placeholders presented as completed functionality, or silent fallback that could misrepresent production behaviour.
6. **Regression testing:** rerun the full existing suite after every material change. Locked working functionality must not regress.
7. **Action summary:** report files changed, architectural decisions, commands run, tests passed/failed, and environmental limitations.

## Phase-specific controls

- Phase 1 owns notes, folders, tags, editor behaviour, and local persistence.
- Phase 2 owns reminder scheduling, occurrence records, notification delivery, and recovery. It must not replace the Phase 1 notes model.
- Reminder definitions and individual reminder occurrences must remain separate records.
- Browser preview storage is for UI development only. Production Windows desktop mode must use SQLite.
- No cloud services, analytics, telemetry, or network dependency may be introduced without explicit product approval.
