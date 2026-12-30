// SPDX-License-Identifier: GPL-3.0-or-later
//! Everything on the page that is not a canvas.

use scsc_core::analysis::*;
use scsc_core::{ConnType, Measurement, Phase, Status};
use wasm_bindgen::JsCast;
use web_sys::{HtmlDialogElement, HtmlElement, HtmlInputElement, HtmlSelectElement};

use super::app::{App, Detail, Samples};
use super::dom::{self, add, by_id, make, percent, set_attr, set_text, show, with_id};
use super::net;
use crate::data::{choices, contract_boxes, jitter_facts, page_state, shown_limits};
use crate::details;
use crate::format::{megabytes, number, value};
use crate::scale::heat_level;
use crate::state::{Range, Tab, Theme, from_json, more_filters, name_of, to_json};
use crate::table::{Column, PAGE, connection, page_count};
use crate::text::{self, Mood};
use crate::tiles::{Shown, Tone, tiles};
use crate::time;
use crate::totals;

const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

pub fn render(app: &mut App) {
    state(app);
    theme(app);
    controls(app);
    show("nomatch", app.shown.is_empty());
    show("results", !app.shown.is_empty());
    show("tiles", !app.shown.is_empty());
    headline(app);
    since_the_beginning(app);
    tabs(app);
    heat_map(app);
    servers(app);
    server_legend(app);
    factors(app);
    render_pulses(app);
    render_table(app);
    app.redraw();
}

/// The parts that also change with new every-minute pings.
pub fn render_pulses(app: &App) {
    render_tiles(app);
    no_match(app);
    jitter(app);
    pulse_note(app);
}

fn state(app: &App) {
    let state = page_state(
        !app.all.is_empty(),
        app.info.is_some(),
        app.failed.is_some(),
    );
    with_id("app", |e| set_attr(e, "data-state", state));
    show("state-loading", state == "loading");
    show("state-empty", state == "empty");
    show("state-error", state == "error");
    show("content", state == "ready");
    let problem = app.failed.clone().unwrap_or_default();
    with_id("state-error", |e| {
        let title = text::error_title(&problem);
        let heading = e.query_selector("h2").ok().flatten();
        if let Some(h) = heading.filter(|h| h.text_content().as_deref() != Some(title)) {
            h.set_text_content(Some(title));
        }
    });
    set_text("error-text", &problem);
    let answered = |ms: f64| text::answered_at(ms as i64, dom::now() as i64, &dom::offset);
    let last = app.last_answer.map(answered);
    show("offline", app.failed.is_some());
    set_text("offline", &text::offline(&problem, last.as_deref()));
    let updated = last.map(|last| format!("Updated {last}"));
    set_text("updated", &updated.unwrap_or_default());
    if let Some(info) = &app.info {
        let checks = info.measurement_count;
        let text = format!(
            "SCSC {} \u{b7} {checks} checks \u{b7} {} of {} used \u{b7} {}",
            info.version,
            megabytes(info.db_size_bytes),
            megabytes(info.db_max_bytes),
            info.db_path
        );
        set_text("storage", &text);
        set_text("version", &format!("v{}", info.version));
        set_text("about-version", &format!("Version {}", info.version));
    }
    show("about-version", app.info.is_some());
}

pub fn theme(app: &App) {
    set_text("theme", app.prefs.theme.label());
    let Some(root) = dom::document().document_element() else {
        return;
    };
    match app.prefs.theme {
        Theme::System => {
            let _ = root.remove_attribute("data-theme");
        }
        other => set_attr(&root, "data-theme", &name_of(&other)),
    }
}

fn press(container: &str, attribute: &str, active: &str) {
    let Some(e) = by_id::<HtmlElement>(container) else {
        return;
    };
    let buttons = e.children();
    for button in (0..buttons.length()).filter_map(|i| buttons.item(i)) {
        let on = button.get_attribute(attribute).as_deref() == Some(active);
        set_attr(&button, "aria-pressed", if on { "true" } else { "false" });
    }
}

