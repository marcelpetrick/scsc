// SPDX-License-Identifier: GPL-3.0-or-later
//! User journeys through the dashboard in a real browser, with demo data.

use std::collections::HashMap;

use scsc_core::{ConnType, Measurement, Status};
use scsc_e2e::{Page, Scsc, Span};

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;

fn median(values: impl Iterator<Item = f64>) -> Option<f64> {
    let mut v: Vec<f64> = values.collect();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    (n > 0).then(|| (v[(n - 1) / 2] + v[n / 2]) / 2.0)
}

/// Number as the page writes it: three digits at least, no empty decimals.
fn shown(v: f64) -> String {
    let text = match v {
        v if v >= 99.95 => return format!("{v:.0}"),
        v if v >= 1.0 => format!("{v:.1}"),
        v => format!("{v:.2}"),
    };
    let short = text.trim_end_matches('0').trim_end_matches('.');
    short.to_string()
}

fn within(checks: &[Measurement], from: i64, to: i64) -> Vec<&Measurement> {
    let inside = |m: &&Measurement| m.started_at_ms > from && m.started_at_ms <= to;
    checks.iter().filter(inside).collect()
}

type Speed = fn(&Measurement) -> Option<f64>;
type Server = fn(&Measurement) -> Option<String>;

fn idle(checks: &[&Measurement], speed: Speed) -> Option<f64> {
    median(
        checks
            .iter()
            .filter(|m| !m.under_load)
            .filter_map(|m| speed(m)),
    )
}

/// Median of the last day, and its share of what the same servers reached at similar hours of
/// the 30 days before, both on the connection that was used most in the last day. Similar: at
/// most one hour earlier or later; each hour counts as often as the last day has it. A server
/// needs 10 earlier checks.
fn last_day(checks: &[Measurement], now: i64, speed: Speed, server: Server) -> (f64, f64) {
    let key = |m: &Measurement| (m.conn_type, m.isp.clone(), m.ssid.clone());
    let useful = |m: &&Measurement| !m.under_load && speed(m).is_some();
    let day = within(checks, now - DAY, now);
    let mut counts = HashMap::new();
    for m in day.iter().copied().filter(useful) {
        let entry = counts.entry(key(m)).or_insert((0, 0));
        *entry = (entry.0 + 1, m.started_at_ms);
    }
    let main = counts.into_iter().max_by_key(|(_, count)| *count);
    let main = main.expect("checks in the last day").0;
    let same = |list: Vec<&Measurement>| -> Vec<(i64, f64, Option<String>)> {
        let own = list.into_iter().filter(|m| key(m) == main && !m.under_load);
        own.filter_map(|m| {
            let local = m.started_at_ms + i64::from(m.utc_offset_min) * 60_000;
            Some((local.rem_euclid(DAY) / HOUR, speed(m)?, server(m)))
        })
        .collect()
    };
    let earlier = same(within(checks, now - 31 * DAY, now - DAY));
    let usual = |name: &Option<String>| {
        let own = || earlier.iter().filter(|e| e.2 == *name).map(|e| e.1);
        median(own()).filter(|_| own().count() >= 10)
    };
    // Hour, speed and share of the usual speed of the server.
    let shares = |list: &[(i64, f64, Option<String>)]| -> Vec<(i64, f64, f64)> {
        let known = list.iter();
        known
            .filter_map(|(hour, v, name)| Some((*hour, *v, v / usual(name)?)))
            .collect()
    };
    let (day, earlier) = (shares(&same(day)), shares(&earlier));
    let near = |a: i64, b: i64| [0, 1, 23].contains(&(a - b).abs());
    let around = |hour: i64| earlier.iter().filter(|e| near(e.0, hour)).count();
    let day: Vec<(i64, f64, f64)> = day.into_iter().filter(|d| around(d.0) >= 3).collect();
    let mut weighted: Vec<(f64, f64)> = earlier
        .iter()
        .map(|(hour, _, share)| {
            let weights = day.iter().filter(|d| near(d.0, *hour));
            (*share, weights.map(|d| 1.0 / around(d.0) as f64).sum())
        })
        .collect();
    weighted.sort_by(|a, b| a.0.total_cmp(&b.0));
    let half = weighted.iter().map(|w| w.1).sum::<f64>() / 2.0;
    let mut sum = 0.0;
    let middle = weighted.iter().find(|w| {
        sum += w.1;
        sum >= half
    });
    let recent = median(day.iter().map(|d| d.1)).expect("comparable checks");
    let share = median(day.iter().map(|d| d.2)).expect("comparable checks");
    (recent, share / middle.expect("earlier checks").0)
}

/// First number in a text such as "168 of 1440 checks".
fn count(page: &mut Page) -> usize {
    let text = page.text("match-count");
    let first = text.split(' ').next().unwrap_or_default();
    first
        .parse()
        .unwrap_or_else(|_| panic!("no number: {text}"))
}

fn wait_count(page: &mut Page, wanted: usize) {
    page.wait_text("match-count", &format!("{wanted} of "));
    assert_eq!(count(page), wanted);
}

fn near(a: f64, b: f64, tolerance: f64) -> bool {
    (a - b).abs() <= tolerance
}

/// Waits for the last 7 days with all their checks. The week ends now, so the number of checks
/// can differ from the one when the page was opened.
fn wait_week(page: &mut Page, checks: &[Measurement]) {
    let week = page.wait_span("a week", |s| near(s.hours(), 7.0 * 24.0, 0.01));
    wait_count(
        page,
        within(checks, week.from as i64 - 1, week.to as i64).len(),
    );
}

