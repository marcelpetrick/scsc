// SPDX-License-Identifier: GPL-3.0-or-later
//! What the user does.

use scsc_core::Phase;
use scsc_core::analysis::{Filter, Metric, Settings};
use wasm_bindgen::prelude::*;
use web_sys::{
    Blob, BlobPropertyBag, Element, Event, HtmlAnchorElement, HtmlDialogElement, HtmlElement,
    HtmlInputElement, HtmlSelectElement, KeyboardEvent, MouseEvent, PointerEvent, ResizeObserver,
    Url, WheelEvent,
};

use super::app::{App, Drag, Hover, plot_width, with};
use super::dom::{self, by_id, clicked, on, on_id};
use super::draw::{LEFT, OVERVIEW, RIGHT, chart_ids};
use super::{net, panels};
use crate::csv;
use crate::data::contract_for;
use crate::series::{Mode, nearest};
use crate::state::{Prefs, Range, Tab, by_name, positive};
use crate::table::Column;
use crate::time;
use crate::view::{
    Part, Window, next_check, overview_drag, overview_part, pinch, strip_held_at, strip_is_free,
};

pub fn listen() {
    page();
    filters();
    time_axis();
    for id in chart_ids() {
        chart(id);
    }
    overview();
    panels_and_tabs();
    table_and_dialogs();
}

fn on_click(id: &str, f: impl Fn(&mut App) + 'static) {
    on_id(id, "click", move |_: MouseEvent| {
        with(&f);
    });
}

fn page() {
    on_click("retry", |app| app.last_try = 0.0);
    on_id("retry", "click", |_: MouseEvent| net::refresh());
    on_click("theme", |app| {
        app.prefs.theme = app.prefs.theme.next();
        app.save();
        panels::theme(app);
        app.redraw();
    });
    if let Ok(Some(dark)) = dom::window().match_media("(prefers-color-scheme: dark)") {
        on(&dark, "change", |_: Event| {
            with(App::redraw);
        });
    }
    let resized = Closure::<dyn FnMut()>::new(|| {
        with(App::resized);
    });
    if let Ok(observer) = ResizeObserver::new(resized.as_ref().unchecked_ref()) {
        for id in chart_ids().chain([OVERVIEW, "d-speed", "d-pings"]) {
            if let Some(canvas) = by_id::<Element>(id) {
                observer.observe(&canvas);
            }
        }
    }
    resized.forget();
    // Another zoom level or screen changes the pixel ratio without a new size.
    on(&dom::window(), "resize", |_: Event| {
        with(App::resized);
    });
    // The browser tells only the other tabs, never the one that stored something.
    on(&dom::window(), "storage", |_: Event| {
        with(App::take_over);
    });
    // The tooltip of a finger stays after the lift, until the next tap somewhere else.
    on(&dom::document(), "pointerdown", |e: PointerEvent| {
        let target = e.target().and_then(|t| t.dyn_into::<Element>().ok());
        if !target.is_some_and(|t| chart_ids().any(|id| t.id() == id)) {
            with(hide_tip);
        }
    });
    on(&dom::window(), "scroll", |_: Event| {
        with(scrolled);
    });
}

fn on_select(id: &'static str, set: impl Fn(&mut Prefs, Option<&str>) + 'static) {
    on_id(id, "change", move |_: Event| {
        let value = by_id::<HtmlSelectElement>(id)
            .map(|s| s.value())
            .unwrap_or_default();
        with(|app| {
            set(&mut app.prefs, value.strip_prefix('='));
            app.changed(false);
        });
    });
}

fn reset(app: &mut App) {
    app.prefs.filter = Filter::default();
    app.prefs.range = Range::default();
    app.changed(true);
}