/// Fills a choice. The first entry lets everything through; the values of all others start
/// with "=", so that an empty name is still a name. With nothing to choose it is hidden.
fn fill(id: &str, options: &[(String, String)], chosen: Option<String>) {
    let Some(select) = by_id::<HtmlSelectElement>(id) else {
        return;
    };
    let mut options = options.to_vec();
    // A stored choice stays visible even when no check has it any more.
    if let Some(c) = chosen
        .as_ref()
        .filter(|c| !options.iter().any(|o| o.0 == **c))
    {
        options.push((c.clone(), c.clone()));
    }
    show(
        &format!("{id}-field"),
        options.len() > 1 || chosen.is_some(),
    );
    // Rebuilding would close an open list, so it happens only when the entries changed.
    let signature = format!("{options:?}");
    if select.get_attribute("data-entries").as_deref() != Some(&signature) {
        dom::clear(&select);
        let entry = |value: &str, label: &str| {
            let option = make("option", "", label);
            set_attr(&option, "value", value);
            add(&select, &option);
        };
        entry("", "All");
        for (value, label) in &options {
            entry(&format!("={value}"), label);
        }
        set_attr(&select, "data-entries", &signature);
    }
    let value = chosen.map_or_else(String::new, |c| format!("={c}"));
    if select.value() != value {
        select.set_value(&value);
    }
}

fn set_input(id: &str, value: &str) {
    if let Some(input) = by_id::<HtmlInputElement>(id).filter(|i| i.value() != value) {
        input.set_value(value);
    }
}

/// The two date fields. An open side is empty. The field with the id `typed` stays as it is.
pub fn dates(app: &App, typed: Option<&str>) {
    let (from, to) = match &app.prefs.range {
        Range::Custom { from, to } => (
            from.clone().unwrap_or_default(),
            to.clone().unwrap_or_default(),
        ),
        _ => (
            time::date_input(app.bounds.from as i64, &dom::offset),
            time::date_input(app.bounds.to as i64, &dom::offset),
        ),
    };
    for (id, date) in [("from", from), ("to", to)] {
        if typed != Some(id) {
            set_input(id, &date);
        }
    }
}

fn controls(app: &App) {
    press("presets", "data-range", &name_of(&app.prefs.range));
    // While a date is being typed, writing into the field would destroy it.
    let typed = dom::document().active_element().map(|e| e.id());
    dates(app, typed.as_deref());
    let names = |field: fn(&Measurement) -> Option<&str>| -> Vec<(String, String)> {
        choices(&app.all, field)
            .into_iter()
            .map(|(n, _)| (n.clone(), n))
            .collect()
    };
    let f = &app.prefs.filter;
    fill(
        "f-conn",
        &conn_types(app),
        f.conn_type.as_ref().map(name_of),
    );
    fill("f-isp", &names(|m| m.isp.as_deref()), f.isp.clone());
    fill("f-net", &names(|m| m.ssid.as_deref()), f.network.clone());
    fill("f-band", &bands(app), f.wifi_band.as_ref().map(name_of));
    fill(
        "f-ap",
        &names(|m| m.wifi_ap.as_deref()),
        f.access_point.clone(),
    );
    fill(
        "f-down",
        &names(|m| m.download_server.as_deref()),
        f.download_server.clone(),
    );
    fill(
        "f-up",
        &names(|m| m.upload_server.as_deref()),
        f.upload_server.clone(),
    );
    fill("f-host", &names(|m| Some(&m.hostname)), f.hostname.clone());
    fill("f-status", &statuses(app), f.status.as_ref().map(name_of));
    let active = more_filters(f);
    let more = match active {
        0 => "More filters".to_string(),
        n => format!("More filters ({n})"),
    };
    set_text("more", &more);
    if let Some(busy) = by_id::<HtmlInputElement>("f-busy") {
        busy.set_checked(f.hide_under_load);
    }
    if let Some(color) = by_id::<HtmlSelectElement>("color-by") {
        color.set_value(&app.prefs.color_by.as_ref().map(name_of).unwrap_or_default());
    }
    let count = format!("{} of {} checks", app.shown.len(), app.all.len());
    set_text("match-count", &count);
}

