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

The server sums the pings up for the page. The buckets of the chart get wider with the chosen time, so nothing is judged by them. The jitter comes from the single pings of each clock hour (mean difference of neighbours, at least 20 of them), and the same pings give the same answer for every chosen time. The answer also says how long the internet was really watched, because "no outage" means nothing for a time without pings.

## What the dashboard may say

The page says "not enough data" or nothing rather than something that may be wrong. The rules are in `scsc_core::analysis`:

- **Like with like.** A connection is its type, its wifi name and its provider. Speeds of two connections are never compared, and a contracted speed counts only for the connections that are ticked in the settings.
- **The time before.** A check is slow below 70 % (a setting) of the median of its connection in the time before the chosen one, at least 30 days, and only if the usual scatter of that connection does not explain it. The chosen time itself is no reference, because a long slowdown would hide itself. With fewer than 10 earlier checks the page says so. "All" has nothing before it; there the median of the whole time is the reference, and the page names it.
- **Similar hours.** The last 24 hours and the key numbers are compared with earlier checks at the same hour, one hour more or less, weighted like the hours of the chosen time.
- **Chance.** A difference is named only if it is sizeable (10 % or more) and a rank test finds it unlikely to be chance (below 1 %, divided by the number of comparisons). Else the text says that the values vary too much. The slowest three hours of the day need at least three days.
- **Places.** Jitter and loss get a place only if more than half of all bad checks start there, those with an unknown start included, with a clear lead over the second place.
- **Factors of jitter.** Equal values are never split into two groups. Factors that split the checks in the same way are shown as one. If groups and correlation contradict each other, the factor is left out.
- **Servers** are compared by their share of the usual speed on the same connection.
- **Every-minute pings** do not know which connection they used. With a filter for a connection they have no say in where the jitter starts.

## Dashboard files

`cargo xtask web` writes exactly `index.html`, `style.css`, `scsc_web.js` and `scsc_web_bg.wasm` to `web/dist`. The `scsc` binary embeds these four files and serves them at `/` and by name. The first two are copied from `web/static`.

## HTTP API

`GET /api/info`, `GET /api/pulses?from=&to=`, `GET /api/measurements?from=&to=` and `GET /api/measurements/<id>/samples` return the `Api*` types from `scsc_core::model` as JSON.
