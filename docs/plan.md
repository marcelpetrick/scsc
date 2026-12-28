# Plan

| Step | Delivers | Requirements | State |
|---|---|---|---|
| 1 | Workspace, data model, documents | REQ-016 | done |
| 2a | Measurement engine | REQ-003, 004, 005, 008, 010, 011 | done |
| 2b | Storage, schedule, command line, server, demo data | REQ-001, 002, 006, 007, 009, 011, 015 | done |
| 2c | Analysis and dashboard | REQ-009, 010, 012, 013, 014 | done |
| 2d | Pipeline: `localPipeline.sh`, CI, release workflow | REQ-016 | done |
| 3 | Review in a fresh context, merge, real checks | all | done |
| 4 | End-to-end tests and screenshots | REQ-009, 010, 012, 013, 014 | done |
| 5 | README with screenshots of collector and dashboard; repository public; first release v0.1.0 | REQ-019 | done with the tag `v0.1.0` |
| 6 | v0.2.0: safe take-over of older databases, `scsc demo` can be stopped, clean paths in the terminal, updated crates, new pictures | REQ-017, 018, 019, 020 | done with the tag `v0.2.0` |

## Risks

- Small transfers measure fast lines less exactly. Answer: fine sampling, medians, a changeable limit.
- Public test servers can go away. Answer: several servers; an error is stored as an error.
- Wifi drivers and provider routers do not reveal everything. Answer: "not measured".

## Open points

| Point | Why it waits |
|---|---|
| No test notices when `run` or `once` forget to look at the file format again under the lock | It needs two program versions with different formats. Add the test with format 4. |
| If the system fails to sync the folder of a copy, the copy stays, and each new try adds one | Only with a defective disk; the database is unchanged and no data is lost. |

## Feedback log

| Date | Wish | Handled in |
|---|---|---|
| 2026-12-26 | Hourly check, SQLite file, 100 MB limit, dashboard | steps 2a to 2c |
| 2026-12-26 | All in Rust | D-001 |
| 2026-12-26 | 20 MiB up, 10 MiB down | D-004 |
| 2026-12-26 | Store the test server, group by it | D-005 |
| 2026-12-26 | Find out why it jitters | REQ-010 |
| 2026-12-26 | One ping a minute | D-006 |
| 2026-12-26 | Repository on GitHub, working rules taken over | step 1, D-008 |
| 2026-12-26 | Public release through GitHub Actions, README, screenshots | step 5, D-012 |
| 2026-12-26 | Collector on demand in a terminal | D-011, REQ-017 |
| 2026-12-26 | Crash-safe | REQ-018 |
| 2026-12-27 | Finish everything, up to the public release | step 5 |
| 2026-12-27 | More work side by side: up to eight subagents | AGENTS.md |
| 2026-12-28 | Each release takes over older databases, so that no data is lost | REQ-020, D-020, step 6 |
| 2026-12-28 | Maintenance without mutation tests, crate updates, new pictures, public release | step 6 |
