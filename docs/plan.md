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
| 7 | v0.3.0: state of the computer in every minute, waiting tasks, memory and swap; two new charts; service for the background | REQ-005, 020, 021, 022 | done with the tag `v0.3.0` |
| 8 | v0.4.0: all-time totals, about screen, theme "Neon", lines over gaps, clear errors for files without write permission | REQ-018, 023, 024, 025, 026 | done with the tag `v0.4.0` |
| 9 | v0.4.1: the answer at the top shows what is known and what is missing; findings of a review of the whole dashboard; Dependabot | REQ-001, 003, 007, 009 to 014, 016, 018, 023, 026 | done, the tag waits for the owner |

## Risks

- Small transfers measure fast lines less exactly. Answer: fine sampling, medians, a changeable limit.
- Public test servers can go away. Answer: several servers; an error is stored as an error.
- Wifi drivers and provider routers do not reveal everything. Answer: "not measured".

## Open points

| Point | Why it waits |
|---|---|
| No browser test has a wifi with two providers and a failed lookup | The rule itself has unit tests for the answer, the tiles and the servers. Only the line that hands the list over is not covered; the demo data would need a second provider for one wifi name. |
| After a missed moment (sleep, start) the next check comes at a random time in the rest of the hour, not within a few minutes | It would change REQ-002, so the owner decides. |
| A computer without any network counts as an outage, not as "this computer had no network" | It would change REQ-011, so the owner decides. |
| For a week in which each day strongly resembles the one before, the change in the key numbers is false in up to 15 % (days differ by 10 %) or 23 % (20 %) | That is above the limits of REQ-013 for a line, as in earlier versions. The owner decides whether the limits hold for it too. |
| No test notices when `run` or `once` forget to look at the file format again under the lock | The file would have to change between two steps of the running program, and nothing outside can hit that moment reliably. |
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
| 2026-12-28 | Run in the background and start by itself (systemd) | step 7, D-022, REQ-022 |
| 2026-12-28 | More data; record whether memory is tight, processors are used up, and how many processes wait | step 7, D-023, REQ-005, REQ-021 |
| 2026-12-28 | New release, README refreshed | step 7 |
| 2026-12-28 | All-time totals: megabytes down and up, pings and more | step 8, REQ-023 |
| 2026-12-28 | About screen with the project page, who made it and why | step 8, REQ-024 |
| 2026-12-28 | A theme with transparency, neon lines and smooth curves | step 8, REQ-025 |
| 2026-12-28 | Why are the points not connected any more? | step 8, REQ-026 |
| 2026-12-29 | Finish what is left, review everything again, fix all findings, update the documents, release v0.4.0 on GitHub | step 8 |
| 2026-12-29 | Up to eight subagents for each coordinator | AGENTS.md |
| 2026-12-30 | Review the whole dashboard and all its mechanics again, fix all findings | step 9 |
| 2026-12-30 | "Not enough data" at the top is wrong, the data is there | step 9, REQ-013 |
| 2026-12-30 | Turn on Dependabot and its help | step 9, D-028 |
