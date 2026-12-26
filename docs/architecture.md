# Architecture

SCSC (simple continuous speed check) measures the internet connection about once an hour, keeps the results in one SQLite file and shows them in a local browser dashboard. Everything is Rust; the dashboard is Rust compiled to WebAssembly, with plain HTML and CSS around it.

| Crate | Job |
|---|---|
| `crates/scsc-core` | Data types (`model`) and pure analysis (`analysis`). No I/O. Used by all others. |
| `crates/scsc` | One binary: collector (`measure`, `plan`, `schedule`, `store`) and dashboard server (`server`). |
| `crates/scsc-web` | The dashboard. Draws and handles events; numbers come from `scsc_core::analysis`. |
| `xtask` | `cargo xtask web` builds the dashboard into `web/dist`; `cargo xtask build` also builds the release binary. |

## Rules

- `None`/`NULL` means "not measured". It is never replaced with zero, in storage, analysis or display.
- Times are Unix milliseconds in UTC. Rates are megabit per second (1 Mbit = 1 000 000 bit).
- Data stays on the computer. The public IP address, city and coordinates that the provider lookup returns are never stored or logged.
- The server listens on 127.0.0.1 only and is read-only. It rejects requests whose `Host` header is not a loopback name (protection against DNS rebinding).
- The database holds at most 100 MB by default. When it reaches the limit, the oldest 10 % of the checks are deleted, with their samples, and the file is compacted.

## Varying the checks

A provider could treat known, regular speed tests better than normal traffic. So that the results show what normal use gets, each check varies at random: the minute within the hour, the servers, the amount of data, the number of connections, the order of download and upload, and the pauses. All transfers are ordinary HTTPS to public test servers.

## Dashboard files

`cargo xtask web` writes exactly `index.html`, `style.css`, `scsc_web.js` and `scsc_web_bg.wasm` to `web/dist`. The `scsc` binary embeds these four files and serves them at `/` and by name. The first two are copied from `web/static`.

## HTTP API

`GET /api/info`, `GET /api/measurements?from=&to=` and `GET /api/measurements/<id>/samples` return the `Api*` types from `scsc_core::model` as JSON.
