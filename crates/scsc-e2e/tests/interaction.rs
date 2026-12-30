// SPDX-License-Identifier: GPL-3.0-or-later
//! Tooltips, keys, fingers and dates of the dashboard in a real browser, with demo data.

use scsc_e2e::{Page, Scsc};
use serde_json::Value;

const DAY: f64 = 24.0;

fn near(a: f64, b: f64, tolerance: f64) -> bool {
    (a - b).abs() <= tolerance
}

/// A pointer event at a share of the plot's width, for what one mouse cannot do. The plot has
/// 46 px on its left and 14 px on its right.
fn pointer(page: &mut Page, canvas: &str, kind: &str, id: i32, share: f64, shift: bool) {
    page.eval(&format!(
        "(() => {{ const c = document.getElementById('{canvas}'); \
         const r = c.getBoundingClientRect(); c.dispatchEvent(new PointerEvent('{kind}', \
         {{pointerId: {id}, clientX: r.left + 46 + {share} * (r.width - 60), \
         clientY: r.top + r.height / 2, shiftKey: {shift}, bubbles: true}})); }})()"
    ));
}

/// A local date some days ago, as in a date field.
fn days_ago(page: &mut Page, days: i32) -> String {
    let date = page.eval(&format!(
        "(() => {{ const d = new Date(); d.setDate(d.getDate() - {days}); \
         return d.toLocaleDateString('sv'); }})()"
    ));
    date.as_str().expect("a date").to_string()
}

fn field(page: &mut Page, id: &str) -> Value {
    page.eval(&format!("document.getElementById('{id}').value"))
}

// REQ-012
#[test]
fn the_tooltip_of_the_pointer_shows_the_time_below_it_after_scrolling() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.wait_pulses();
    page.click("range-day");
    page.wait_span("a day", |s| near(s.hours(), DAY, 0.01));
    page.click("zoom-in");
    let before = page.wait_span("half a day", |s| near(s.hours(), DAY / 2.0, 0.01));
    page.point("c-speed", (0.5, 0.5));
    page.wait_visible("tip", true);
    let first = page.text("tip");
    page.eval(
        "(() => { const c = document.getElementById('c-speed'); \
         const r = c.getBoundingClientRect(); c.dispatchEvent(new WheelEvent('wheel', \
         {deltaX: -300, clientX: r.left + r.width / 2, clientY: r.top + r.height / 2, \
         bubbles: true, cancelable: true})); })()",
    );
    page.wait_span("scrolled to the side", |s| s.from < before.from);
    let scrolled = page.text("tip");
    assert_ne!(scrolled, first, "another check is below the pointer");
    // The pointer itself asks at the same place.
    page.point("c-speed", (0.5, 0.4));
    page.frame();
    assert_eq!(page.text("tip"), scrolled);
    page.assert_clean();
}

// REQ-012
#[test]
fn the_tooltip_of_the_keyboard_moves_with_its_check_and_goes_with_the_focus() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.wait_pulses();
    page.focus("charts");
    for _ in 0..4 {
        page.key("+");
    }
    page.wait_span("a closer look", |s| s.hours() < 2.0 * DAY);
    for _ in 0..7 {
        page.press("ArrowLeft", true);
    }
    page.wait_visible("tip", true);
    let before = page.span();
    let left = "parseFloat(document.getElementById('tip').style.left)";
    let (text, place) = (page.text("tip"), page.eval(left));
    page.key("ArrowLeft");
    page.wait_span("an earlier time", |s| s.from < before.from);
    assert_eq!(page.text("tip"), text, "the same check");
    assert_ne!(page.eval(left), place, "at its new place");

    page.focus("color-by");
    page.wait_visible("tip", false);
    // A key that comes at once after the focus: the old tooltip goes, the new one stays.
    page.eval(
        "(() => { const charts = document.querySelector('[data-testid=charts]'); charts.focus(); \
         charts.dispatchEvent(new KeyboardEvent('keydown', \
         {key: 'ArrowLeft', shiftKey: true, bubbles: true})); \
         return new Promise(r => setTimeout(() => r(1), 50)); })()",
    );
    page.frame();
    page.wait_visible("tip", true);
    page.eval("window.scrollBy(0, 200)");
    page.wait_visible("tip", false);
    page.assert_clean();
}