fn filters() {
    on_id("presets", "click", |e: MouseEvent| {
        if let Some(range) = clicked(&e, "data-range").and_then(|name| by_name::<Range>(&name)) {
            with(|app| {
                app.prefs.range = range;
                app.changed(true);
            });
        }
    });
    // Only the changed field is read. The other one can hold a date that nobody has chosen.
    let date = |id| {
        let value = by_id::<HtmlInputElement>(id).map(|i| i.value());
        value.filter(|v| time::parse_date(v).is_some())
    };
    on_id("from", "change", move |_: Event| {
        with(|app| {
            app.prefs.range = app.prefs.range.with_from(date("from"));
            app.changed(true);
        });
    });
    on_id("to", "change", move |_: Event| {
        with(|app| {
            let from = time::date_input(app.bounds.from as i64, &dom::offset);
            app.prefs.range = app.prefs.range.with_to(date("to"), from);
            app.changed(true);
        });
    });
    let owned = |v: Option<&str>| v.map(str::to_string);
    on_select("f-conn", |p, v| p.filter.conn_type = v.and_then(by_name));
    on_select("f-isp", move |p, v| p.filter.isp = owned(v));
    on_select("f-net", move |p, v| p.filter.network = owned(v));
    on_select("f-band", |p, v| p.filter.wifi_band = v.and_then(by_name));
    on_select("f-ap", move |p, v| p.filter.access_point = owned(v));
    on_select("f-down", move |p, v| p.filter.download_server = owned(v));
    on_select("f-up", move |p, v| p.filter.upload_server = owned(v));
    on_select("f-host", move |p, v| p.filter.hostname = owned(v));
    on_select("f-status", |p, v| p.filter.status = v.and_then(by_name));
    on_id("f-busy", "change", |_: Event| {
        let hide = by_id::<HtmlInputElement>("f-busy").is_some_and(|i| i.checked());
        with(|app| {
            app.prefs.filter.hide_under_load = hide;
            app.changed(false);
        });
    });
    on_id("more", "click", |_: MouseEvent| {
        dom::with_id("more-filters", |panel| {
            let open = panel.has_attribute("hidden");
            dom::show("more-filters", open);
            dom::with_id("more", |button| {
                dom::set_attr(button, "aria-expanded", if open { "true" } else { "false" });
            });
        });
    });
    on_click("reset", reset);
    on_click("nomatch-reset", reset);
}

fn hide_tip(app: &mut App) {
    if app.hover.take().is_some() {
        app.redraw();
    }
}

fn hide_key_tip(app: &mut App) {
    if app.hover.as_ref().is_some_and(|h| h.by_key) {
        hide_tip(app);
    }
}

/// The tooltip of the keyboard does not scroll with its chart. The browser can report a scroll
/// late, so it goes only when the chart is no longer where it was.
fn scrolled(app: &mut App) {
    const MOVED: f64 = 2.0;
    let Some(h) = app.hover.as_ref().filter(|h| h.by_key) else {
        return;
    };
    let now = app.key_hover(h.canvas.clone(), h.t);
    if now.is_none_or(|now| (now.y - h.y).abs() > MOVED) {
        hide_tip(app);
    }
}

/// Middle of the visible time.
fn center(app: &App) -> f64 {
    (app.view.from + app.view.to) / 2.0
}

fn zoom(app: &mut App, factor: f64) {
    app.set_view(app.view.zoom_at(center(app), factor, &app.bounds));
}

fn pan(app: &mut App, share: f64) {
    app.set_view(app.view.pan_by(app.view.span() * share, &app.bounds));
}

fn show_all(app: &mut App) {
    app.set_view(app.bounds);
}

fn time_axis() {
    on_click("zoom-in", |app| zoom(app, 0.5));
    on_click("zoom-out", |app| zoom(app, 2.0));
    on_click("pan-left", |app| pan(app, -0.25));
    on_click("pan-right", |app| pan(app, 0.25));
    on_click("zoom-reset", show_all);
    let Ok(groups) = dom::document().query_selector_all(".plots") else {
        return;
    };
    for group in (0..groups.length()).filter_map(|i| groups.item(i)) {
        on(&group, "keydown", chart_key);
        // Later, because the focus can also move while the state is in use. By then a key can
        // have shown a new tooltip, if the focus came back from a control inside of the group.
        let own: Element = group.clone().unchecked_into();
        on(&group, "focusout", move |_: Event| {
            let own = own.clone();
            dom::later(0, move || {
                if dom::document().active_element().as_ref() != Some(&own) {
                    with(hide_key_tip);
                }
            });
        });
    }
}

