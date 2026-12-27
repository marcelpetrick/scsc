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
- The server is a small one of our own on the standard library. It answers one request per connection, never reads a body, and limits the size and time of a request and the number of connections, so that no other local program or web page can block or crash the collector.
- The database holds at most 100 MB by default. `run` and `once` change the limit with `--max-mb`, and the database remembers it. When it reaches the limit, one insert deletes the oldest 10 % of the checks once, with their samples, and the file is compacted.
- Lock files next to the database allow one collector (`.lock`) and one check at a time (`.check.lock`). The system frees them after a crash.

## Varying the checks

A provider could treat known, regular speed tests better than normal traffic. So that the results show what normal use gets, each check varies at random: the minute within the hour, the servers, the amount of data, the number of connections, the order of download and upload, and the pauses. All transfers are ordinary HTTPS to public test servers.

A public server can be down or refuse a request. Then the check tries one other server, chosen at random. Both tries together stay within the data limit; when less than a quarter of it is left, there is no second try. The stored server is the one the value came from, and the error text names the one that failed. The result still counts as complete.

The speed of an upload over time comes from the byte counter of the network interface, because data that is handed to the system can wait there for a while. Without that counter there is no upload jitter. The counter also includes other programs, whose traffic before the check is recorded as background load.

## Finding the cause of jitter

Each check pings three points at the same time: the own router, the first public router of the provider, and the test server. The test server is the first download server of the check. When it answers neither ping nor a TCP connection, the spare server takes its place. Ping, name lookup and connect time always belong to the server in `ping_target`, which can differ from the server of the download. If no server answers but a transfer works, the loss is stored as not measured. Jitter that already shows at the router comes from the wifi or home network; jitter that starts at the provider's router comes from the line; jitter that shows only at the server comes from further away. Ping under load, wifi signal, repeated frames, channel use, power saving, lost TCP segments and the load of the computer narrow it down. Addresses of the provider's router are not stored, and of the access point only the last two bytes.

## Every-minute watch

Between the hourly checks, one ping a minute goes to the same three points, with a fixed address as the point in the internet: 1.1.1.1, or 2606:4700:4700::1111 where there is only IPv6. It finds short outages and spikes that an hourly check cannot see. The second within the minute varies. The watch pauses while a check runs, because the check itself delays pings. When old checks are deleted, the pings from before the oldest remaining check go with them.

## Dashboard files

`cargo xtask web` writes exactly `index.html`, `style.css`, `scsc_web.js` and `scsc_web_bg.wasm` to `web/dist`. The `scsc` binary embeds these four files and serves them at `/` and by name. The first two are copied from `web/static`.

## HTTP API

`GET /api/info`, `GET /api/pulses?from=&to=`, `GET /api/measurements?from=&to=` and `GET /api/measurements/<id>/samples` return the `Api*` types from `scsc_core::model` as JSON.