// REQ-012
#[test]
fn the_keys_go_from_group_to_group_when_the_charts_show_groups() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.wait_pulses();
    page.click("range-quarter");
    page.wait_span("90 days", |s| near(s.hours(), 90.0 * DAY, 0.01));
    page.focus("charts");
    let mut seen = Vec::new();
    for _ in 0..4 {
        page.press("ArrowLeft", true);
        page.frame();
        page.wait_visible("tip", true);
        let text = page.text("tip");
        assert!(text.contains("Median"), "a group: {text}");
        assert!(!seen.contains(&text), "each press shows another group");
        seen.push(text);
    }
    page.assert_clean();
}

// REQ-012
#[test]
fn a_selection_from_the_axis_labels_ends_where_the_pointer_is_released() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.wait_pulses();
    let all = page.wait_span("a week", |s| near(s.hours(), 7.0 * DAY, 0.01));
    pointer(&mut page, "c-speed", "pointerdown", 21, -0.03, true);
    pointer(&mut page, "c-speed", "pointermove", 21, 0.5, true);
    pointer(&mut page, "c-speed", "pointerup", 21, 0.5, true);
    let part = page.wait_span("the selection", |s| s.hours() < 6.0 * DAY);
    assert!(near(part.hours(), 3.5 * DAY, 0.5), "{part:?} of {all:?}");
    page.assert_clean();
}

// REQ-012
#[test]
fn only_one_finger_moves_the_overview_strip() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.wait_pulses();
    page.click("zoom-in");
    let half = page.wait_span("half a week", |s| near(s.hours(), 3.5 * DAY, 0.01));
    let strip = "c-overview";
    pointer(&mut page, strip, "pointerdown", 21, 0.45, false);
    pointer(&mut page, strip, "pointerdown", 22, 0.6, false);
    pointer(&mut page, strip, "pointermove", 22, 0.7, false);
    // A chart is no second handle either.
    pointer(&mut page, "c-speed", "pointerdown", 23, 0.2, false);
    pointer(&mut page, "c-speed", "pointermove", 23, 0.6, false);
    let still = page.span();
    assert!(
        near((still.from - half.from) / 3.6e6, 0.0, 0.1),
        "{still:?}"
    );
    pointer(&mut page, strip, "pointermove", 21, 0.55, false);
    let moved = page.wait_span("the first finger", |s| s.from > half.from + 3.6e6);
    let hours = (moved.from - half.from) / 3.6e6;
    assert!(near(hours, 0.7 * DAY, 0.5), "{hours} h");
    for (canvas, id) in [(strip, 22), ("c-speed", 23), (strip, 21)] {
        pointer(&mut page, canvas, "pointerup", id, 0.55, false);
    }
    page.assert_clean();
}

// REQ-012
#[test]
fn dates_stay_open_and_follow_the_other_window() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.wait_pulses();
    let (first, today) = (days_ago(&mut page, 20), days_ago(&mut page, 0));
    page.focus("from");
    page.enter("from", &first);
    page.wait_span("20 days", |s| s.hours() > 19.0 * DAY);
    assert_eq!(field(&mut page, "to"), "", "nobody has chosen an end");
    let stored = page.eval("JSON.parse(localStorage.getItem('scsc')).range.custom");
    assert_eq!(stored["from"], first.as_str());
    assert!(stored["to"].is_null(), "{stored}");

    page.open_tab();
    page.wait_pulses();
    page.click("range-day");
    page.wait_span("a day", |s| near(s.hours(), DAY, 0.01));
    page.show_tab(0);
    page.wait_span("the day of the other window", |s| {
        near(s.hours(), DAY, 0.01)
    });
    assert_eq!(page.eval("document.activeElement.id"), "from");
    assert_ne!(field(&mut page, "from"), first.as_str());
    page.enter("to", &today);
    // From the start of yesterday until now.
    page.wait_span("two days at most", |s| s.hours() <= 2.0 * DAY + 1.0);
    page.assert_clean();
}

// REQ-011, REQ-012
#[test]
fn a_new_time_does_not_show_the_outages_of_the_old_one() {
    let scsc = Scsc::with_demo();
    let mut page = Page::open(&scsc.url());
    page.before_load(
        "window.silent = false; const ask = window.fetch; window.fetch = (...a) => \
         window.silent && String(a[0]).startsWith('/api/pulses') \
         ? new Promise(() => {}) : ask(...a);",
    );
    page.go();
    page.wait_watched(7);
    page.eval("window.silent = true");
    page.click("range-month");
    page.wait_span("a month", |s| near(s.hours(), 30.0 * DAY, 0.01));
    let tile = page.text("tile-outages");
    assert!(tile.contains("no answer from the server yet"), "{tile}");
    page.assert_clean();
}