fn conn_types(app: &App) -> Vec<(String, String)> {
    use ConnType as C;
    let there = |c: &C| app.all.iter().any(|m| m.conn_type == *c);
    [C::Wifi, C::Ethernet, C::Cellular, C::Vpn, C::Other, C::None]
        .into_iter()
        .filter(there)
        .map(|c| (name_of(&c), text::conn_type(c).to_string()))
        .collect()
}

fn bands(app: &App) -> Vec<(String, String)> {
    let there = |b: &Band| {
        app.all
            .iter()
            .any(|m| m.wifi_freq_mhz.and_then(Band::of) == Some(*b))
    };
    [Band::Ghz2, Band::Ghz5, Band::Ghz6]
        .into_iter()
        .filter(there)
        .map(|b| (name_of(&b), b.label().to_string()))
        .collect()
}

fn statuses(app: &App) -> Vec<(String, String)> {
    [Status::Ok, Status::Partial, Status::Failed]
        .into_iter()
        .filter(|s| app.all.iter().any(|m| m.status == *s))
        .map(|s| (name_of(&s), text::status(s).to_string()))
        .collect()
}

fn headline(app: &App) {
    let set = &app.settings();
    let now = dom::now() as i64;
    let end = app.limits().1.unwrap_or(now).min(now);
    // "Usual" needs earlier checks too, so the start of the chosen time does not count here.
    let filter = app.prefs.filter.for_day_report();
    let checks: Vec<&Measurement> = app.all.iter().filter(|m| filter.matches(m)).collect();
    let day = |phase| day_report(&checks, phase, set, end);
    let until_now = now - end < time::HOUR;
    let stored = text::Stored::of(&app.all, end);
    let (down, up) = (day(Phase::Download), day(Phase::Upload));
    let (mood, line, basis) = text::headline(&down, &up, until_now, &stored, &dom::offset);
    set_text("headline", &line);
    set_text("basis", &basis);
    let (class, icon) = match mood {
        Mood::Good => ("icon good", "\u{2713}"),
        Mood::Warn => ("icon warn", "!"),
        Mood::Bad => ("icon bad", "\u{2193}"),
        Mood::Unknown => ("icon", "?"),
    };
    with_id("headline-icon", |e| e.set_class_name(class));
    set_text("headline-icon", icon);
    let day = [&down, &up];
    let (Some(down), Some(up)) = (app.summary(Phase::Download), app.summary(Phase::Upload)) else {
        return;
    };
    let usual = text::usual_speeds(&down.usual, &up.usual);
    show("reference", usual.is_some());
    show(
        "reference-key",
        [down, up].iter().any(|s| s.usual.line().is_some()),
    );
    set_text("reference-text", &usual.unwrap_or_default());
    with_id("insights", |list| {
        dom::clear(list);
        for line in text::insights([down, up], day, &dom::offset) {
            add(list, &make("li", "", &line));
        }
    });
}

/// Whether the filters or the time leave nothing to show, and the way back.
fn no_match(app: &App) {
    let (from_ms, to_ms) = app.limits();
    let time = Filter {
        from_ms,
        to_ms,
        ..Filter::default()
    };
    let answer = text::no_match(
        app.all.iter().filter(|m| time.matches(m)).count(),
        app.prefs.filter != Filter::default(),
        app.prefs.range == Range::default(),
        app.all.last().map(|m| m.started_at_ms),
        app.range_pulses.as_ref().map_or(0, |p| p.watched_ms),
        &dom::offset,
    );
    set_text("nomatch-title", answer.title);
    set_text("nomatch-text", &answer.text);
    show("nomatch-reset", answer.button.is_some());
    set_text("nomatch-reset", answer.button.unwrap_or_default());
}

