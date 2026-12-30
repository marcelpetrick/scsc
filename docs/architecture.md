# Architecture

SCSC (simple continuous speed check) measures the internet connection about once an hour, keeps the results in one SQLite file and shows them in a local browser dashboard. Everything is Rust; the dashboard is Rust compiled to WebAssembly, with plain HTML and CSS around it.

| Crate | Job |
|---|---|
| `crates/scsc-core` | Data types (`model`) and pure analysis (`analysis`). No I/O. Used by the next three. |
| `crates/scsc` | One binary: collector (`measure`, `plan`, `schedule`, `store`) and dashboard server (`server`). |
| `crates/scsc-web` | The dashboard. Draws and handles events. The analysis comes from `scsc_core::analysis`; the totals since the beginning come ready from the server, which sums them up in SQL. |
| `crates/scsc-e2e` | End-to-end tests: starts the release binary with demo data and drives the dashboard in a real browser. Its example `screenshots` takes the pictures in `docs/img`. Not part of the program. |
| `xtask` | `cargo xtask web` builds the dashboard into `web/dist`; `cargo xtask build` also builds the release binary; `cargo xtask licenses` writes the license texts of all crates for the release archive. |

## System context (C4 level 1)

Purpose: who uses SCSC, and which systems outside of it take part. Scope: SCSC as a whole on one computer.

```mermaid
flowchart TB
    user["<b>User</b><br/>[Person]<br/>Wants to know whether the line is slow and why it jitters"]
    scsc["<b>SCSC</b><br/>[Software system]<br/>Checks the connection, stores the results and shows them"]
    tools["<b>Linux and its tools</b><br/>[External system]<br/>ip, ping, iw, nmcli, /proc and /sys"]
    near["<b>Own router and first router of the provider</b><br/>[External system]"]
    servers["<b>Public test servers</b><br/>[External system]<br/>Listed in D-003"]
    fixed["<b>1.1.1.1</b><br/>[External system]<br/>Fixed point in the internet"]
    isp["<b>ipinfo.io</b><br/>[External system]<br/>Knows the provider of an address"]

    user -->|"starts and stops it in a terminal or as a service, reads the dashboard in a browser"| scsc
    scsc -->|"reads route, wifi and load; sends pings with it"| tools
    scsc -->|"pings in each check and once a minute"| near
    scsc -->|"downloads, uploads and pings in each check [HTTPS, ICMP or TCP]"| servers
    scsc -->|"pings once a minute between the checks [ICMP or TCP]"| fixed
    scsc -->|"asks for provider and country in each check, can be turned off [HTTPS]"| isp
```

## Containers (C4 level 2)

Purpose: the parts that run or hold data, and how they talk to each other. Scope: inside SCSC. Collector, dashboard server and status command are the same binary, `scsc`. `scsc run --serve` runs collector and server in one process; `scsc run` and `scsc serve` run them one by one.

```mermaid
flowchart TB
    user["<b>User</b><br/>[Person]"]
    outside["<b>Systems outside</b><br/>[External systems]<br/>See the system context"]

    subgraph scsc["SCSC [Software system]"]
        collector["<b>Collector</b><br/>[Container: Rust, scsc run or scsc once]<br/>Plans, measures and stores"]
        db[("<b>Database</b><br/>[Container: SQLite file]<br/>Checks, samples, pings, the size limit and totals")]
        server["<b>Dashboard server</b><br/>[Container: Rust, scsc run --serve or scsc serve]<br/>Only on 127.0.0.1"]
        status["<b>Status command</b><br/>[Container: Rust, scsc status]<br/>Shows what is stored, the totals and the last outages"]
        page["<b>Dashboard</b><br/>[Container: WebAssembly, HTML and CSS in the browser]<br/>Analyses and draws"]
    end

    user -->|"starts and stops [terminal or systemd]"| collector
    user -->|"looks at results [browser]"| page
    user -->|"asks what is stored [terminal]"| status
    collector -->|"measures"| outside
    collector -->|"writes checks and pings, deletes the oldest [SQL]"| db
    server -->|"only reads [SQL]"| db
    status -->|"only reads [SQL]"| db
    page -->|"loads its files, asks for the data [HTTP, JSON]"| server
```

## Rules