// REQ-013
#[test]
fn headline_and_tiles_match_the_numbers_of_the_api() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    let checks = scsc.checks();
    let Span { from, to } = page.span();
    let (from, now) = (from as i64, to as i64);
    assert!(near((now - from) as f64, (7 * DAY) as f64, 1_000.0));

    let week = within(&checks, from - 1, now);
    wait_count(&mut page, week.len());
    let values: [(&str, Speed); 4] = [
        ("tile-download", |m| m.download_mbps),
        ("tile-upload", |m| m.upload_mbps),
        ("tile-ping", |m| m.ping_ms),
        ("tile-jitter", |m| m.ping_jitter_ms),
    ];
    for (tile, value) in values {
        let wanted = shown(idle(&week, value).expect("values in the last week"));
        let text = page.text(tile);
        assert!(text.contains(&wanted), "{tile}: {text}, not {wanted}");
    }

    let headline = page.text("headline");
    let directions: [(&str, Speed, Server); 2] = [
        (
            "Download",
            |m| m.download_mbps,
            |m| m.download_server.clone(),
        ),
        ("Upload", |m| m.upload_mbps, |m| m.upload_server.clone()),
    ];
    for (name, speed, server) in directions {
        let (recent, share) = last_day(&checks, now, speed, server);
        assert!(
            headline.contains(&shown(recent)),
            "{name} {recent}: {headline}"
        );
        let word = match share {
            r if r < 0.7 => "is slower than usual",
            r if r < 0.9 => "is a little slower than usual",
            r if r > 1.3 => "is faster than usual",
            _ => "as usual",
        };
        let both = headline.contains("are as fast as usual") && word == "as usual";
        let own = headline.contains(&format!("{name} {word}"))
            || headline.contains(&format!("{name} is {word}"));
        // Whether a large difference is more than chance is tested where it is calculated.
        let open = word != "as usual" && headline.contains(&format!("{name} varies too much"));
        assert!(
            both || own || open,
            "{name} {recent}, share {share}: {headline}"
        );
    }
    page.wait_text("basis", "on the same connection");
    page.assert_clean();
}

fn tick_all(page: &mut Page, list: &str) {
    page.eval(&format!(
        "document.querySelectorAll('[data-testid={list}] input').forEach(i => i.checked = true)"
    ));
}

// REQ-013
#[test]
fn slow_checks_are_measured_by_the_time_before() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.wait_text("reference", "of the time before");
    page.wait_text("insights", "at these hours usually");
    page.wait_text("tile-slow", "at these hours usually");
    page.wait_pulses();
    page.wait_text("tile-outages", "watched of 7 d");
    // A week has too few checks to show slow hours at every time of the week, a month has enough.
    page.click("range-month");
    page.wait_span("a month", |s| near(s.hours(), 30.0 * 24.0, 0.01));
    page.wait_text("insights", "Slowest hours: ");
    page.click("range-all");
    page.wait_text("reference", "of the whole time");
    page.wait_text("tile-download", "median of the whole time");
    // The demo has 60 days, so nothing is known about the time before the last 90.
    page.click("range-quarter");
    page.wait_text("insights", "too little earlier data to compare with");
    page.wait_text("tile-slow", "too little earlier data to compare with");
    page.assert_clean();
}

// REQ-013
#[test]
fn a_contract_replaces_the_usual_speed_and_few_checks_give_no_verdict() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.click("settings-open");
    page.enter("s-down", "1000");
    // First only the most used connection, then also the others.
    page.wait_text("s-for", "Cable, Example Fibre");
    page.click("settings-save");
    page.wait_text("reference", "1000 (contract) with ");
    page.wait_text("reference", " with Wifi Demo Home, ");
    page.click("settings-open");
    tick_all(&mut page, "s-for");
    page.click("settings-save");
    page.wait_text("headline", "Download is below the contracted speed");
    page.wait_text("reference", "Download contract: 1000");
    page.wait_text("basis", "Compared with the contract for");
    // It is still there after the next visit.
    page.go();
    page.wait_text("headline", "of 1000 Mbit/s");
    page.click("settings-open");
    page.enter("s-down", "");
    page.click("settings-save");
    page.wait_text("headline", "usual");

    page.click("more");
    page.choose("f-status", "Failed");
    page.wait_text("headline", "Not enough data");
    page.assert_clean();
}

// REQ-024
#[test]
fn the_about_screen_names_the_program_and_its_page() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.click("about-open");
    page.wait_visible("about", true);
    page.wait_text("about", "SCSC, simple continuous speed check");
    page.wait_text("about", "SCSC measures all day long, so that you can see");
    page.wait_text("about", "Made by Marcel Petrick");
    page.wait_text("about", "Free software under the GNU GPL v3 or later");
    let info = scsc.get("/api/info");
    let version = info["version"].as_str().expect("a version");
    assert_eq!(page.text("about-version"), format!("Version {version}"));
    // Only read: a click would leave this computer.
    for (link, address) in [
        ("about-project", "https://github.com/marcelpetrick/scsc"),
        (
            "about-issues",
            "https://github.com/marcelpetrick/scsc/issues",
        ),
    ] {
        let seen = page.eval(&format!(
            "(() => {{ const a = document.querySelector('[data-testid={link}]'); \
             return [a.href, a.target, a.rel].join(' '); }})()"
        ));
        assert_eq!(seen, format!("{address} _blank noopener noreferrer"));
    }
    page.key("Escape");
    page.wait_visible("about", false);
    let focused = page.eval("document.activeElement.id");
    assert_eq!(focused, "about-open", "the focus comes back");
    page.click("about-open");
    page.click("about-close");
    page.wait_visible("about", false);
    page.assert_clean();
}

// REQ-012
#[test]
fn presets_wheel_drag_keys_and_buttons_change_the_time() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    for (id, days) in [
        ("range-day", 1.0),
        ("range-month", 30.0),
        ("range-week", 7.0),
    ] {
        page.click(id);
        page.wait_span(id, |s| near(s.hours(), days * 24.0, 0.01));
    }
    let all = page.span();

    page.wheel("c-speed", 0.5, -300.0);
    let zoomed = page.wait_span("wheel", |s| s.hours() < all.hours() * 0.7);
    assert!(zoomed.from > all.from && zoomed.to < all.to, "{zoomed:?}");

    page.drag("c-speed", 0.4, 0.6, false);
    let dragged = page.wait_span("drag", |s| s.from < zoomed.from);
    assert!(near(dragged.hours(), zoomed.hours(), 0.01), "same length");
    let moved = (zoomed.from - dragged.from) / (zoomed.to - zoomed.from);
    assert!(
        near(moved, 0.2, 0.03),
        "the time follows the pointer: {moved}"
    );

    page.drag("c-speed", 0.4, 0.6, true);
    let part = page.wait_span("selection", |s| s.hours() < dragged.hours() * 0.5);
    assert!(part.from > dragged.from && part.to < dragged.to, "{part:?}");

    page.click("zoom-reset");
    // The page follows the clock, so the same limits need not come back.
    page.wait_span("show all", |s| near(s.hours(), all.hours(), 0.01));
    page.click("zoom-in");
    let half = page.wait_span("plus button", |s| near(s.hours(), all.hours() / 2.0, 0.01));
    page.click("pan-left");
    let left = page.wait_span("left button", |s| s.from < half.from);
    page.click("pan-right");
    page.wait_span("right button", |s| s.from > left.from);
    page.click("zoom-out");
    page.wait_span("minus button", |s| near(s.hours(), all.hours(), 0.01));

    page.focus("charts");
    page.key("+");
    let near_by = page.wait_span("plus key", |s| s.hours() < all.hours());
    page.key("ArrowLeft");
    let left = page.wait_span("left key", |s| s.from < near_by.from);
    page.key("ArrowRight");
    page.wait_span("right key", |s| s.from > left.from);
    page.key("-");
    page.wait_span("minus key", |s| s.hours() > near_by.hours());
    page.key("+");
    page.key("0");
    page.wait_span("zero key", |s| near(s.hours(), all.hours(), 0.01));
    page.assert_clean();
}