fn render_tiles(app: &App) {
    let (Some(down), Some(up)) = (app.summary(Phase::Download), app.summary(Phase::Upload)) else {
        return;
    };
    let list = tiles(&Shown {
        now: &app.checks(),
        earlier: app.earlier().as_deref(),
        known: &app.settings().known,
        speeds: [down, up],
        pulses: app.range_pulses.as_ref(),
        from_ms: app.bounds.from as i64,
        span_ms: (app.bounds.to - app.bounds.from) as i64,
        picked: app.prefs.filter.picks_connection(),
    });
    with_id("tiles", |parent| {
        dom::clear(parent);
        for tile in list {
            let card = make("div", "glass tile", "");
            set_attr(&card, "data-testid", &format!("tile-{}", tile.id));
            add(&card, &make("span", "label", tile.label));
            let known = !tile.value.is_empty();
            let number = make(
                "span",
                "number",
                if known { &tile.value } else { "\u{2013}" },
            );
            if known && !tile.unit.is_empty() {
                add(&number, &make("small", "", &format!(" {}", tile.unit)));
            }
            add(&card, &number);
            let (class, icon) = match tile.tone {
                Tone::Good => ("note good", "\u{2713} "),
                Tone::Bad => ("note bad", "! "),
                Tone::Neutral => ("note", ""),
            };
            add(&card, &make("span", class, &format!("{icon}{}", tile.note)));
            add(parent, &card);
        }
    });
}

/// Only new data changes these numbers, never a filter.
fn since_the_beginning(app: &App) {
    let info = app.info.as_ref();
    let strip = info.and_then(|i| totals::strip(&i.totals, &dom::offset));
    show("totals", strip.is_some());
    let Some(strip) = strip else { return };
    set_text("totals-since", &strip.since);
    with_id("totals-numbers", |list| {
        dom::clear(list);
        for (label, value) in &strip.numbers {
            let pair = make("div", "", "");
            add(&pair, &make("dt", "", label));
            add(&pair, &make("dd", "", value));
            add(list, &pair);
        }
    });
}

fn tabs(app: &App) {
    for tab in Tab::ALL {
        let on = tab == app.prefs.tab;
        show(&format!("panel-{}", tab.id()), on);
        with_id(&format!("tab-{}", tab.id()), |e| {
            set_attr(e, "aria-selected", if on { "true" } else { "false" });
            e.set_tab_index(if on { 0 } else { -1 });
        });
    }
}

fn pulse_note(app: &App) {
    let f = &app.prefs.filter;
    let filtered = f.any_time() != Filter::default();
    let mut note = String::from(
        "Every minute: one ping to each point and a look at this computer, paused during a check.",
    );
    if f.picks_connection() {
        note.push_str(
            " The filters above, such as provider or network, do not apply to these pings, so \
             they have no say in where the jitter starts.",
        );
    } else if filtered {
        note.push_str(" The filters above do not apply to these pings.");
    } else {
        note.push_str(" Only the time applies to these pings, not the other filters.");
    }
    set_text("pulse-note", &note);
}

/// Text for one cell of the heat map.
fn cell_text(day: usize, hour: usize, spread: Option<&Spread>) -> String {
    let when = format!("{} {hour}-{} h", DAYS[day % 7], hour + 1);
    match spread {
        Some(s) => format!(
            "{when}: median {} Mbit/s, {} {}",
            number(s.median),
            s.count,
            if s.count == 1 { "check" } else { "checks" }
        ),
        None => format!("{when}: no speed measured without load"),
    }
}

/// Class and text above one column of the heat map. There is room for each sixth hour only;
/// the others are for screen readers.
fn hour_label(hour: usize) -> (&'static str, String) {
    let class = if hour.is_multiple_of(6) { "" } else { "sr" };
    (class, hour.to_string())
}

