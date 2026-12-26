# SCSC: simple continuous speed check

SCSC checks your internet connection about once an hour, keeps the results in one local SQLite file and shows them in a dashboard in your browser. It is meant to answer two questions: is the line slower than it should be, and where does the jitter come from?

> **Status: in development.** The data model and the architecture are in place. The collector and the dashboard are being built and cannot be used yet.

## Planned for the first version

- **Hourly check** of download, upload, ping, jitter and packet loss, at a random minute and with changing public test servers, so that the results show normal use.
- **One ping a minute** in between, to find short outages.
- **Where jitter starts:** pings to the own router, the first router of the provider and the internet, side by side.
- **Context for every result:** provider, wifi or cable, wifi signal, test server, and whether the computer was busy.
- **Local dashboard** with zoom, pan, filters and a comparison by test server.
- **Bounded storage:** at 100 MB the oldest 10 % is deleted.

A check transfers at most 10 MiB down and 20 MiB up by default. Results stay on your computer. The checks themselves contact public test servers, and ipinfo.io for the name of the provider; that lookup can be turned off.

Everything is written in Rust, the dashboard as WebAssembly. See the [architecture](docs/architecture.md), the [requirements](docs/requirements.md) and the [plan](docs/plan.md).

## License

GNU General Public License v3.0 or later, see [LICENSE](LICENSE).