// REQ-023
#[test]
fn the_totals_ignore_the_filters_and_grow_with_new_data() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    // From when the test says so, the answers of the server have more checks.
    page.before_load(
        "window.more = 0; const ask = window.fetch; window.fetch = async (...a) => { \
         const r = await ask(...a); if (String(a[0]) !== '/api/info') return r; \
         const d = await r.json(); d.totals.checks += window.more; \
         return new Response(JSON.stringify(d)); };",
    );
    page.go();
    page.wait_visible("totals", true);
    let checks = scsc.checks();
    let before = page.text("totals");
    let gigabytes = |bytes: fn(&Measurement) -> Option<i64>| {
        let sum: i64 = checks.iter().filter_map(bytes).sum();
        format!("{} GB", shown(sum as f64 / 1e9))
    };
    for part in [
        "Since the beginning".to_string(),
        format!("Checks{}", checks.len()),
        format!("Download{}", gigabytes(|m| m.download_bytes)),
        format!("Upload{}", gigabytes(|m| m.upload_bytes)),
        "not those of the whole computer".to_string(),
    ] {
        assert!(before.contains(&part), "{part}: {before}");
    }

    page.choose("f-conn", "Cable");
    let cable = checks.iter().filter(|m| m.conn_type == ConnType::Ethernet);
    page.click("range-all");
    wait_count(&mut page, cable.count());
    assert_eq!(page.text("totals"), before);
    // Also when no check is left.
    page.enter("from", "2001-01-01");
    page.enter("to", "2001-01-02");
    page.wait_visible("nomatch", true);
    assert!(!page.visible("tiles") && page.visible("totals"));
    assert_eq!(page.text("totals"), before);

    // The page looks once a minute. Its clock goes ahead, so that the test need not wait.
    page.eval("window.more = 20000");
    page.eval("(() => { const now = Date.now; Date.now = () => now() + 61000; })()");
    page.wait_text(
        "totals",
        &format!("Checks21\u{a0}{:03}", checks.len() % 1_000),
    );
    page.assert_clean();
}

// REQ-012
#[test]
fn filters_change_the_count_and_reset_brings_all_back() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    let checks = scsc.checks();
    page.click("range-all");
    wait_count(&mut page, checks.len());

    let number = |fits: &dyn Fn(&Measurement) -> bool| checks.iter().filter(|m| fits(m)).count();
    let cable = |m: &Measurement| m.conn_type == ConnType::Ethernet;
    page.choose("f-conn", "Cable");
    wait_count(&mut page, number(&cable));
    page.click("f-busy");
    let calm = number(&|m| cable(m) && !m.under_load);
    wait_count(&mut page, calm);

    // The rare filters wait behind a button that counts them.
    assert!(!page.visible("f-down"));
    assert_eq!(page.text("more"), "More filters");
    page.click("more");
    page.wait_visible("f-down", true);
    let server = page.options("f-down").remove(0);
    page.choose("f-down", &server);
    let both =
        |m: &Measurement| cable(m) && !m.under_load && m.download_server.as_ref() == Some(&server);
    wait_count(&mut page, number(&both));
    page.wait_text("more", "More filters (1)");

    // Nothing fits: say so and offer the way back.
    page.choose("f-status", "Failed");
    page.wait_visible("nomatch", true);
    page.click("nomatch-reset");
    wait_week(&mut page, &checks);
    page.click("range-all");
    page.choose("f-isp", "Example Fibre");
    let fibre = |m: &Measurement| m.isp.as_deref() == Some("Example Fibre");
    wait_count(&mut page, number(&fibre));
    page.click("reset");
    wait_week(&mut page, &checks);
    assert_eq!(page.text("more"), "More filters");
    page.assert_clean();
}

// REQ-009
#[test]
fn the_server_matters_for_download_and_not_for_upload() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    // Two providers with different speeds do not matter: each is compared with itself.
    page.click("range-all");
    page.wait_watched(60);
    page.wait_text("server-verdict", "Yes, the server matters");
    page.choose("f-isp", "Example Fibre");
    page.wait_text("server-verdict", "Yes, the server matters");
    page.click("servers-upload");
    page.wait_text("server-verdict", "No clear difference");
    page.click("servers-download");
    page.wait_text("server-verdict", "Yes, the server matters");
    page.assert_clean();
}

// REQ-009
#[test]
fn five_servers_have_a_row_each_and_no_mixed_up_colours() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    let names = [
        "cloudflare",
        "wtnet",
        "vultr-fra",
        "an-old-server",
        "scaleway",
    ];
    page.before_load(&format!(
        "const ask = window.fetch; window.fetch = async (...a) => {{ const r = await ask(...a); \
         if (!String(a[0]).startsWith('/api/measurements')) return r; const d = await r.json(); \
         for (const m of d.measurements ?? []) \
         if (m.download_server) m.download_server = {names:?}[m.id % 5]; \
         return new Response(JSON.stringify(d)); }};"
    ));
    page.go();
    let rows = "document.querySelectorAll('[data-testid=server-list] li').length === 5";
    page.wait("five rows", rows);
    page.choose("color-by", "Download servers");
    page.wait_text("server-legend", "(grey: no own colour)");
    let legend = page.text("server-legend");
    for name in names {
        assert!(legend.contains(name), "{name}: {legend}");
    }
    let entries = page.eval("document.querySelectorAll('[data-testid=server-legend] li').length");
    assert_eq!(entries, 4, "three colours and the grey");
    page.size(390, 844);
    assert_no_sideways(&mut page, "five servers");
    page.assert_clean();
}