pub fn heat_map(app: &App) {
    press("heat-switch", "data-phase", &name_of(&app.prefs.heat));
    let grid = by_weekday_hour(&app.checks(), Metric::speed(app.prefs.heat));
    let medians = || grid.iter().flatten().flatten().map(|s| s.median);
    let (min, max) = (
        medians().fold(f64::INFINITY, f64::min),
        medians().fold(0.0, f64::max),
    );
    let known = max >= min;
    set_text(
        "heat-min",
        &if known {
            format!("{} Mbit/s", number(min))
        } else {
            String::new()
        },
    );
    set_text(
        "heat-max",
        &if known { number(max) } else { "no data".into() },
    );
    with_id("heat", |table| {
        dom::clear(table);
        let head = make("tr", "", "");
        add(&head, &make("th", "", ""));
        for hour in 0..24 {
            let (class, label) = hour_label(hour);
            let cell = make("th", "", "");
            add(&cell, &make("span", class, &label));
            set_attr(&cell, "scope", "col");
            add(&head, &cell);
        }
        add(table, &head);
        for (day, hours) in grid.iter().enumerate() {
            let row = make("tr", "", "");
            let name = make("th", "", DAYS[day]);
            set_attr(&name, "scope", "row");
            add(&row, &name);
            for (hour, spread) in hours.iter().enumerate() {
                let class = spread.map_or("none".to_string(), |s| {
                    format!("h{}", heat_level(s.median, min, max))
                });
                let cell = make("td", &class, "");
                if app.heat_cell == Some((day, hour)) {
                    let _ = cell.class_list().add_1("on");
                }
                set_attr(&cell, "data-cell", &format!("{day},{hour}"));
                let short = spread.map_or("none".to_string(), |s| number(s.median));
                add(&cell, &make("span", "sr", &short));
                add(&row, &cell);
            }
            add(table, &row);
        }
    });
    let cell = app
        .heat_cell
        .map(|(day, hour)| cell_text(day, hour, grid[day % 7][hour % 24].as_ref()));
    let mixed = connections_of_part(&app.checks(), &app.settings().known).len();
    set_text("heat-readout", &text::heat_readout(cell, mixed));
}

/// This panel leaves out its own server filter: with only one server left there would be
/// nothing to compare.
pub fn servers(app: &App) {
    let phase = app.prefs.servers;
    press("server-switch", "data-phase", &name_of(&phase));
    let (from_ms, to_ms) = shown_limits(app.limits(), &app.bounds);
    let mut filter = Filter {
        from_ms,
        to_ms,
        ..app.prefs.filter.clone()
    };
    let own = match phase {
        Phase::Download => filter.download_server.take(),
        Phase::Upload => filter.upload_server.take(),
    };
    let checks: Vec<&Measurement> = app.all.iter().filter(|m| filter.matches(m)).collect();
    let report = by_server_of_part(&checks, &app.settings().known, phase);
    set_text("server-verdict", &text::server_verdict(&report.verdict));
    let max = report.rows.iter().map(|r| r.spread.p90).fold(1.0, f64::max);
    with_id("server-list", |list| {
        dom::keep_focus(list, || {
            dom::clear(list);
            for row in &report.rows {
                let button = make("button", "", "");
                set_attr(&button, "type", "button");
                set_attr(&button, "data-server", &row.name);
                set_attr(&button, "data-focus", &row.name);
                let pressed = own.as_ref() == Some(&row.name);
                set_attr(
                    &button,
                    "aria-pressed",
                    if pressed { "true" } else { "false" },
                );
                add(&button, &make("span", "name", &row.name));
                add(&button, &server_track(row, report.overall_mbps, max, phase));
                add(&button, &make("span", "text", &text::server_row(row)));
                let item = make("li", "", "");
                add(&item, &button);
                add(list, &item);
            }
        });
    });
}

fn server_track(row: &ServerStat, overall: Option<f64>, max: f64, phase: Phase) -> HtmlElement {
    let track = make(
        "span",
        if phase == Phase::Upload {
            "track up"
        } else {
            "track"
        },
        "",
    );
    let part = |class: &str, left: f64| {
        let e = make("i", class, "");
        dom::set_style(&e, "left", &percent(left / max));
        add(&track, &e);
        e
    };
    let range = part("range", row.spread.p10);
    dom::set_style(
        &range,
        "width",
        &percent((row.spread.p90 - row.spread.p10) / max),
    );
    if let Some(all) = overall {
        part("all", all);
    }
    part("dot", row.spread.median);
    dom::set_style(&track, "display", "block");
    track
}

