# SCSC: simple continuous speed check

[![CI](https://github.com/marcelpetrick/scsc/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/marcelpetrick/scsc/actions/workflows/ci.yml)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](LICENSE)
[![Release](https://img.shields.io/github/v/release/marcelpetrick/scsc)](https://github.com/marcelpetrick/scsc/releases/latest)
[![Line coverage](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fmarcelpetrick%2Fscsc%2Fbadges%2Fline.json)](docs/testing.md#line-and-branch-coverage)
[![Branch coverage](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fmarcelpetrick%2Fscsc%2Fbadges%2Fbranch.json)](docs/testing.md#line-and-branch-coverage)
[![Share of Rust](https://img.shields.io/github/languages/top/marcelpetrick/scsc)](https://github.com/marcelpetrick/scsc/search?l=rust)

SCSC checks your internet connection about once an hour while it runs, in a terminal or in the background. It keeps the results in one local file and shows them in a dashboard in your browser. It answers two questions: is the line slower than usual, and where does the jitter start?

The collector in the terminal, with real checks (some lines left out):

![Terminal with the running collector: settings, next check and one line per finished check](docs/img/collector.png)

The dashboard, with made-up demo data:

![Dashboard with a plain answer, filters, key values and the speed chart](docs/img/dashboard.png)

The same page in the theme "Neon", and the about screen in it:

![Dashboard in the theme Neon: glowing curves on dark, half transparent panels](docs/img/neon.png)

![About screen: version, purpose, author, project page and license](docs/img/about.png)

Each check opens with its speed curve and every single ping, here in the dark theme with made-up demo data:

![One check with its curves, the place where the jitter starts, and all measured values](docs/img/check-dark.png)

"Why does it jitter?", with made-up demo data:

![Share of checks by the place where the jitter starts, and what goes together with it](docs/img/jitter.png)

Was it the line, or was the computer busy? Every minute SCSC also notes processor use, memory and waiting tasks (made-up demo data):

![Charts of the every-minute pings, of processor use and memory, and of the tasks that wait](docs/img/computer.png)

One real check by hand, and what is stored so far. Some lines are left out:

![Terminal with one check: speeds, ping, jitter, connection and load, then the state of the database](docs/img/check.png)

## What it does

- **One check an hour:** download, upload, ping, jitter and packet loss.
- **One ping a minute** in between, to find outages of about two minutes or more.
- **Varied checks:** minute, test server, amount of data, connections and order change at random. The results then show normal use rather than a test that a provider could recognise. This makes the checks harder to spot, not invisible.
- **Where jitter starts:** each check pings your router, the first router of your provider and the test server side by side.
- **Context for every result:** connection type, provider, wifi signal and band, and test server.
- **How busy the computer is,** in every check and every minute: processor use, memory, swap, and how many tasks wait for a processor or the disk. A check on a busy computer is marked and does not count for the verdicts on speed. For jitter it counts, unless you tick "Hide checks under load".
- **Dashboard:** zoom, pan, time ranges, filters, comparison of test servers, CSV export, and the themes light, dark and Neon. Dashed lines show where the computer was busy or nothing was measured.
- **Crash-safe:** each check is stored completely or not at all, also when the program is killed.
- **Keeps your data across updates:** a new version takes over the database of every older one, and copies it before it changes the file format.
- **Totals since the beginning:** checks, data down and up, pings and minutes watched, in the dashboard and in `scsc status`. Deleted checks still count, except those that v0.3.0 or an older version deleted. Transfers that failed do not count.
- **Limited size:** when the database reaches 100 MB, the oldest 10 % of the checks are deleted.

## Install

SCSC runs on Linux with an x86_64 or aarch64 (64-bit ARM) processor and glibc 2.35 or newer, for example Ubuntu 22.04, Debian 12 or Fedora 36. `uname -m` prints the processor, `ldd --version` the version of glibc. The downloads do not start on Alpine Linux (no glibc) or RHEL 9 (glibc 2.34).

SCSC uses the programs `ip`, `ping` and, for wifi details, `iw`.

1. Download the `.tar.gz` for your computer from the [latest release](https://github.com/marcelpetrick/scsc/releases/latest).
2. Unpack it: `tar xzf scsc-*.tar.gz`
3. Copy the program `scsc` into a folder of your `PATH`, for example `~/.local/bin`.
4. Run `scsc --version`. It prints the version.

To update, end SCSC with Ctrl-C and replace the program. If it runs [in the background](#run-in-the-background), end it with `systemctl --user stop scsc.service`, replace the program, and use `start` instead of `stop`. The new version goes on with your data. If it needs another file format, it first writes a complete copy next to the database, with a name like `scsc.db.format-3.….bak`, and tells you so. An older version cannot open the updated file, but it can open the copy. Delete the copy when you no longer need it.

When you update from v0.3.0, end the old collector or stop the service first, as above. Do not run v0.3.0 on the same database again. It can still open the file, because the file format is the same. But what it deletes at the size limit is then missing from the totals since the beginning.

## Use

For a first try, start `scsc run --serve` and leave it open: the first verdicts need some checks. Before that the dashboard shows the measured speeds and says what is still missing for a comparison. Checks while the computer is busy do not count for a verdict.

| Command | What it does |
|---|---|
| `scsc run --serve` | Collects until you press Ctrl-C, and shows the dashboard at <http://127.0.0.1:8737/> |
| `scsc run` | Only collects |
| `scsc once` | Does one check now and prints the result |
| `scsc serve --open` | Only shows the dashboard |
| `scsc status` | Shows what is stored, the last check, the totals since the beginning, and the outages of the last 24 hours |
| `scsc demo demo.db` | Writes made-up data, to try the dashboard with `scsc serve --open --db demo.db` |

SCSC collects only while it runs, and installs nothing by itself. `scsc help run` lists all options. For scripts: `scsc once` ends with exit code 1 when nothing could be measured.

## Run in the background

With this, SCSC starts at each login and comes back after a crash. You need systemd. The program must be in `~/.local/bin`, and no other collector may run.

1. Copy `scsc.service` from the archive to `~/.config/systemd/user/`. Create the folder if it is missing.
2. Run `systemctl --user daemon-reload`, then `systemctl --user enable --now scsc.service`.
3. Run `systemctl --user status scsc.service`. It says `active (running)`, and the dashboard is at <http://127.0.0.1:8737/>.

| Command | What it does |
|---|---|
| `journalctl --user -u scsc.service -f` | Shows each check as it ends |
| `systemctl --user stop scsc.service` | Ends SCSC until the next login or `start`, for example to update it. With `enable-linger`, until the next start of the computer |
| `systemctl --user disable --now scsc.service` | Ends SCSC and the start at login |

It ends when you log out. To let it go on without a login, run `loginctl enable-linger`.

## Data use and privacy

- A check transfers at most 10 MiB down and 20 MiB up, about 23 GB a month if it runs all the time. Change this with `--max-down-mib` and `--max-up-mib`. With 10 MiB, single download results scatter on a fast line; look at the medians, or raise the limit.
- Results stay on your computer. The dashboard can be opened only from this computer.
- The checks contact public test servers (Cloudflare, wtnet, Vultr, Scaleway, Clouvider), and 1.1.1.1 once a minute (`--no-watch` turns that off, and with it the look at the computer in every minute). Like every server you contact, they see your public IP address.
- SCSC uses an HTTP proxy if the environment names one (`https_proxy`, `http_proxy`, `all_proxy`). The speed is then that of the way through the proxy. For the direct way, start SCSC without these variables.
- The name and network number of your provider and the country come from ipinfo.io. `--no-isp-lookup` turns that off.
- SCSC does not store your public IP address, your city or your coordinates. It does store the country, your provider, and the names of your wifi and your computer. All of these are also in a CSV export, so look at it before you share it or the database.

## Build and test

You need [rustup](https://rustup.rs), a C compiler and, for the browser tests, Chrome or Chromium.

```sh
git clone https://github.com/marcelpetrick/scsc.git
cd scsc
cargo xtask build        # the program is then target/release/scsc
./localPipeline.sh       # all checks, the same as on GitHub
```

More: [testing](docs/testing.md), [architecture](docs/architecture.md), [requirements](docs/requirements.md), [decisions](docs/decisions.md), [plan](docs/plan.md).

## License

GNU General Public License v3.0 or later, see [LICENSE](LICENSE).