fn chart_key(e: KeyboardEvent) {
    // Keys in a control inside of the group belong to that control.
    if e.target() != e.current_target() || e.ctrl_key() || e.meta_key() || e.alt_key() {
        return;
    }
    let group = e
        .current_target()
        .and_then(|t| t.dyn_into::<Element>().ok());
    let key = e.key();
    let known = with(|app| {
        match (key.as_str(), e.shift_key()) {
            ("ArrowLeft", true) => step(app, group.as_ref(), -1),
            ("ArrowRight", true) => step(app, group.as_ref(), 1),
            ("ArrowLeft", false) => pan(app, -0.1),
            ("ArrowRight", false) => pan(app, 0.1),
            ("+" | "=", _) => zoom(app, 0.7),
            ("-" | "_", _) => zoom(app, 1.0 / 0.7),
            ("0", _) => show_all(app),
            ("Enter", _) => open_hovered(app),
            ("Escape", _) => hide_tip(app),
            _ => return false,
        }
        true
    });
    if known == Some(true) {
        e.prevent_default();
    }
}

/// Goes from check to check, or from group to group, and shows the same as the pointer does.
fn step(app: &mut App, group: Option<&Element>, by: isize) {
    let canvas = group.and_then(|g| g.query_selector("canvas.plot").ok().flatten());
    let Some(canvas) = canvas else { return };
    let points = app.points(Metric::Download);
    let at = app.hover.as_ref().map(|h| h.t);
    let mode = app.mode(plot_width(&canvas));
    let Some(t) = next_check(points, at, by, &app.view, mode) else {
        return;
    };
    if !app.view.contains(t) {
        app.set_view(app.view.pan_by(t - center(app), &app.bounds));
    }
    app.hover = app.key_hover(canvas.id(), t);
    app.redraw();
}

fn open_hovered(app: &mut App) {
    let points = app.points(Metric::Download);
    let found = app
        .hover
        .as_ref()
        .and_then(|h| nearest(points, h.t, &app.view));
    // In a group of checks it would be chance which one opens. The width is that of the plot,
    // as in the drawing, or else both could disagree about what is a group.
    let canvas = app.hover.as_ref().and_then(|h| by_id::<Element>(&h.canvas));
    let single = app.mode(canvas.map_or(0.0, |c| plot_width(&c))) == Mode::Single;
    let id = found
        .filter(|_| single)
        .and_then(|i| app.shown.get(i))
        .map(|i| app.all[*i].id);
    if let Some(id) = id {
        panels::open_details(app, id);
    }
}

/// Position inside the axes and the width there.
fn place(e: &MouseEvent) -> Option<(f64, f64)> {
    let canvas: Element = e.current_target()?.dyn_into().ok()?;
    let rect = canvas.get_bounding_client_rect();
    let width = (rect.width() - LEFT - RIGHT).max(1.0);
    Some((f64::from(e.client_x()) - rect.left() - LEFT, width))
}

fn hold(e: &PointerEvent) {
    // The pointer then stays with the chart even outside of it.
    if let Some(canvas) = e
        .current_target()
        .and_then(|t| t.dyn_into::<Element>().ok())
    {
        let _ = canvas.set_pointer_capture(e.pointer_id());
    }
}