pub fn server_legend(app: &App) {
    with_id("server-legend", |list| {
        dom::clear(list);
        // The colours of the servers would contradict those of the two directions.
        // Lines without a colour of their own have no dashes (REQ-026).
        for id in ["key-down", "key-up", "key-dashed"] {
            show(id, app.prefs.color_by.is_none());
        }
        let Some(phase) = app.prefs.color_by else {
            return;
        };
        let entry = |class: &str, name: &str| {
            let item = make("li", "", "");
            add(&item, &make("i", &format!("key {class}"), ""));
            add(&item, &make("span", "", name));
            add(list, &item);
        };
        for (i, name) in app.prefs.slots(phase).iter().enumerate() {
            entry(&format!("c{i}"), name);
        }
        let slots = app.prefs.slots(phase);
        let rest: Vec<String> = choices(&app.all, |m| match phase {
            Phase::Download => m.download_server.as_deref(),
            Phase::Upload => m.upload_server.as_deref(),
        })
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| !slots.contains(name))
        .collect();
        entry("", &text::other_servers(&rest));
    });
}

fn bar_row(label: &str, value: &str, share: f64, class: &str, note: &str) -> HtmlElement {
    let item = make("li", "", "");
    let head = make("div", "bar-row", "");
    add(&head, &make("strong", "", label));
    add(&head, &make("span", "", value));
    add(&item, &head);
    let bar = make("div", class, "");
    let fill = make("i", "", "");
    dom::set_style(&fill, "width", &percent(share));
    add(&bar, &fill);
    add(&item, &bar);
    if !note.is_empty() {
        add(&item, &make("p", "muted hint", note));
    }
    item
}

fn jitter(app: &App) {
    let checks = app.checks();
    let set = &app.prefs.settings;
    let own = jitter_origins(&checks, set);
    // The pings do not say which connection they used.
    let picked = app.prefs.filter.picks_connection();
    let hours = app.range_pulses.as_ref().filter(|_| !picked);
    let pulses = pulse_origins(hours.map_or(&[], |p| &p.jitter), set);
    let bloat = [Phase::Download, Phase::Upload].map(|p| (p, bufferbloat(&checks, p)));
    let facts = |origin| jitter_facts(&checks, origin, set);
    let answer = text::jitter_answer(own.main(), pulses.main(), facts);
    set_text("jitter-verdict", &answer.sentence);
    let hint = answer
        .hint
        .map_or(String::new(), |h| format!("What to try: {h}"));
    set_text("jitter-hint", &hint);
    with_id("origins", |list| {
        dom::clear(list);
        let share = |s: &OriginShares, o| s.count(o) as f64 / s.total().max(1) as f64;
        for origin in Origin::ALL {
            let part = share(&own, origin);
            let mut text = format!("{:.0} % of the checks", part * 100.0);
            if pulses.total() > 0 {
                let part = share(&pulses, origin) * 100.0;
                text.push_str(&format!(
                    " \u{b7} {part:.0} % of the hours watched every minute"
                ));
            }
            let class = if matches!(origin, Origin::Calm | Origin::Unknown) {
                "bar calm"
            } else {
                "bar"
            };
            add(list, &bar_row(text::origin(origin), &text, part, class, ""));
        }
    });
    with_id("bloat", |list| {
        dom::clear(list);
        for (phase, b) in bloat {
            add(list, &make("li", "", &text::bufferbloat(phase, b)));
        }
    });
    set_text("loss-origin", &text::loss(loss_place(&checks)));
}

/// Apart from the pulses, because it takes the longest and does not depend on them.
fn factors(app: &App) {
    let report = jitter_factors(&app.checks());
    with_id("factors", |list| {
        dom::clear(list);
        for f in report.found.iter().filter(|f| f.mirrors.is_none()) {
            let strength = format!("strength {:.0} of 100", f.strength * 100.0);
            let mut note = text::factor(f);
            if let Some(mirrors) = text::mirrors(&report, f.factor) {
                note = format!("{note} {mirrors}");
            }
            let row = bar_row(f.factor.label(), &strength, f.strength, "bar", &note);
            add(list, &row);
        }
    });
    let note = match (report.tested, report.found.is_empty()) {
        (0, _) => "Not enough data: this needs groups of at least 10 checks.".to_string(),
        (n, true) => format!("{n} factors compared, none goes clearly together with jitter."),
        (n, false) => format!(
            "{n} factors compared, only clear ones are listed. Going together does not prove \
             a cause: test one change at a time."
        ),
    };
    set_text("factors-note", &note);
}