// REQ-010
#[test]
fn the_jitter_view_names_the_built_in_causes() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.click("range-all");
    page.wait_watched(60);
    page.click("tab-jitter");
    page.wait_visible("jitter-panel", true);
    for cause in ["Wifi signal", "Repeated wifi frames", "Time of day"] {
        page.wait_text("factors", cause);
    }
    // Far from the access point the own wifi is the cause, close to it the evening is.
    page.wait_text("origins", "of the hours watched every minute");
    page.click("more");
    page.choose("f-ap", "3c:07");
    page.wait_text(
        "jitter-verdict",
        "Most high jitter starts in the home network",
    );
    // The pings of every minute belong to all access points.
    let origins = page.text("origins");
    assert!(!origins.contains("every minute"), "{origins}");
    page.choose("f-ap", "3c:01");
    page.wait_text(
        "jitter-verdict",
        "Most high jitter starts in the line of the provider",
    );
    page.wait_text("factors", "evening (18-24 h)");
    // The line of the internet runs over the one of the provider, and both must be seen.
    let seen = page.pixels("c-path", "isp");
    assert!(seen > 200, "the line of the provider: {seen}");
    page.assert_clean();
}

// REQ-012
#[test]
fn a_failed_check_has_a_mark_and_is_named_in_its_row() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    // Counts the squares in the last drawing of the speed chart.
    page.before_load(
        "window.squares = 0; const c = CanvasRenderingContext2D.prototype; \
         const [clear, fill] = [c.clearRect, c.fillRect]; \
         c.clearRect = function (...a) { \
         if (this.canvas.id === 'c-speed') window.squares = 0; return clear.apply(this, a); }; \
         c.fillRect = function (...a) { \
         if (this.canvas.id === 'c-speed' && a[2] === 8 && a[3] === 8) window.squares++; \
         return fill.apply(this, a); };",
    );
    page.go();
    let checks = scsc.checks();
    let number = |status: Status| checks.iter().filter(|m| m.status == status).count();
    let failed = number(Status::Failed);
    assert!(failed > 0, "the demo has failed checks");
    page.click("range-all");
    page.wait_watched(60);
    page.click("more");
    page.choose("f-status", "Failed");
    wait_count(&mut page, failed);
    page.wait_visible("key-failed", true);
    page.wait_text("key-failed", "check failed");
    page.wait("a square for each", &format!("window.squares === {failed}"));

    let rows = "[...document.querySelectorAll('[data-testid=row]')]";
    let named = "r.cells[0].textContent.includes('\u{25a0} failed')";
    page.click("tab-checks");
    page.wait(
        "each row",
        &format!("{rows}.length > 0 && {rows}.every(r => {named})"),
    );
    page.choose("f-status", "Complete");
    wait_count(&mut page, number(Status::Ok));
    page.wait(
        "no row",
        &format!("{rows}.length > 0 && !{rows}.some(r => {named})"),
    );
    page.click("tab-overview");
    page.wait("no square", "window.squares === 0");
    page.assert_clean();
}

// REQ-012
#[test]
fn a_check_opens_with_its_curves() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.click("more");
    page.choose("f-status", "Complete");
    page.click("tab-checks");
    page.click("row");
    page.wait_visible("d-pings", true);
    page.wait_text("details", "Example Fibre");
    let drawn = |page: &mut Page, canvas: &str, color: &str| {
        // A fast download takes less than half a second, so its line is short.
        let seen = page.pixels(canvas, color);
        assert!(seen > 10, "{color} in {canvas}: {seen}");
    };
    drawn(&mut page, "d-speed", "down");
    drawn(&mut page, "d-speed", "up");
    drawn(&mut page, "d-pings", "net");
    page.click("details-close");
    page.wait_visible("details", false);

    // The same by keyboard, from the chart.
    page.click("tab-overview");
    page.click("range-day");
    page.focus("charts");
    page.press("ArrowRight", true);
    page.wait_visible("tip", true);
    page.key("Enter");
    page.wait_visible("d-pings", true);
    page.assert_clean();
}

// REQ-012
#[test]
fn closed_details_give_the_focus_back_after_a_refresh() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.click("tab-checks");
    page.wait_visible("rows", true);
    let id = page.eval(
        "(() => { window.pressed = document.querySelector('[data-testid=row] button'); \
         window.pressed.focus(); window.pressed.click(); return window.pressed.dataset.focus; })()",
    );
    page.wait_visible("d-pings", true);
    // The page looks once a minute, and then it builds the rows again.
    page.eval("(() => { const now = Date.now; Date.now = () => now() + 61000; })()");
    page.wait("new rows", "!window.pressed.isConnected");
    page.key("Escape");
    page.wait_visible("details", false);
    let back = format!("document.activeElement.dataset.focus === {id}");
    page.wait("the focus on the row of the check", &back);
    page.assert_clean();
}

// REQ-021
#[test]
fn the_charts_of_the_computer_have_lines_and_a_tooltip() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.wait_pulses();
    for (canvas, colors) in [
        ("c-computer", &["down", "up", "net"][..]),
        ("c-waiting", &["down", "up"]),
    ] {
        for color in colors {
            let seen = page.pixels(canvas, color);
            assert!(seen > 50, "{color} in {canvas}: {seen}");
        }
        page.scroll_to(canvas);
        page.point(canvas, (0.5, 0.5));
        page.wait_visible("tip", true);
        page.wait_text("tip", "Tasks waiting for a processor");
        page.wait_text("tip", "Memory used");
    }
    page.assert_clean();
}

// REQ-012
#[test]
fn the_csv_holds_the_shown_checks() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.choose("f-conn", "Cable");
    let rows = count(&mut page);
    let checks = scsc.checks();
    page.click("tab-checks");
    page.click("csv");
    let (name, text) = page.download();
    assert!(
        name.starts_with("scsc-") && name.ends_with(".csv"),
        "{name}"
    );
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    let head: Vec<&str> = lines.next().expect("a first line").split(',').collect();
    let column = |name: &str| {
        let at = head.iter().position(|h| *h == name);
        at.unwrap_or_else(|| panic!("no column {name}"))
    };
    let (id, down, kind) = (column("id"), column("download_mbps"), column("conn_type"));
    let lines: Vec<Vec<&str>> = lines.map(|l| l.split(',').collect()).collect();
    assert_eq!(lines.len(), rows);
    for line in lines {
        assert_eq!(line[kind], "ethernet");
        let check = checks.iter().find(|m| m.id.to_string() == line[id]);
        let mbps = check.expect("a stored check").download_mbps;
        assert_eq!(line[down].parse().ok(), mbps, "empty means not measured");
    }
    page.assert_clean();
}