fn chart(id: &'static str) {
    on_id(id, "pointerdown", move |e: PointerEvent| {
        let Some((x, width)) = place(&e).filter(|_| e.button() == 0) else {
            return;
        };
        hold(&e);
        with(|app| {
            let strip = matches!(app.drag, Drag::Overview { .. });
            if strip && !strip_is_free(&app.pointers, e.pointer_id()) {
                return;
            }
            app.pointers.retain(|p| p.0 != e.pointer_id());
            app.pointers.push((e.pointer_id(), x));
            let t = app.view.time_at(x, width);
            app.drag = if e.shift_key() {
                let from = app.view.time_inside(x, width);
                app.selection = Some((from, from));
                Drag::Select { from }
            } else {
                Drag::Pan
            };
            point_at(app, id, &e, t);
        });
    });
    on_id(id, "pointermove", move |e: PointerEvent| {
        let Some((x, width)) = place(&e) else { return };
        with(|app| moved(app, id, &e, x, width));
    });
    on_id(id, "pointerup", |e: PointerEvent| {
        with(|app| released(app, &e, true));
    });
    on_id(id, "pointercancel", |e: PointerEvent| {
        with(|app| {
            // The browser took the finger for scrolling, so nobody asked for a tooltip.
            app.hover = None;
            released(app, &e, false);
        });
    });
    on_id(id, "pointerleave", |e: PointerEvent| {
        // A finger leaves with every lift; its tooltip should stay readable.
        if e.pointer_type() == "mouse" {
            with(hide_tip);
        }
    });
    on_id(id, "dblclick", |_: MouseEvent| {
        with(show_all);
    });
    on_id(id, "wheel", |e: WheelEvent| {
        let Some((x, width)) = place(&e) else { return };
        e.prevent_default();
        with(|app| wheel(app, &e, x, width));
    });
}

fn wheel(app: &mut App, e: &WheelEvent, x: f64, width: f64) {
    // Browsers count in pixels, lines or pages.
    let unit = match e.delta_mode() {
        WheelEvent::DOM_DELTA_LINE => 33.0,
        WheelEvent::DOM_DELTA_PAGE => 400.0,
        _ => 1.0,
    };
    let (dx, dy) = (e.delta_x() * unit, e.delta_y() * unit);
    let view = if dx.abs() > dy.abs() {
        app.view.pan_by(dx / width * app.view.span(), &app.bounds)
    } else {
        let factor = (dy.clamp(-300.0, 300.0) * 0.002).exp();
        app.view
            .zoom_at(app.view.time_at(x, width), factor, &app.bounds)
    };
    app.set_view(view);
}

fn point_at(app: &mut App, canvas: &str, e: &PointerEvent, t: f64) {
    app.hover = app.view.contains(t).then(|| Hover {
        canvas: canvas.to_string(),
        t,
        x: f64::from(e.client_x()),
        y: f64::from(e.client_y()),
        by_key: false,
    });
    app.redraw();
}

fn moved(app: &mut App, id: &str, e: &PointerEvent, x: f64, width: f64) {
    let held = app.pointers.iter().position(|p| p.0 == e.pointer_id());
    let before = app.pointers.clone();
    if let Some(i) = held {
        app.pointers[i].1 = x;
    }
    match (held, before.as_slice(), &app.drag) {
        (Some(_), [a, b], _) => {
            let new = (app.pointers[0].1, app.pointers[1].1);
            app.hover = None;
            app.set_view(pinch(&app.view, (a.1, b.1), new, width, &app.bounds));
        }
        (Some(i), _, Drag::Pan) => {
            let ms = (before[i].1 - x) / width * app.view.span();
            app.set_view(app.view.pan_by(ms, &app.bounds));
            point_at(app, id, e, app.view.time_at(x, width));
        }
        (Some(_), _, Drag::Select { from }) => {
            let t = app.view.time_inside(x, width);
            app.selection = Some((*from, t));
            app.redraw();
        }
        _ => point_at(app, id, e, app.view.time_at(x, width)),
    }
}

fn released(app: &mut App, e: &PointerEvent, finished: bool) {
    app.pointers.retain(|p| p.0 != e.pointer_id());
    let selection = app.selection.take();
    if let Some((a, b)) = selection.filter(|_| finished) {
        // A shaky click is no selection.
        if (a - b).abs() > app.view.span() / 100.0 {
            // It stands where the selection began, and the pointer is somewhere else.
            app.hover = None;
            app.set_view(Window::new(a.min(b), a.max(b)).clamped(&app.bounds));
        }
    }
    if app.pointers.is_empty() {
        app.drag = Drag::None;
    }
    app.redraw();
}

