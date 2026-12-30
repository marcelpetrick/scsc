// SPDX-License-Identifier: GPL-3.0-or-later
//! The dashboard as a user sees it. Elements are found by their `data-testid`.

use std::fs;
use std::thread;
use std::time::{Duration, Instant};

use data_encoding::BASE64;
use serde_json::{Value, json};

use crate::browser::Browser;

const PATIENCE: Duration = Duration::from_secs(20);
const SHIFT: u32 = 8;
const WIDTH: u32 = 1440;
const HEIGHT: u32 = 1000;

pub struct Page {
    browser: Browser,
    url: String,
}

/// The visible time of the charts, in ms.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Span {
    pub from: f64,
    pub to: f64,
}

impl Span {
    pub fn hours(&self) -> f64 {
        (self.to - self.from) / 3_600_000.0
    }
}

fn element(id: &str) -> String {
    format!("document.querySelector('[data-testid={}]')", json!(id))
}

impl Page {
    /// Opens the page and waits until it shows checks, or that there are none.
    pub fn open(url: &str) -> Self {
        Self::open_sized(url, WIDTH, HEIGHT)
    }

    pub fn open_sized(url: &str, width: u32, height: u32) -> Self {
        let mut page = Self {
            browser: Browser::start(),
            url: url.to_string(),
        };
        page.size(width, height);
        page.go();
        page
    }

    /// Opens the page a second time in the same browser, as a user does with two windows. All
    /// that follows happens there, until `show_tab`.
    pub fn open_tab(&mut self) {
        self.browser.open_tab();
        self.size(WIDTH, HEIGHT);
        self.go();
    }

    /// Goes to another tab without loading it again. 0 is the first one.
    pub fn show_tab(&mut self, number: usize) {
        self.browser.show_tab(number);
        let front = "document.visibilityState === 'visible'";
        self.wait(&format!("tab {number} in front"), front);
    }

    /// Loads the page again. What the browser remembers stays.
    pub fn go(&mut self) {
        let url = self.url.clone();
        self.browser.call("Page.navigate", json!({"url": url}));
        let ready = "['ready','empty'].includes(document.querySelector('#app')?.dataset.state)";
        self.wait("the page is ready", ready);
    }