/// Contrast of two colours such as "#4a5060", as defined by the WCAG.
fn contrast(a: &str, b: &str) -> f64 {
    let light = |hex: &str| {
        let part = |i: usize| {
            let v = u8::from_str_radix(&hex[i..i + 2], 16).expect("a colour");
            let v = f64::from(v) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * part(1) + 0.7152 * part(3) + 0.0722 * part(5) + 0.05
    };
    let (a, b) = (light(a), light(b));
    a.max(b) / a.min(b)
}

fn color(page: &mut Page, name: &str) -> String {
    let script =
        format!("getComputedStyle(document.documentElement).getPropertyValue('--{name}').trim()");
    page.eval(&script).as_str().expect("a colour").to_string()
}

// REQ-014
#[test]
fn light_and_dark_are_readable() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    let mut surfaces = Vec::new();
    for scheme in ["light", "dark"] {
        page.prefer(scheme);
        for text in ["ink", "ink-2", "good-ink", "bad-ink"] {
            let ink = color(&mut page, text);
            for below in ["surface", "glass-solid", "bg"] {
                let ground = color(&mut page, below);
                let ratio = contrast(&ink, &ground);
                assert!(ratio >= 4.5, "{scheme}: {text} on {below}: {ratio:.2}");
            }
        }
        assert!(page.pixels("c-speed", "down") > 100, "{scheme}: the line");
        surfaces.push(color(&mut page, "surface"));
    }
    assert_ne!(surfaces[0], surfaces[1]);

    // The button wins over the system.
    page.click("theme");
    page.wait_text("theme", "light");
    assert_eq!(color(&mut page, "surface"), surfaces[0]);
    page.click("theme");
    page.wait_text("theme", "dark");
    page.prefer("light");
    assert_eq!(color(&mut page, "surface"), surfaces[1]);
    page.assert_clean();
}

// REQ-014, REQ-025
#[test]
fn forced_colours_show_what_is_chosen() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.force_colors();
    // The chosen time and the chosen tab have the colours that the system has for a choice.
    let marked = "(() => { const probe = document.createElement('i'); \
        for (const [name, value] of [['forced-color-adjust', 'none'], \
          ['background-color', 'Highlight'], ['color', 'HighlightText']]) \
          probe.style.setProperty(name, value); \
        document.body.append(probe); \
        const look = e => { const s = getComputedStyle(e); \
          return s.backgroundColor + ' ' + s.color; }; \
        const wanted = look(probe); probe.remove(); \
        const all = [...document.querySelectorAll('#presets button, #tabs button')]; \
        const on = e => [e.ariaPressed, e.ariaSelected].includes('true'); \
        return all.filter(on).length === 2 \
          && all.every(e => on(e) === (look(e) === wanted)); })()";
    for theme in ["system", "light", "dark", "neon"] {
        page.wait_text("theme", theme);
        page.wait(&format!("{theme}: only the chosen ones are marked"), marked);
        page.click("theme");
    }
    page.assert_clean();
}

// REQ-025
#[test]
fn neon_is_readable_and_remembered() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.prefer("light");
    for name in ["light", "dark", "neon"] {
        page.click("theme");
        page.wait_text("theme", name);
    }
    // The colours below the panels and lights are checked in palette.rs, without a browser.
    for text in ["ink", "ink-2", "good-ink", "bad-ink"] {
        let ink = color(&mut page, text);
        for below in ["surface", "glass-solid", "bg"] {
            let ratio = contrast(&ink, &color(&mut page, below));
            assert!(ratio >= 4.5, "{text} on {below}: {ratio:.2}");
        }
    }
    page.wait_pulses();
    for (canvas, line) in [("c-speed", "down"), ("c-speed", "up"), ("c-pulse", "net")] {
        let seen = page.pixels(canvas, line);
        assert!(seen > 100, "{line} in {canvas}: {seen}");
    }
    // Half transparent: the lights shine through the charts.
    let ground = "getComputedStyle(document.getElementById('c-speed')).backgroundColor";
    let ground = page.eval(ground);
    let ground = ground.as_str().expect("a colour");
    assert!(ground.starts_with("rgba("), "{ground}");
    let surface = color(&mut page, "surface");
    page.go();
    page.wait_text("theme", "neon");
    assert_eq!(color(&mut page, "surface"), surface, "after loading again");
    page.click("theme");
    page.wait_text("theme", "system");
    assert_ne!(color(&mut page, "surface"), surface);
    page.assert_clean();
}

// REQ-025
#[test]
fn the_glow_stays_inside_of_the_plot() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    for name in ["light", "dark", "neon"] {
        page.click("theme");
        page.wait_text("theme", name);
    }
    // Pixels with at least this opacity in two rows, so many pixels below the plot. The plot
    // begins at 46 and ends 22 above the edge. The clip ends 3 below it, the texts begin at 7.
    let painted = |chart: &str, below: u32, opacity: u32| {
        format!(
            "(() => {{ const c = document.getElementById('{chart}'); \
             const d = c.getContext('2d').getImageData(46, c.height - 22 + {below}, c.width - 46, 2); \
             return d.data.filter((v, i) => i % 4 === 3 && v >= {opacity}).length; }})()"
        )
    };
    let assert_glow = |page: &mut Page, chart: &str| {
        let glow = format!("{} > 100", painted(chart, 1, 6));
        page.wait(&format!("the glow of the lowest line in {chart}"), &glow);
        let over = page.eval(&painted(chart, 4, 1));
        assert_eq!(over, 0, "{chart}: nothing over the axis");
    };
    // Mostly no task waits, so these lines are at zero. The chart has no dots, which would have
    // a clip of their own.
    assert_glow(&mut page, "c-waiting");
    // With a cable the own router answers in less than a millisecond: its line is at the bottom.
    page.click("more");
    page.choose("f-status", "Complete");
    page.choose("f-conn", "Cable");
    page.click("tab-checks");
    page.click("row");
    page.wait_visible("d-pings", true);
    assert_glow(&mut page, "d-pings");
    page.assert_clean();
}

/// Number of dashed lines in a chart, as the canvas tells it.
fn dashes(page: &mut Page, canvas: &str) -> u64 {
    page.frame();
    let script = format!("Number(document.getElementById('{canvas}').dataset.dashes)");
    page.eval(&script).as_u64().expect("a count")
}