pub fn render_table(app: &mut App) {
    let rows = app.checks().len();
    app.table.page = app.table.page.min(page_count(rows) - 1);
    let table = app.table;
    let checks = table.sorted(&app.checks());
    with_id("table-head", |head| {
        dom::keep_focus(head, || {
            dom::clear(head);
            for (i, column) in Column::ALL.into_iter().enumerate() {
                let cell = make("th", "", "");
                set_attr(&cell, "scope", "col");
                let active = column == table.column;
                let (order, arrow) = match (active, table.descending) {
                    (true, true) => ("descending", " \u{2193}"),
                    (true, false) => ("ascending", " \u{2191}"),
                    _ => ("none", ""),
                };
                set_attr(&cell, "aria-sort", order);
                let button = make("button", "", &format!("{}{arrow}", column.label()));
                set_attr(&button, "type", "button");
                set_attr(&button, "data-column", &i.to_string());
                set_attr(&button, "data-focus", &i.to_string());
                add(&cell, &button);
                add(head, &cell);
            }
        });
    });
    with_id("rows", |body| {
        dom::keep_focus(body, || {
            dom::clear(body);
            for m in checks.iter().skip(table.page * PAGE).take(PAGE) {
                add(body, &table_row(app, m));
            }
        });
    });
    set_text(
        "page",
        &format!("Page {} of {}", table.page + 1, page_count(rows)),
    );
    for (id, off) in [
        ("page-back", table.page == 0),
        ("page-next", table.page + 1 >= page_count(rows)),
    ] {
        if let Some(b) = by_id::<web_sys::HtmlButtonElement>(id) {
            b.set_disabled(off);
        }
    }
}

fn table_row(app: &App, m: &Measurement) -> HtmlElement {
    let row = make("tr", "", "");
    set_attr(&row, "data-id", &m.id.to_string());
    set_attr(&row, "data-testid", "row");
    let time = make("td", "", "");
    let button = make(
        "button",
        "",
        &time::date_time(m.started_at_ms, &dom::offset),
    );
    set_attr(&button, "type", "button");
    set_attr(&button, "data-focus", &m.id.to_string());
    add(&time, &button);
    if m.under_load {
        add(&time, &make("span", "muted", " \u{25cb} busy"));
    }
    if m.status == Status::Failed {
        let failed = format!(" \u{25a0} {}", text::status(m.status).to_lowercase());
        add(&time, &make("span", "muted", &failed));
    }
    add(&row, &time);
    let slow = |phase| {
        if app.is_slow(m, phase) {
            " \u{25bc} slow"
        } else {
            ""
        }
    };
    let known = |v: &Option<String>| v.clone().unwrap_or_else(|| "not known".into());
    let cells = [
        format!(
            "{}{}",
            value(m.download_mbps, "Mbit/s"),
            slow(Phase::Download)
        ),
        format!("{}{}", value(m.upload_mbps, "Mbit/s"), slow(Phase::Upload)),
        value(m.ping_ms, "ms"),
        value(m.ping_jitter_ms, "ms"),
        value(m.packet_loss_pct, "%"),
        connection(m),
        known(&m.isp),
        known(&m.download_server),
        known(&m.upload_server),
    ];
    for text in &cells {
        add(&row, &make("td", "", text));
    }
    row
}

pub fn open_details(app: &mut App, id: i64) {
    let Some(m) = app.check(id) else { return };
    set_text(
        "details-title",
        &format!(
            "Check of {}",
            time::date_time(m.started_at_ms, &dom::offset)
        ),
    );
    with_id("details-body", |body| {
        dom::clear(body);
        for group in details::groups(m, &app.prefs.settings, &dom::offset) {
            let section = make("section", "", "");
            add(&section, &make("h3", "", group.title));
            let list = make("dl", "", "");
            for (name, value) in &group.rows {
                add(&list, &make("dt", "", name));
                add(&list, &make("dd", "", value));
            }
            add(&section, &list);
            add(body, &section);
        }
    });
    app.hover = None;
    app.detail = Some(Detail {
        id,
        samples: Samples::Loading,
    });
    render_samples(app);
    open_dialog("details");
    net::load_samples(id);
    app.redraw();
}

