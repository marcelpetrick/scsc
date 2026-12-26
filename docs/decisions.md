# Decisions

| ID | Date | Who | Decision | Why |
|---|---|---|---|---|
| D-001 | 2026-12-26 | owner | Everything in Rust. The dashboard is Rust compiled to WebAssembly. | The owner asked for Rust only. HTML and CSS stay for the page itself. |
| D-002 | 2026-12-26 | coordinator, told to the owner | SQLite in place of MySQL. | The owner wants one file with a size limit; MySQL needs a running server. |
| D-003 | 2026-12-26 | coordinator | Test servers: Cloudflare, OVH and wtnet for download; Cloudflare, wtnet and Clouvider for upload. | Public test servers that answered on that day. Changing them also varies the checks. |
| D-004 | 2026-12-26 | owner | At most 10 MiB down and 20 MiB up per check. | Low data use, about 19 GB a month at most. Single results scatter more; medians count. |
| D-005 | 2026-12-26 | owner | Store the test server and compare by server. | To see whether the server matters. |
| D-006 | 2026-12-26 | owner | One ping a minute to the router, the first router of the provider and 1.1.1.1. | Finds short outages and jitter between the checks. |
| D-007 | 2026-12-26 | coordinator | The provider name comes from ipinfo.io and can be turned off. | No local source knows the provider. The service sees the public IP address; SCSC does not store it. |
| D-008 | 2026-12-26 | owner | GPL-3.0-or-later, and the working rules in AGENTS.md. | Taken over from a sister project. |
| D-011 | 2026-12-26 | owner | The collector is started by hand in a terminal. No background service. | The owner wants control over when it runs. |
| D-012 | 2026-12-26 | owner | A public repository with a first public release, when the checks are green. | Asked for on that day. |
| D-009 | 2026-12-26 | owner | No mutation tests. | Taken over with the rules. |
| D-010 | 2026-12-26 | coordinator | Browser glue in `scsc-web` (drawing, events) is outside the 99 % line coverage; end-to-end tests cover it. | It runs only in a browser. All calculations live in `scsc-core` or in pure modules, which count. |