// REQ-026
#[test]
fn dashed_lines_connect_over_busy_times() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    // Counts what is really drawn with the pattern of these lines. The every-minute values get
    // a break in the middle: by chance the demo may have none in this week.
    page.before_load(
        "window.dashed = {}; const draw = CanvasRenderingContext2D.prototype.stroke; \
         CanvasRenderingContext2D.prototype.stroke = function (...a) { const id = this.canvas.id; \
         if (this.getLineDash().join() === '4,3') window.dashed[id] = (window.dashed[id] ?? 0) + 1; \
         return draw.apply(this, a); }; \
         const ask = window.fetch; window.fetch = async (...a) => { \
         const r = await ask(...a); if (!String(a[0]).startsWith('/api/pulses')) return r; \
         const d = await r.json(); const third = Math.floor(d.buckets.length / 3); \
         d.buckets.splice(third, third); return new Response(JSON.stringify(d)); };",
    );
    page.go();
    page.wait_pulses();
    let checks = scsc.checks();
    let busy = |m: &Measurement| m.under_load && m.download_mbps.is_some();
    assert!(checks.iter().any(busy), "the demo has busy times");
    const CHARTS: [&str; 3] = ["c-speed", "c-pulse", "c-computer"];
    for chart in CHARTS {
        assert!(dashes(&mut page, chart) > 0, "{chart}");
        page.wait(chart, &format!("window.dashed['{chart}'] > 0"));
    }
    page.wait_visible("key-dashed", true);
    // A sentence below the charts explains them, in both views that have such lines.
    for (tab, chart) in [("tab-jitter", "c-path"), ("tab-overview", "c-waiting")] {
        page.click(tab);
        let explained = format!(
            "(() => {{ const end = document.getElementById('{chart}').getBoundingClientRect().bottom; \
             return [...document.querySelectorAll('p.hint')].some(p => p.offsetParent !== null \
             && p.getBoundingClientRect().top >= end && p.textContent.includes( \
             'A thin dashed line only connects the values before and after')); }})()"
        );
        page.wait(&format!("the sentence below {chart}"), &explained);
    }
    // Colour means the server then.
    page.choose("color-by", "Download servers");
    page.wait_visible("key-dashed", false);
    for chart in CHARTS {
        assert_eq!(dashes(&mut page, chart), 0, "{chart}");
    }
    page.choose("color-by", "Off");
    page.wait_visible("key-dashed", true);
    assert!(dashes(&mut page, "c-speed") > 0);
    page.assert_clean();
}

// REQ-026
#[test]
fn dashed_lines_change_no_axis_and_no_tooltip() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    // The time stands still, so that the page shows the same hours after loading again. The
    // numbers of the axis stand to the left of the plot, which begins at 46.
    let now = page.eval("Date.now()");
    page.before_load(&format!(
        "Date.now = () => {now}; window.axis = []; \
         const c = CanvasRenderingContext2D.prototype; const [clear, write] = [c.clearRect, c.fillText]; \
         c.clearRect = function (...a) {{ \
         if (this.canvas.id === 'c-speed') window.axis = []; return clear.apply(this, a); }}; \
         c.fillText = function (...a) {{ \
         if (this.canvas.id === 'c-speed' && a[1] < 46) window.axis.push(a[0]); \
         return write.apply(this, a); }};"
    ));
    let zoomed = |page: &mut Page| {
        page.go();
        page.click("range-day");
        page.wait_span("a day", |s| near(s.hours(), 24.0, 0.01));
        // Until these pings are there, the page may still move under the pointer.
        page.wait_pulses();
        page.focus("charts");
        page.key("+");
        page.wait_span("a part of it", |s| s.hours() < 20.0)
    };
    let span = zoomed(&mut page);
    // The last check before the visible time becomes very fast, on a busy computer. A dashed
    // line leads from there into the chart.
    page.before_load(&format!(
        "const ask = window.fetch; window.fetch = async (...a) => {{ \
         const r = await ask(...a); if (String(a[0]) !== '/api/measurements') return r; \
         const d = await r.json(); const before = d.measurements.filter(m => m.started_at_ms < {}); \
         const last = before.reduce((a, b) => a.started_at_ms > b.started_at_ms ? a : b); \
         last.under_load = true; last.download_mbps = 100000; window.changed = true; \
         return new Response(JSON.stringify(d)); }};",
        span.from
    ));
    let again = zoomed(&mut page);
    assert_eq!((again.from, again.to), (span.from, span.to));
    assert_eq!(page.eval("window.changed"), true);

    // What the chart says next to that dashed line.
    let said = |page: &mut Page, height: f64| {
        page.point("c-speed", (0.06, height));
        page.wait_visible("tip", true);
        page.frame();
        (page.eval("window.axis"), page.text("tip"))
    };
    assert!(dashes(&mut page, "c-speed") > 0);
    let with = said(&mut page, 0.5);
    let numbers = with.0.as_array().expect("the axis").iter();
    let top = numbers
        .map(|n| n.as_str().and_then(|n| n.parse().ok()).expect("a number"))
        .fold(0.0, f64::max);
    assert!(top > 0.0 && top < 10_000.0, "the axis goes to {top}");
    page.choose("color-by", "Download servers");
    page.wait_visible("key-dashed", false);
    assert_eq!(dashes(&mut page, "c-speed"), 0);
    assert_eq!(said(&mut page, 0.6), with, "the same without dashed lines");
    page.assert_clean();
}

fn assert_no_sideways(page: &mut Page, place: &str) {
    page.frame();
    let root = "document.documentElement";
    let widths = page.eval(&format!("[{root}.scrollWidth, {root}.clientWidth]"));
    assert_eq!(widths[0], widths[1], "{place}: wider than the window");
}

/// An open dialog lies over the page and never widens it, so it is measured itself.
fn assert_dialog_fits(page: &mut Page, id: &str) {
    let fits = format!(
        "(() => {{ const d = document.querySelector('[data-testid={id}]'); \
         const r = d.getBoundingClientRect(); \
         return d.scrollWidth <= d.clientWidth && r.left >= 0 && r.right <= 390; }})()"
    );
    assert_eq!(page.eval(&fits), true, "{id}: wider than the window");
}

// REQ-014
#[test]
fn a_phone_needs_no_sideways_scrolling() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open_sized(&scsc.url(), 390, 844);
    page.click("more");
    for tab in ["tab-overview", "tab-jitter", "tab-checks"] {
        page.click(tab);
        assert_no_sideways(&mut page, tab);
    }
    page.click_at("row", 0.05);
    page.wait_visible("d-pings", true);
    assert_dialog_fits(&mut page, "details");
    page.click("details-close");
    page.click("about-open");
    page.wait_visible("about", true);
    assert_dialog_fits(&mut page, "about");
    page.click("about-close");
    page.click("settings-open");
    page.wait_visible("settings", true);
    assert_dialog_fits(&mut page, "settings");
    page.assert_clean();
}