    /// Runs a script before those of the page, from the next load on.
    pub fn before_load(&mut self, script: &str) {
        self.browser.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source": script}),
        );
    }

    pub fn size(&mut self, width: u32, height: u32) {
        let size = json!({
            "width": width, "height": height, "deviceScaleFactor": 1, "mobile": false
        });
        self.browser
            .call("Emulation.setDeviceMetricsOverride", size);
    }

    pub fn prefer(&mut self, scheme: &str) {
        self.emulate("prefers-color-scheme", scheme);
    }

    /// The colours of the system in place of those of the page (high contrast).
    pub fn force_colors(&mut self) {
        self.emulate("forced-colors", "active");
    }

    fn emulate(&mut self, feature: &str, value: &str) {
        let feature = json!({"name": feature, "value": value});
        self.browser
            .call("Emulation.setEmulatedMedia", json!({"features": [feature]}));
    }

    #[track_caller]
    pub fn eval(&mut self, script: &str) -> Value {
        let ask = json!({"expression": script, "returnByValue": true, "awaitPromise": true});
        let mut answer = self.browser.call("Runtime.evaluate", ask);
        let problem = &answer["exceptionDetails"];
        assert!(problem.is_null(), "{script}\n{problem}");
        answer["result"]["value"].take()
    }

    /// Asks again until the answer is true.
    #[track_caller]
    pub fn wait(&mut self, what: &str, script: &str) {
        let end = Instant::now() + PATIENCE;
        while self.eval(script) != Value::Bool(true) {
            if Instant::now() > end {
                let seen = self.eval("document.body.innerText.slice(0, 1500)");
                panic!("not seen: {what}\n{:#?}\n{seen}", self.problems());
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[track_caller]
    pub fn text(&mut self, id: &str) -> String {
        let text = self.eval(&format!("{}?.textContent.trim()", element(id)));
        text.as_str()
            .unwrap_or_else(|| panic!("no element {id}"))
            .to_string()
    }

    #[track_caller]
    pub fn wait_text(&mut self, id: &str, part: &str) {
        let has = format!("{}.textContent.includes({})", element(id), json!(part));
        self.wait(&format!("{part:?} in {id}"), &has);
    }

    pub fn visible(&mut self, id: &str) -> bool {
        self.eval(&is_visible(id)) == Value::Bool(true)
    }

    #[track_caller]
    pub fn wait_visible(&mut self, id: &str, visible: bool) {
        let state = if visible { "visible" } else { "hidden" };
        self.wait(
            &format!("{id} is {state}"),
            &format!("{} === {visible}", is_visible(id)),
        );
    }

    /// Left, top, width and height after scrolling the element into sight.
    #[track_caller]
    fn place(&mut self, id: &str) -> [f64; 4] {
        self.wait_visible(id, true);
        let script = format!(
            "(() => {{ const e = {}; e.scrollIntoView({{block: 'center', behavior: 'instant'}}); \
             const r = e.getBoundingClientRect(); return [r.left, r.top, r.width, r.height]; }})()",
            element(id)
        );
        serde_json::from_value(self.eval(&script)).expect("four numbers")
    }

    fn mouse(&mut self, kind: &str, (x, y): (f64, f64), more: Value) {
        let mut event = json!({"type": kind, "x": x, "y": y});
        if let (Some(event), Value::Object(more)) = (event.as_object_mut(), more) {
            event.extend(more);
        }
        self.browser.call("Input.dispatchMouseEvent", event);
    }

    /// Moves the pointer to a place inside of the element, given as shares of its size.
    pub fn point(&mut self, id: &str, at: (f64, f64)) -> (f64, f64) {
        let [left, top, width, height] = self.place(id);
        let spot = (left + width * at.0, top + height * at.1);
        self.mouse("mouseMoved", spot, json!({}));
        spot
    }

    #[track_caller]
    pub fn click(&mut self, id: &str) {
        self.click_at(id, 0.5);
    }

    /// Clicks at this share of the width, for elements that are wider than the window.
    #[track_caller]
    pub fn click_at(&mut self, id: &str, share: f64) {
        let spot = self.point(id, (share, 0.5));
        let left = json!({"button": "left", "clickCount": 1});
        self.mouse("mousePressed", spot, left.clone());
        self.mouse("mouseReleased", spot, left);
    }

    /// From one share of the width to another, with the button held.
    pub fn drag(&mut self, id: &str, from: f64, to: f64, shift: bool) {
        let start = self.point(id, (from, 0.5));
        let width = self.place(id)[2];
        let x = |share: f64| start.0 + width * (to - from) * share;
        let keys = if shift { SHIFT } else { 0 };
        let held = json!({"button": "left", "buttons": 1, "clickCount": 1, "modifiers": keys});
        self.mouse("mousePressed", start, held.clone());
        for step in 1..=4 {
            let spot = (x(f64::from(step) / 4.0), start.1);
            self.mouse("mouseMoved", spot, held.clone());
        }
        self.mouse("mouseReleased", (x(1.0), start.1), held);
    }

    /// Negative turns zoom in.
    pub fn wheel(&mut self, id: &str, at: f64, turn: f64) {
        let spot = self.point(id, (at, 0.5));
        self.mouse("mouseWheel", spot, json!({"deltaX": 0, "deltaY": turn}));
    }

    #[track_caller]
    pub fn focus(&mut self, id: &str) {
        self.eval(&format!("{}.focus()", element(id)));
    }

    /// One key press, for example `ArrowLeft` or `+`.
    pub fn key(&mut self, key: &str) {
        self.press(key, false);
    }

    pub fn press(&mut self, key: &str, shift: bool) {
        let keys = if shift { SHIFT } else { 0 };
        for kind in ["keyDown", "keyUp"] {
            let mut event = json!({"type": kind, "key": key, "modifiers": keys});
            if key == "Escape" {
                // A dialog closes by itself only when the key has its number.
                event["windowsVirtualKeyCode"] = json!(27);
            }
            self.browser.call("Input.dispatchKeyEvent", event);
        }
    }

    /// Waits until everything asked for so far is drawn.
    pub fn frame(&mut self) {
        // The first frame draws, the second one shows that it is done.
        self.eval(
            "new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => r(1))))",
        );
    }

    /// Labels of a list, without "All".
    #[track_caller]
    pub fn options(&mut self, id: &str) -> Vec<String> {
        let script = format!("[...{}.options].slice(1).map(o => o.label)", element(id));
        serde_json::from_value(self.eval(&script)).expect("labels")
    }

    /// Chooses the entry of a list that has this label.
    #[track_caller]
    pub fn choose(&mut self, id: &str, label: &str) {
        let script = format!(
            "(() => {{ const e = {}; const o = [...e.options].find(o => o.label === {}); \
             if (!o) return false; e.value = o.value; \
             e.dispatchEvent(new Event('change', {{bubbles: true}})); return true; }})()",
            element(id),
            json!(label)
        );
        assert_eq!(self.eval(&script), Value::Bool(true), "{label:?} in {id}");
    }

    /// Writes into a field as if it was typed.
    #[track_caller]
    pub fn enter(&mut self, id: &str, value: &str) {
        self.eval(&format!(
            "(() => {{ const e = {}; e.value = {}; \
             e.dispatchEvent(new Event('change', {{bubbles: true}})); }})()",
            element(id),
            json!(value)
        ));
    }

    /// The visible time. The page writes it when it draws, so the frame comes first.
    #[track_caller]
    pub fn span(&mut self) -> Span {
        self.frame();
        let id = element("readout");
        let script = format!("[Number({id}.dataset.from), Number({id}.dataset.to)]");
        let [from, to] = serde_json::from_value(self.eval(&script)).expect("two times");
        Span { from, to }
    }

    /// Waits until the visible time fits, and gives it.
    #[track_caller]
    pub fn wait_span(&mut self, what: &str, fits: impl Fn(&Span) -> bool) -> Span {
        let end = Instant::now() + PATIENCE;
        loop {
            let span = self.span();
            if fits(&span) {
                return span;
            }
            assert!(Instant::now() < end, "{what}: {span:?}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Number of pixels in a canvas with this colour variable, about. Texts change at once but
    /// a canvas only with the next frame, so without the wait this could be the old drawing.
    #[track_caller]
    pub fn pixels(&mut self, canvas: &str, color: &str) -> u64 {
        self.frame();
        let script = format!(
            "(() => {{ const c = document.getElementById({}); \
             const hex = getComputedStyle(document.documentElement).getPropertyValue({}).trim(); \
             const want = [1, 3, 5].map(i => parseInt(hex.slice(i, i + 2), 16)); \
             const d = c.getContext('2d').getImageData(0, 0, c.width, c.height).data; let n = 0; \
             for (let i = 0; i < d.length; i += 4) \
             if (d[i + 3] > 250 && want.every((v, k) => Math.abs(v - d[i + k]) < 6)) n++; \
             return n; }})()",
            json!(canvas),
            json!(format!("--{color}"))
        );
        self.eval(&script).as_u64().expect("a count")
    }

    /// Waits for a finished download and gives its name and text.
    #[track_caller]
    pub fn download(&mut self) -> (String, String) {
        let end = Instant::now() + PATIENCE;
        loop {
            // Any call also collects the events.
            self.eval("true");
            let done = self
                .browser
                .events("Browser.downloadProgress")
                .any(|e| e["state"] == "completed");
            if done {
                break;
            }
            assert!(Instant::now() < end, "no download");
            thread::sleep(Duration::from_millis(20));
        }
        let files = fs::read_dir(self.browser.downloads()).expect("the folder");
        let path = files.last().expect("a file").expect("its name").path();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        (
            name.unwrap_or_default(),
            fs::read_to_string(&path).expect("text"),
        )
    }

    /// Waits for the every-minute pings, which come after the checks.
    #[track_caller]
    pub fn wait_pulses(&mut self) {
        let script = format!(
            "!{}.textContent.includes('no answer')",
            element("tile-outages")
        );
        self.wait("the every-minute pings", &script);
    }

    /// Waits until the outage tile counts the pings of this many days. Until their answer comes,
    /// it shows those of the time chosen before; then its size may change, which moves
    /// everything below it. Only for a longer time than before: the tile cuts longer ones.
    #[track_caller]
    pub fn wait_watched(&mut self, days: u32) {
        // The hour that is not over yet has no pings, so nearly a day can be missing.
        let script = format!(
            "(() => {{ const seen = {}.textContent.match(/in (\\d+) d.* watched/); \
             return seen !== null && [{}, {days}].includes(Number(seen[1])); }})()",
            element("tile-outages"),
            days - 1
        );
        self.wait(&format!("the pings of {days} days"), &script);
    }

    /// Moves the page until this element is at the top.
    pub fn scroll_to(&mut self, id: &str) {
        self.eval(&format!(
            "{}.scrollIntoView({{block: 'start', behavior: 'instant'}})",
            element(id)
        ));
    }

    #[track_caller]
    pub fn replace_text(&mut self, id: &str, old: &str, new: &str) {
        self.wait_text(id, old);
        self.eval(&format!(
            "(() => {{ const e = {}; e.textContent = e.textContent.replace({}, {}); }})()",
            element(id),
            json!(old),
            json!(new)
        ));
    }

    /// The visible part of the page as PNG.
    pub fn screenshot(&mut self) -> Vec<u8> {
        self.frame();
        let shot = self
            .browser
            .call("Page.captureScreenshot", json!({"format": "png"}));
        let data = shot["data"].as_str().expect("a picture");
        BASE64.decode(data.as_bytes()).expect("base64")
    }

    /// Errors on the console, broken rules of the content policy, and requests to others, from
    /// all tabs.
    pub fn problems(&mut self) -> Vec<String> {
        self.browser.collect();
        let b = &self.browser;
        let logged = b.events("Runtime.consoleAPICalled");
        let logged = logged
            .filter(|e| e["type"] == "error" || e["type"] == "assert")
            .map(|e| format!("console: {}", e["args"]));
        let thrown = b
            .events("Runtime.exceptionThrown")
            .map(|e| format!("exception: {}", e["exceptionDetails"]));
        let entries = b
            .events("Log.entryAdded")
            .filter(|e| e["entry"]["level"] == "error")
            .map(|e| format!("log: {} {}", e["entry"]["text"], e["entry"]["url"]));
        // `data:` holds its content itself; the browser uses it for its own small pictures.
        let own = [
            format!("{}/", self.url),
            format!("blob:{}/", self.url),
            "data:".to_string(),
        ];
        let foreign = b
            .events("Network.requestWillBeSent")
            .filter_map(|e| e["request"]["url"].as_str())
            .filter(|url| !own.iter().any(|o| url.starts_with(o)))
            .map(|url| format!("request to {url}"));
        logged.chain(thrown).chain(entries).chain(foreign).collect()
    }

    #[track_caller]
    pub fn assert_clean(&mut self) {
        let problems = self.problems();
        assert!(problems.is_empty(), "{problems:#?}");
    }
}

fn is_visible(id: &str) -> String {
    format!(
        "Boolean({}?.checkVisibility({{visibilityProperty: true}}))",
        element(id)
    )
}