fn overview() {
    on_id(OVERVIEW, "pointerdown", |e: PointerEvent| {
        let Some((x, width)) = place(&e).filter(|_| e.button() == 0) else {
            return;
        };
        with(|app| {
            if !strip_is_free(&app.pointers, e.pointer_id()) {
                return;
            }
            hold(&e);
            let mut part = overview_part(&app.view, x, width, &app.bounds);
            if part == Part::Outside {
                let t = app.bounds.time_at(x, width);
                app.set_view(app.view.pan_by(t - center(app), &app.bounds));
                part = Part::Body;
            }
            app.pointers = vec![(e.pointer_id(), x)];
            app.drag = Drag::Overview { part };
        });
    });
    on_id(OVERVIEW, "pointermove", |e: PointerEvent| {
        let Some((x, width)) = place(&e) else { return };
        with(|app| {
            let last = strip_held_at(&app.pointers, e.pointer_id());
            let (Drag::Overview { part }, Some(last)) = (&app.drag, last) else {
                return;
            };
            let view = overview_drag(&app.view, *part, x - last, width, &app.bounds);
            app.pointers = vec![(e.pointer_id(), x)];
            app.set_view(view);
        });
    });
    for name in ["pointerup", "pointercancel"] {
        on_id(OVERVIEW, name, |e: PointerEvent| {
            with(|app| released(app, &e, false));
        });
    }
    on_id(OVERVIEW, "dblclick", |_: MouseEvent| {
        with(show_all);
    });
}

fn phase_switch(id: &str, set: impl Fn(&mut App, Phase) + 'static) {
    on_id(id, "click", move |e: MouseEvent| {
        if let Some(phase) = clicked(&e, "data-phase").and_then(|p| by_name(&p)) {
            with(|app| {
                set(app, phase);
                app.save();
            });
        }
    });
}

fn show_tab(app: &mut App, tab: Tab) {
    app.prefs.tab = tab;
    app.hover = None;
    app.save();
    panels::render(app);
}

fn panels_and_tabs() {
    on_id("tabs", "click", |e: MouseEvent| {
        if let Some(tab) = clicked(&e, "data-tab").and_then(|t| by_name(&t)) {
            with(|app| show_tab(app, tab));
        }
    });
    on_id("tabs", "keydown", |e: KeyboardEvent| {
        let step = match e.key().as_str() {
            "ArrowRight" => 1,
            "ArrowLeft" => Tab::ALL.len() - 1,
            _ => return,
        };
        let tab = with(|app| {
            let now = Tab::ALL
                .iter()
                .position(|t| *t == app.prefs.tab)
                .unwrap_or(0);
            let tab = Tab::ALL[(now + step) % Tab::ALL.len()];
            show_tab(app, tab);
            tab
        });
        if let Some(button) = tab.and_then(|t| by_id::<HtmlElement>(&format!("tab-{}", t.id()))) {
            let _ = button.focus();
        }
    });
    on_id("color-by", "change", |_: Event| {
        let value = by_id::<HtmlSelectElement>("color-by")
            .map(|s| s.value())
            .unwrap_or_default();
        with(|app| {
            app.prefs.color_by = by_name(&value);
            app.save();
            panels::server_legend(app);
            app.redraw();
        });
    });
    phase_switch("heat-switch", |app, phase| {
        app.prefs.heat = phase;
        panels::heat_map(app);
    });
    phase_switch("server-switch", |app, phase| {
        app.prefs.servers = phase;
        panels::servers(app);
    });
    on_id("server-list", "click", |e: MouseEvent| {
        let Some(name) = clicked(&e, "data-server") else {
            return;
        };
        with(|app| {
            let filter = match app.prefs.servers {
                Phase::Download => &mut app.prefs.filter.download_server,
                Phase::Upload => &mut app.prefs.filter.upload_server,
            };
            // A second click takes the filter away again.
            *filter = if filter.as_ref() == Some(&name) {
                None
            } else {
                Some(name)
            };
            app.changed(false);
        });
    });
    heat_events();
}

fn choose_cell(cell: Option<(usize, usize)>) {
    with(|app| {
        if app.heat_cell != cell {
            app.heat_cell = cell;
            panels::heat_map(app);
        }
    });
}