// REQ-014
#[test]
fn a_long_wifi_name_wraps_on_a_phone() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open_sized(&scsc.url(), 390, 844);
    // The demo has short names only. 32 letters are the most that a wifi name can have.
    let rename = |texts: &str| {
        format!(
            "(() => {{ const all = [...document.querySelectorAll('{texts}')]; \
             all.forEach(e => e.textContent = 'Wifi ' + 'W'.repeat(32) + ', Example Fibre'); \
             return all.filter(e => e.checkVisibility()).length; }})()"
        )
    };
    assert_eq!(page.eval(&rename("#basis, #reference-text")), 2);
    assert_no_sideways(&mut page, "a long name");
    page.click("settings-open");
    page.wait_visible("settings", true);
    let boxes = page.eval(&rename("#s-for span"));
    assert!(boxes.as_u64() > Some(0), "{boxes}");
    assert_dialog_fits(&mut page, "settings");
    page.assert_clean();
}

// REQ-012
#[test]
fn the_page_survives_a_stop_of_the_server() {
    let mut scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.assert_clean();
    // The other texts are about the last hours, which move with the clock.
    let total = |page: &mut Page| {
        let text = page.text("match-count");
        text.split_once(" of ").map(|(_, total)| total.to_string())
    };
    let before = total(&mut page);
    assert_eq!(before, Some(format!("{} checks", scsc.checks().len())));
    scsc.stop();
    // The page looks once a minute. Its clock goes ahead, so that the test need not wait.
    page.eval("(() => { const now = Date.now; Date.now = () => now() + 61000; })()");
    page.wait_visible("offline", true);
    assert_eq!(total(&mut page), before, "the old data stays");
    assert!(page.visible("headline"), "and so does the verdict");
    page.click("range-day");
    page.wait_span("a day", |s| near(s.hours(), 24.0, 0.01));

    assert!(scsc.start(), "the server starts again");
    page.wait_visible("offline", false);
    page.click("range-week");
    page.wait_pulses();
}

/// Sets a contract of 1000 Mbit/s for all connections, so that each one that is named has it.
fn set_contract(page: &mut Page) {
    page.click("settings-open");
    page.enter("s-down", "1000");
    tick_all(page, "s-for");
    page.click("settings-save");
    page.wait_text("reference", "contract");
}

// REQ-012
#[test]
fn a_filter_and_a_setting_reach_the_other_window() {
    let scsc = Scsc::with_demo();
    let checks = scsc.checks();
    let mut page = Page::open(&scsc.url());
    // The number of all checks does not move with the clock.
    page.click("range-all");
    // Until these pings are there, the page may still move under a click.
    page.wait_watched(60);
    page.open_tab();
    page.wait_watched(60);
    wait_count(&mut page, checks.len());
    assert!(!page.text("reference").contains("contract"));
    // A loaded page would forget this.
    page.eval("window.sameVisit = true");

    page.show_tab(0);
    page.choose("f-conn", "Cable");
    page.show_tab(1);
    let cable = checks.iter().filter(|m| m.conn_type == ConnType::Ethernet);
    wait_count(&mut page, cable.count());
    let chosen = page.eval("document.getElementById('f-conn').selectedOptions[0].label");
    assert_eq!(chosen, "Cable");

    page.show_tab(0);
    set_contract(&mut page);
    page.show_tab(1);
    page.wait_text("reference", "contract");
    assert_eq!(page.eval("window.sameVisit"), true, "no reload");
    page.assert_clean();
}

// REQ-012
#[test]
fn each_window_keeps_its_view_and_its_page_of_the_table() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.click("range-all");
    // Until these pings are there, the page may still move under a click.
    page.wait_watched(60);
    page.open_tab();
    page.wait_watched(60);
    page.click("tab-checks");
    page.click("page-next");
    page.click("page-next");
    page.wait_text("page", "Page 3 of ");
    let first_row = "document.querySelector('[data-testid=row]').dataset.id";
    let row = page.eval(first_row);

    // The first window stores another view and then a setting, which the second one takes over.
    page.show_tab(0);
    page.click("tab-jitter");
    set_contract(&mut page);
    page.show_tab(1);
    page.wait_text("reference", "contract");
    assert!(page.visible("rows"), "the second window shows the table");
    let place = page.text("page");
    assert!(place.starts_with("Page 3 of "), "{place}");
    assert_eq!(page.eval(first_row), row);

    page.show_tab(0);
    assert!(page.visible("jitter-panel"), "the first one its own view");
    page.assert_clean();
}

// REQ-012
#[test]
fn a_refresh_does_not_move_the_page() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open_sized(&scsc.url(), 1440, 600);
    // Days that are over: no text above the table can change its height with the clock.
    let days = page.eval(
        "[20, 5].map(ago => { const d = new Date(); d.setDate(d.getDate() - ago); \
         return d.toLocaleDateString('sv'); })",
    );
    let day = |i: usize| days[i].as_str().expect("a date").to_string();
    // The end first, so that the time only grows until the last answer (see `wait_watched`).
    page.enter("to", &day(1));
    page.enter("from", &day(0));
    page.wait_watched(16);
    page.click("tab-checks");

    // The head of the table is built again with each refresh and then gets its focus back.
    let head = "document.querySelector('[data-column=\"0\"]')";
    let focused = "document.activeElement.dataset.column ?? 'none'";
    for (focus, column) in [
        ("document.activeElement.blur()".to_string(), "none"),
        (format!("{head}.focus()"), "0"),
    ] {
        page.eval(&focus);
        page.scroll_to("page-next");
        let above = page.eval(&format!("{head}.getBoundingClientRect().bottom < 0"));
        assert_eq!(above, true, "the head is out of sight");
        assert_eq!(page.eval(focused), column);
        let before = page.eval("window.scrollY");

        // The page looks once a minute. A minute later it also shows another time.
        let updated = page.text("updated");
        page.eval("(() => { const now = Date.now; Date.now = () => now() + 61000; })()");
        let later =
            format!("document.querySelector('[data-testid=updated]').textContent !== {updated:?}");
        page.wait("a refresh", &later);
        page.frame();
        assert_eq!(page.eval("window.scrollY"), before, "focus: {column}");
        assert_eq!(page.eval(focused), column, "the focus stays");
    }
    page.assert_clean();
}