- `None`/`NULL` means "not measured". It is never replaced with zero, in storage, analysis or display.
- Times are Unix milliseconds in UTC. Rates are megabit per second (1 Mbit = 1 000 000 bit).
- Data stays on the computer. The public IP address, city and coordinates that the provider lookup returns are never stored or logged.
- The server listens on 127.0.0.1 only and is read-only. It rejects requests whose `Host` header is not a loopback name (protection against DNS rebinding).
- The server is a small one of our own on the standard library. It answers one request per connection, never reads a body, and limits the size and time of a request and the number of connections, so that no other local program or web page can block or crash the collector.
- The database holds at most 100 MB by default. `run` and `once` change the limit with `--max-mb`, and the database remembers it. When it reaches the limit, one insert deletes the oldest 10 % of the checks once, with their samples, and the file is compacted.
- The totals since the beginning are the sum of what is stored and what was deleted. Before the clean-up deletes checks and pings, it adds their numbers to the table `settings` (`gone_checks` and so on), in the same transaction. Reading takes both parts from one view of the file, so a clean-up at that moment changes no total. The totals hold the transfers and pings of SCSC, not those of the whole computer. A transfer that failed is not counted, because its amount of data is not stored; pings during a transfer are not stored one by one and not counted either ([D-024](decisions.md)).
- Known limit of the totals: v0.3.0 uses the same file format, so it can still open the file. It deletes without adding to `gone_checks` and the others, and the totals get smaller. So v0.3.0 must end before the update and must not run on the file again ([D-024](decisions.md)).
- Lock files next to the database allow one collector (`.lock`) and one check at a time (`.check.lock`). The system frees them after a crash.
- The file carries the number of its format. `Store::open` brings an older one to the current format in one transaction, after a complete copy of the file ([REQ-020](requirements.md)). Released steps never change; reading works without an update.
- In a folder without write permission or on a read-only mount, the dashboard server and `scsc status` open the file with `immutable=1`, but only when no write-ahead log lies beside it. On a mount, the user must also have write permission for the file itself ([D-026](decisions.md)). SQLite then assumes that nobody writes to the file meanwhile. A collector of another user who may write there can break this, and reading can then fail or give wrong data. `scsc status` may not be able to open the lock file there. Then it says that it is not known whether the collector is running.

## Varying the checks

A provider could treat known, regular speed tests better than normal traffic. So that the results show what normal use gets, each check varies at random: the minute within the hour, the servers, the amount of data, the number of connections, the order of download and upload, and the pauses. All transfers are ordinary HTTPS to public test servers.

A public server can be down or refuse a request. Then the check tries one other server, chosen at random. Both tries together stay within the data limit; when less than a quarter of it is left, there is no second try. The stored server is the one the value came from, and the error text names the one that failed. The result still counts as complete.

The speed of an upload over time comes from the byte counter of the network interface, because data that is handed to the system can wait there for a while. Without that counter there is no upload jitter. The counter also includes other programs, whose traffic before the check is recorded as background load.

## Finding the cause of jitter

Each check pings three points at the same time: the own router, the first public router of the provider, and the test server. The test server is the first download server of the check. When it answers neither ping nor a TCP connection, the spare server takes its place. Ping, name lookup and connect time always belong to the server in `ping_target`, which can differ from the server of the download. If no server answers but a transfer works, the loss is stored as not measured. Jitter that already shows at the router comes from the wifi or home network; jitter that starts at the provider's router comes from the line; jitter that shows only at the server comes from further away. Ping under load, wifi signal, repeated frames, channel use, power saving, lost TCP segments and the load of the computer narrow it down. Addresses of the provider's router are not stored, and of the access point only the last two bytes.

## Every-minute watch

Between the hourly checks, one ping a minute goes to the same three points, with a fixed address as the point in the internet: 1.1.1.1, or 2606:4700:4700::1111 where there is only IPv6. It finds short outages and spikes that an hourly check cannot see. Each of these pings also notes how busy the computer is: use of the processors since the ping before, memory and swap, tasks that wait for a processor or the disk at that moment, and the share of the last minute in which a task had to wait for a processor or for memory. The last two come from `/proc/pressure`; without it they are not known. The first ping after a check also counts the work of the check itself. The second within the minute varies. The watch pauses while a check runs, because the check itself delays pings. A check during which the computer slept counts as failed, because nothing tells which of its values are wrong; the data it used still counts. A planned moment that passed without a check is written to the log. After a sleep, or when there is no route, the watch looks for its three points again, because the computer may be in another network with the same router address. When old checks are deleted, the pings from before the oldest remaining check go with them.

The server sums the pings up for the page. The buckets of the chart get wider with the chosen time, so nothing is judged by them. The jitter comes from the single pings of each clock hour (mean difference of neighbours, at least 20 of them), and the same pings give the same answer for every chosen time. The answer also says how long the internet was really watched, because "no outage" means nothing for a time without pings.

## What the dashboard may say

When a comparison may be wrong, the page does not make it. It then shows the measured speeds, how many checks count and why the others do not, and names only the conditions that are not met (`day_report`). The rules are in `scsc_core::analysis`:

- **Like with like.** A connection is its type, its wifi name and its provider. Speeds of two connections are never compared, and a contracted speed counts only for the connections that are ticked in the settings. The heat map can mix connections; then the text below it says so.
- **A known provider.** A cable or a mobile network without a provider name can be any line. Its checks are not compared with other times, and the page says that the lookup is off or failed. A wifi has its name and stays comparable. A wifi check whose provider is missing belongs to the only known provider of that wifi name; with two known providers it stays apart, and a contracted speed counts for it only if its own box is ticked. Earlier wifi checks that never had a provider are not compared with checks that have one.
- **The same server.** Test servers differ, and their list changes. Each check is compared with the usual value of its own server on its own connection. A server with fewer than 10 earlier checks does not count. At least half of the checks, and at least 5, need a server that counts. The Mbit/s of the last 24 hours are the median of all checks that count, and the page says how many of them could be compared. When another mix of servers, or checks that could not be compared, move the median by more than 10 %, the text gives the share of the usual speed instead and says why.
- **The time before.** A check is slow below 70 % (a setting) of the median of its server and connection in the time before the chosen one, at least 30 days, and only if the usual scatter does not explain it. Days that were slow as a whole (below 80 %) do not count as scatter. When at least a quarter of the checks is below the limit but within the scatter, the page says so. The chosen time itself is no reference, because a long slowdown would hide itself. "All" has nothing before it; there the median of the whole time is the reference, and the page names it.
- **Similar hours.** The last 24 hours, the key numbers and the usual share of slow checks are compared with earlier checks at the same hour, one hour more or less, on the same connection, weighted like the hours of the chosen time.
- **A day counts once.** The checks of one day resemble each other, so 24 checks are not 24 proofs. The last 24 hours are one day. The earlier days are counted back from there in steps of 24 hours. An earlier day counts only if it has checks in at least three quarters of the hours in which this computer is usually on. The border between two days lies in the middle of the break before the 24 hours, so that an evening is not cut into two. So three evenings of about the same length are three days, but 54 hours without a break are only two. A change is named only if it is sizeable (10 % or more), if a rank test of the checks finds it unlikely to be chance (below 1 %), and if it is also large compared with how much whole days differ (Student's test of the day medians, below 1.5 %). The second test takes into account that a day can resemble the day before. It needs at least 3 earlier days. Else the text says that the values vary too much.
- **A slowdown must not hide itself.** When it lasts, some of the earlier days are slow already. How much days differ is therefore measured on the healthy side of their median, and earlier days far out on the slow side are left out. From 10 earlier days on, a day that is a quarter slower and 2.5 usual spreads away needs no second test. As a result, a line with regular slow days, such as every weekend, is usually called slower on them: that is true compared with its median day. When more than half of the earlier days are slow, the slow speed is the usual one; only a contracted speed in the settings helps then.
- **How sure this is.** Simulated with hourly checks and one server, 2,000 runs for each case. One day is compared with 10 to 30 days before, and up to a third of them were slow already. The day begins at midnight or at any other hour. If the days of a line differ by up to 10 %, half the speed is named in at least 96 % of the cases. 65 % of the speed is named in at least 96 % when days differ by 5 %, and in 59 to 97 % when they differ by 10 %. If days differ by 20 %, half the speed is named in only 39 to 92 %. With fewer than 10 earlier days less is found. For half the speed and days that differ by 10 %, it is 79 to 90 % with 7 earlier days, two of them slow already. With 5 earlier days it is 65 to 81 % when one was slow, and 21 to 37 % when two were slow. Without a change, a finding for one day is false in up to 4 % of the cases when days differ by 10 %, and in up to 8 % when they differ by 20 %. If each day also resembles the one before, the 8 % become 11 %. For a week in which each day strongly resembles the one before, it is up to 15 % and 23 %.
- **Slowest hours.** Three hours in a row are named only if each of them has checks on at least 3 days and the days agree that they are slower.
- **Longest slow period.** It is longer than chance, and longer than slow checks usually follow each other on this line, days that were slow as a whole left out. It describes what was measured and does not name a cause.
- **Lost pings.** One lost ping is about 3 % of a check, so single checks say nothing. The loss of all checks together is compared between the three points. Below 1 % the page says that hardly any pings get lost. A place is named only if clearly more than half of the lost pings get lost there.
- **Places of jitter.** Jitter gets a place only if more than half of all bad checks start there, those with an unknown start included, with a clear lead over the second place. When the lead is not clear, the page names the leading place and says that there are too few checks. When a nearer point is about as often high alone, single slow pings are the reason, and the place counts as unknown.
- **Factors of jitter.** Equal values are never split into two groups. The two groups that are named must differ clearly by themselves. For the time of day each day counts once, and the days must agree with the checks. Factors that split the checks in the same way are shown as one. If groups and correlation contradict each other, the factor is left out.
- **Servers** are compared with each other on the same connection, and only over the time when both were in use: the line may have been another one before or after it. The rows of the table use the same shared time as the sentence.
- **Dashed lines are only for the eye.** They connect values where the solid line does not go. No number, verdict, axis limit or tooltip may come from them. The rule stands at `ties` in `crates/scsc-web/src/series.rs` ([D-025](decisions.md), [REQ-026](requirements.md)).
- **Every-minute pings** do not know which connection they used. With a filter for a connection they have no say in where the jitter starts.

## Dashboard files

`cargo xtask web` writes exactly `index.html`, `style.css`, `scsc_web.js` and `scsc_web_bg.wasm` to `web/dist`. The `scsc` binary embeds these four files and serves them at `/` and by name. The first two are copied from `web/static`.

## HTTP API

`GET /api/info`, `GET /api/pulses?from=&to=`, `GET /api/measurements?from=&to=` and `GET /api/measurements/<id>/samples` return the `Api*` types from `scsc_core::model` as JSON. `/api/info` also holds the totals since the beginning.