pub fn render_samples(app: &App) {
    let Some(detail) = &app.detail else { return };
    let (text, ready) = match &detail.samples {
        Samples::Loading => ("Loading the single values ...".to_string(), false),
        Samples::Failed(e) => (format!("The single values are missing. {e}"), false),
        Samples::Ready(s) if s.samples.is_empty() && s.pings.is_empty() => (
            "No single values are stored for this check.".to_string(),
            false,
        ),
        Samples::Ready(_) => (String::new(), true),
    };
    set_text("samples-state", &text);
    show("samples", ready);
}

pub fn open_settings(app: &App) {
    let set = &app.prefs.settings;
    let speed = |v: Option<f64>| v.map(|v| v.to_string()).unwrap_or_default();
    set_input("s-down", &speed(set.contract_mbps(Phase::Download)));
    set_input("s-up", &speed(set.contract_mbps(Phase::Upload)));
    contract_choices(app);
    set_input("s-slow", &format!("{:.0}", set.slow_share() * 100.0));
    set_input("s-jitter", &set.jitter_limit().to_string());
    open_dialog("settings");
}

/// The browser closes it with Escape and gives the focus back.
pub fn open_dialog(id: &str) {
    if let Some(dialog) = by_id::<HtmlDialogElement>(id).filter(|d| !d.open()) {
        let _ = dialog.show_modal();
    }
}

pub fn close_dialog(id: &str) {
    if let Some(dialog) = by_id::<HtmlDialogElement>(id).filter(|d| d.open()) {
        dialog.close();
    }
}

/// One box for each known connection.
fn contract_choices(app: &App) {
    let known = connections(&app.all.iter().collect::<Vec<_>>());
    let shown = connections_of_part(&app.checks(), &known);
    let boxes = contract_boxes(&app.prefs.settings, known, &shown);
    with_id("s-for", |list| {
        dom::clear(list);
        for (i, (connection, on)) in boxes.iter().enumerate() {
            let label = make("label", "check", "");
            let input = make("input", "", "");
            set_attr(&input, "type", "checkbox");
            set_attr(&input, "data-testid", &format!("s-for-{i}"));
            set_attr(&input, "value", &to_json(connection));
            if *on {
                set_attr(&input, "checked", "");
            }
            add(&label, &input);
            add(&label, &make("span", "", &text::connection(connection)));
            add(list, &label);
        }
    });
}

/// The connections whose box is ticked.
pub fn contract_chosen() -> Vec<Connection> {
    let Some(list) = by_id::<HtmlElement>("s-for") else {
        return Vec::new();
    };
    let labels = list.children();
    (0..labels.length())
        .filter_map(|i| labels.item(i)?.first_element_child())
        .filter_map(|e| e.dyn_into::<HtmlInputElement>().ok())
        .filter(HtmlInputElement::checked)
        .filter_map(|input| from_json(&input.value()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // REQ-014
    #[test]
    fn every_hour_of_the_heat_map_has_a_name() {
        for hour in 0..24 {
            let (class, text) = hour_label(hour);
            assert_eq!(text, hour.to_string());
            // There is room for four numbers only. The others are for screen readers.
            assert_eq!(class == "sr", hour % 6 != 0, "{hour}");
        }
    }

    // REQ-014
    #[test]
    fn the_heat_map_is_named_by_its_heading() {
        let page = include_str!("../../../../web/static/index.html");
        let (_, table) = page.split_once("<table id=\"heat\"").expect("the table");
        let (table, _) = table.split_once('>').expect("the end of its tag");
        assert!(table.contains("aria-labelledby=\"heat-title\""), "{table}");
        assert!(page.contains("<h2 id=\"heat-title\">By weekday and hour</h2>"));
    }
}