// REQ-012
#[test]
fn the_first_load_asks_side_by_side_and_shows_the_error_of_the_first_answer() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    // The first answer about the file is an error, and it comes only after the checks were
    // asked for. That second request fails later still, when nobody needs it any more.
    page.before_load(
        "window.asked = []; const ask = window.fetch; \
         const pause = ms => new Promise(r => setTimeout(r, ms)); \
         window.fetch = async (...a) => { const url = String(a[0]); \
         const again = window.asked.includes(url); window.asked.push(url); \
         if (url === '/api/info' && !again) { \
         while (!window.asked.includes('/api/measurements')) await pause(10); \
         return new Response('', {status: 500}); } \
         if (url === '/api/info' && !window.seen) window.seen = document.getElementById('state-error').textContent; \
         if (url === '/api/measurements' && !again) { await pause(300); throw new TypeError('gone'); } \
         return ask(...a); };",
    );
    // The page tries again by itself, and then it is ready.
    page.go();
    let seen = page.eval("window.seen");
    let seen = seen.as_str().expect("the text of the error");
    assert!(seen.contains("error 500 for /api/info"), "{seen}");
    assert!(!page.visible("state-error") && !page.visible("offline"));
    // Later it asks only for what is new.
    page.eval("(() => { const now = Date.now; Date.now = () => now() + 61000; })()");
    let new = "window.asked.some(url => url.startsWith('/api/measurements?from='))";
    page.wait("a request for new checks", new);
    let all = "window.asked.filter(url => url === '/api/measurements').length";
    assert_eq!(page.eval(all), 2);
    page.assert_clean();
}

// REQ-012, REQ-018
#[test]
fn the_reason_of_a_database_error_is_shown() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.before_load(
        "const ask = window.fetch; window.fetch = async (...a) => { \
         if (String(a[0]) !== '/api/info' || window.seen) return ask(...a); \
         setTimeout(() => { window.seen = document.getElementById('state-error').textContent; }, 500); \
         return new Response('{\"error\":\"a.db is damaged\"}', {status: 500}); };",
    );
    // The page tries again by itself, and then it is ready.
    page.go();
    let seen = page.eval("window.seen");
    let seen = seen.as_str().expect("the text of the error");
    assert!(seen.contains("The checks cannot be loaded"), "{seen}");
    assert!(
        seen.contains("The server reports an error: a.db is damaged"),
        "{seen}"
    );
    page.assert_clean();
}

// REQ-012
#[test]
fn another_database_on_the_same_address_replaces_all_checks() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.click("range-all");
    wait_count(&mut page, scsc.checks().len());
    page.wait_pulses();
    page.click("tab-checks");
    page.click("row");
    page.wait_visible("details", true);
    // From now on the server shows another file with as many checks at the same times. Its
    // every-minute pings never come.
    page.eval(
        "(() => { const ask = window.fetch; window.fetch = async (...a) => { \
         const url = String(a[0]); \
         if (url.startsWith('/api/pulses')) await new Promise(() => {}); \
         const answer = await ask(...a); \
         if (url !== '/api/info' && !/^\\/api\\/measurements(\\?|$)/.test(url)) return answer; \
         const d = await answer.json(); if (d.db_path) d.db_path = 'other.db'; \
         for (const m of d.measurements ?? []) m.isp = 'Other Net'; \
         return new Response(JSON.stringify(d)); }; \
         const now = Date.now; Date.now = () => now() + 61000; })()",
    );
    page.wait_text("storage", "other.db");
    page.wait_visible("details", false);
    page.wait_text("tile-outages", "no answer");
    let all_new = "[...document.querySelectorAll('[data-testid=row]')].every(r => \
                   r.textContent.includes('Other Net'))";
    page.wait("only checks of the other file", all_new);
    assert_eq!(page.options("f-isp"), ["Other Net"]);
    page.assert_clean();
}

// REQ-012
#[test]
fn a_failed_second_request_keeps_the_zoom() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    // First the server counts more checks than it gives, and when the page therefore asks for
    // all of them again, no answer comes. The next try waits until the test has zoomed.
    page.before_load(
        "window.zoomed = false; let [infos, lists] = [0, 0]; const ask = window.fetch; \
         window.fetch = async (...a) => { const url = String(a[0]); \
         if (url === '/api/measurements' && ++lists === 2) throw new TypeError('gone'); \
         if (url !== '/api/info') return ask(...a); \
         if (++infos === 1) { const d = await (await ask(...a)).json(); \
         d.measurement_count += 5; return new Response(JSON.stringify(d)); } \
         while (!window.zoomed) await new Promise(r => setTimeout(r, 10)); \
         return ask(...a); };",
    );
    page.go();
    page.wait_visible("offline", true);
    let banner = page.text("offline");
    assert!(banner.contains("Some data may be missing."), "{banner}");
    let whole = page.span();
    page.focus("charts");
    page.key("+");
    let zoomed = page.wait_span("a part of it", |s| s.hours() < whole.hours() * 0.8);
    page.eval("window.zoomed = true");
    page.wait_visible("offline", false);
    let later = page.span();
    assert!(near(later.from, zoomed.from, 2.0) && near(later.to, zoomed.to, 2.0));
    page.assert_clean();
}

// REQ-012
#[test]
fn an_empty_database_says_what_to_do() {
    let scsc = Scsc::empty();
    let mut page = Page::open(&scsc.url());
    page.wait_visible("state-empty", true);
    page.wait_text("state-empty", "scsc run");
    assert!(!page.visible("headline"), "no verdict without data");
    assert!(!page.visible("totals"), "and nothing to add up");
    page.wait_text("storage", "0 checks");
    page.wait_text("version", concat!("v", env!("CARGO_PKG_VERSION")));
    page.assert_clean();
}

/// The other tests rely on this: a watch that sees nothing would always be content.
#[test]
fn the_watch_sees_errors_and_foreign_requests() {
    let scsc = Scsc::empty();
    let mut page = Page::open(&scsc.url());
    page.assert_clean();
    page.eval("console.error('a test')");
    page.eval("document.body.setAttribute('style', 'color: red')");
    page.eval("fetch('http://example.invalid/x').catch(() => 0)");
    page.eval("fetch('/api/nothing').then(() => 0)");
    page.open_tab();
    page.eval("console.error('the other tab')");
    page.show_tab(0);
    let seen = page.problems().join("\n");
    let parts = ["a test", "style-src", "example.invalid", "404"];
    for part in parts.into_iter().chain(["the other tab"]) {
        assert!(seen.contains(part), "{part}: {seen}");
    }
}
