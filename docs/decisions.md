# Decisions

| ID | Date | Who | Decision | Why |
|---|---|---|---|---|
| D-001 | 2026-12-26 | owner | Everything in Rust. The dashboard is Rust compiled to WebAssembly. | The owner asked for Rust only. HTML and CSS stay for the page itself. |
| D-002 | 2026-12-26 | coordinator, told to the owner | SQLite in place of MySQL. | The owner wants one file with a size limit; MySQL needs a running server. |
| D-003 | 2026-12-27 | coordinator | Test servers: Cloudflare, wtnet, Vultr and Scaleway for download; Cloudflare, wtnet and Clouvider for upload. If one refuses, one spare server is tried. | Real runs: OVH (HTTP 429) and Core-Backbone (HTTP 503) refused requests and were removed; Clouvider takes at most about 4 MiB per request. |
| D-004 | 2026-12-26 | owner | At most 10 MiB down and 20 MiB up per check. | Low data use, about 23 GB a month at most. Single results scatter more; medians count. |
| D-005 | 2026-12-26 | owner | Store the test server and compare by server. | To see whether the server matters. |
| D-006 | 2026-12-26 | owner | One ping a minute to the router, the first router of the provider and 1.1.1.1. | Finds short outages and jitter between the checks. |
| D-007 | 2026-12-26 | coordinator | The provider name comes from ipinfo.io and can be turned off. | No local source knows the provider. The service sees the public IP address; SCSC does not store it. |
| D-008 | 2026-12-26 | owner | GPL-3.0-or-later, and the working rules in AGENTS.md. | Taken over from a sister project. |
| D-011 | 2026-12-26 | owner | The collector is started by hand in a terminal. No background service. | The owner wants control over when it runs. |
| D-012 | 2026-12-26 | owner | A public repository with a first public release, when the checks are green. | Asked for on that day. |
| D-009 | 2026-12-26 | owner | No mutation tests. | Taken over with the rules. |
| D-010 | 2026-12-26 | coordinator | Browser glue in `scsc-web` (drawing, events) is outside the 99 % line coverage; end-to-end tests cover it. | It runs only in a browser. All calculations live in `scsc-core` or in pure modules, which count. |
| D-013 | 2026-12-27 | coordinator | An own small web server on `std::net` in place of tiny_http. | One request with a huge `Content-Length` ended the whole program. Ours reads no bodies and has limits. |
| D-014 | 2026-12-27 | coordinator | The size limit is stored in the database; `--max-mb` changes it. | A command without the option deleted data that the owner had chosen to keep. |
| D-015 | 2026-12-27 | coordinator | The dashboard says "not enough data" rather than something that may be wrong. | A review proved ten statements that the data did not support. |
| D-016 | 2026-12-27 | coordinator | End-to-end tests in Rust over the DevTools protocol (tungstenite); ryl and rumdl lint YAML and Markdown. | No JavaScript, Python or Node is needed. |
| D-017 | 2026-12-27 | coordinator | The license CDLA-Permissive-2.0 is allowed for `webpki-roots` only. | It covers the list of root certificates and is compatible. |
| D-019 | 2026-12-27 | coordinator | The data limit of a check wins over a second try. | When a server hangs or refuses only some connections, data may already be on its way. Then the value is missing instead of the limit being exceeded. |
| D-018 | 2026-12-27 | coordinator | CI builds the release archives on both kinds of processor on `main`, on `wip/v*` branches and on pull requests to `main`, with the same workflow file as the release. | Before, these builds ran for the first time after the tag was pushed. Other branches skip them to keep CI short. |
| D-020 | 2026-12-28 | owner | Each release takes over the data of older versions (REQ-020). SCSC copies the file before it changes its format. | The measurements cannot be made again. The copy also allows a way back to the older version. |
| D-026 | 2026-12-28 | coordinator | In a folder without write permission the database is opened again with `immutable=1`, only to read, and only when no write-ahead log lies beside it. | SQLite otherwise refuses to read there. With a log, the newest checks would be missing, so that stays an error. |
| D-022 | 2026-12-28 | owner | A systemd user service is offered for those who want SCSC in the background. The program installs nothing by itself. It adds to D-011. | The owner wants to collect without a terminal. systemd is on nearly every Linux desktop and restarts the collector after a crash. |
| D-023 | 2026-12-28 | owner, details by the coordinator | The state of the computer is stored with each every-minute ping (file format 4), not in a table of its own. Limits for "busy": more waiting tasks than processors, or waiting for memory in more than 5 % of the time. The waiting tasks are read twice, one second apart, and the lower number counts, because a short crowd does not disturb a check. | The owner wants more data and wants to see when memory or processors are short. This needs no extra traffic, and storing, deleting and retrying work as for the pings. The kernel measures the waiting itself (`/proc/pressure`). |
| D-021 | 2026-12-28 | owner, details by the coordinator | At least 99 % of the branches run in the tests, too. The pinned compiler counts them with `RUSTC_BOOTSTRAP=1`, only for this measurement. A workflow puts the measured values onto the branch `badges` for the README. | The owner asked for a maintenance run with this limit. Stable Rust has no other way to count branches, and the pinned version keeps the result repeatable. |