fn heat_events() {
    on_id("heat", "pointerover", |e: PointerEvent| {
        let cell = clicked(&e, "data-cell").and_then(|c| {
            let (day, hour) = c.split_once(',')?;
            Some((day.parse().ok()?, hour.parse().ok()?))
        });
        choose_cell(cell);
    });
    on_id("heat", "pointerleave", |_: PointerEvent| choose_cell(None));
    on_id("heat", "keydown", |e: KeyboardEvent| {
        let (days, hours) = match e.key().as_str() {
            "ArrowUp" => (6, 0),
            "ArrowDown" => (1, 0),
            "ArrowLeft" => (0, 23),
            "ArrowRight" => (0, 1),
            _ => return,
        };
        e.prevent_default();
        let next = with(|app| match app.heat_cell {
            Some((day, hour)) => ((day + days) % 7, (hour + hours) % 24),
            None => (0, 0),
        });
        choose_cell(next);
    });
}

fn table_and_dialogs() {
    on_id("table-head", "click", |e: MouseEvent| {
        let column = clicked(&e, "data-column")
            .and_then(|i| i.parse::<usize>().ok())
            .and_then(|i| Column::ALL.get(i).copied());
        if let Some(column) = column {
            with(|app| {
                app.table.sort_by(column);
                panels::render_table(app);
            });
        }
    });
    on_click("page-back", |app| {
        app.table.page = app.table.page.saturating_sub(1);
        panels::render_table(app);
    });
    on_click("page-next", |app| {
        app.table.page += 1;
        panels::render_table(app);
    });
    on_id("rows", "click", |e: MouseEvent| {
        if let Some(id) = clicked(&e, "data-id").and_then(|i| i.parse().ok()) {
            with(|app| panels::open_details(app, id));
        }
    });
    on_click("csv", |app| {
        let (from, to) = (app.bounds.from as i64, app.bounds.to as i64);
        let day = |t| time::date_input(t, &dom::offset);
        let name = format!("scsc-{}-to-{}.csv", day(from), day(to));
        download(&name, &csv::export(&app.checks()));
    });
    on_id("details-close", "click", |_: MouseEvent| {
        if let Some(d) = by_id::<HtmlDialogElement>("details") {
            d.close();
        }
    });
    on_id("details", "close", |_: Event| {
        // Not inside of `with`: a new focus can call other listeners at once.
        if let Some(detail) = with(|app| app.detail.take()).flatten() {
            dom::focus_if_lost("rows", &detail.id.to_string());
        }
    });
    on_click("about-open", |_| panels::open_dialog("about"));
    on_click("settings-open", |app| panels::open_settings(app));
    on_id("settings", "close", |_: Event| {
        let saved = by_id::<HtmlDialogElement>("settings").filter(|d| d.return_value() == "save");
        if let Some(dialog) = saved {
            // Escape keeps the last value, so it must not say "save" next time.
            dialog.set_return_value("");
            save_settings();
        }
    });
}

fn save_settings() {
    let number = |id| by_id::<HtmlInputElement>(id).and_then(|i| positive(&i.value()));
    let usual = Settings::default();
    let (down, up) = (number("s-down"), number("s-up"));
    let settings = Settings {
        contract_down_mbps: down,
        contract_up_mbps: up,
        contract_for: contract_for(panels::contract_chosen(), down, up),
        slow_below: number("s-slow").map_or(usual.slow_below, |p| p / 100.0),
        high_jitter_ms: number("s-jitter").unwrap_or(usual.high_jitter_ms),
        ..usual
    };
    with(|app| {
        app.prefs.settings = settings;
        app.changed(false);
    });
}

fn download(name: &str, text: &str) {
    let options = BlobPropertyBag::new();
    options.set_type("text/csv;charset=utf-8");
    let parts = js_sys::Array::of1(&text.into());
    let Ok(blob) = Blob::new_with_str_sequence_and_options(&parts, &options) else {
        return;
    };
    let Ok(url) = Url::create_object_url_with_blob(&blob) else {
        return;
    };
    let link: HtmlAnchorElement = dom::make("a", "", "").unchecked_into();
    link.set_href(&url);
    link.set_download(name);
    link.click();
    // Some browsers read the data only after the click.
    dom::later(10_000, move || {
        let _ = Url::revoke_object_url(&url);
    });
}
