// SPDX-License-Identifier: GPL-3.0-or-later
//! Everything the page knows, and the steps from data to screen.

use std::cell::RefCell;

use scsc_core::analysis::*;
use scsc_core::{ApiInfo, ApiPulses, ApiSamples, Measurement, Phase};
use wasm_bindgen::prelude::*;
use web_sys::AbortController;

use super::{dom, draw, net, panels};
use crate::data::choices;
use crate::series::{Point, max_gap, points};
use crate::state::{Prefs, assign_slots};
use crate::table::Table;
use crate::view::{Part, Window};

const STORE: &str = "scsc";
const METRICS: [Metric; 8] = [
    Metric::Download,
    Metric::Upload,
    Metric::Ping,
    Metric::LoadedPing,
    Metric::Jitter,
    Metric::Loss,
    Metric::GatewayJitter,
    Metric::IspHopJitter,
];

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Runs with the state. Does nothing before the start.
pub fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|cell| match cell.try_borrow_mut() {
        Ok(mut app) => app.as_mut().map(f),
        Err(_) => {
            web_sys::console::error_1(&"the state is in use".into());
            None
        }
    })
}

pub fn install(app: App) {
    APP.with(|cell| *cell.borrow_mut() = Some(app));
}

/// Where the pointer or the keyboard points to.
pub struct Hover {
    pub canvas: String,
    pub t: f64,
    /// Position on the screen, for the tooltip.
    pub x: f64,
    pub y: f64,
}

pub enum Drag {
    None,
    Pan,
    Select { from: f64 },
    Overview { part: Part },
}

pub enum Samples {
    Loading,
    Ready(ApiSamples),
    Failed(String),
}

pub struct Detail {
    pub id: i64,
    pub samples: Samples,
}

pub struct App {
    pub prefs: Prefs,
    pub all: Vec<Measurement>,
    pub info: Option<ApiInfo>,
    pub loading: bool,
    pub last_try: f64,
    pub last_answer: Option<f64>,
    pub failed: Option<String>,

    /// Positions in `all` of the checks that fit the filters.
    pub shown: Vec<usize>,
    /// The same for the time before, which says what is usual. `None` for all checks.
    before: Option<Vec<usize>>,
    pub summaries: [Option<PhaseSummary>; 2],
    series: Vec<(Metric, Vec<Point>)>,
    pub gap: f64,
    pub bounds: Window,
    pub view: Window,

    /// For the whole chosen time, and for the visible part.
    pub range_pulses: Option<ApiPulses>,
    pub view_pulses: Option<ApiPulses>,
    pub pulse_timer: Option<i32>,
    pub pulse_request: Option<AbortController>,
    /// Counts requests, so that a late answer cannot replace a newer one.
    pub pulse_turn: u32,
    pub range_turn: u32,

    pub hover: Option<Hover>,
    pub selection: Option<(f64, f64)>,
    pub drag: Drag,
    /// Pressed pointers with their position in the plot.
    pub pointers: Vec<(i32, f64)>,
    pub heat_cell: Option<(usize, usize)>,
    pub table: Table,
    pub detail: Option<Detail>,
    frame_wanted: bool,
}

impl App {
    pub fn new() -> Self {
        let now = dom::now();
        let empty = Window::new(now - 1.0, now);
        Self {
            prefs: Prefs::parse(stored().as_deref()),
            all: Vec::new(),
            info: None,
            loading: false,
            last_try: 0.0,
            last_answer: None,
            failed: None,
            shown: Vec::new(),
            before: None,
            summaries: [None, None],
            series: Vec::new(),
            gap: 0.0,
            bounds: empty,
            view: empty,
            range_pulses: None,
            view_pulses: None,
            pulse_timer: None,
            pulse_request: None,
            pulse_turn: 0,
            range_turn: 0,
            hover: None,
            selection: None,
            drag: Drag::None,
            pointers: Vec::new(),
            heat_cell: None,
            table: Table::default(),
            detail: None,
            frame_wanted: false,
        }
    }

    /// Without storage (private window) the page still works, it only forgets.
    pub fn save(&self) {
        if let Some(s) = storage() {
            let _ = s.set_item(STORE, &self.prefs.to_json());
        }
    }

    pub fn checks(&self) -> Vec<&Measurement> {
        self.shown.iter().filter_map(|i| self.all.get(*i)).collect()
    }

    /// The checks before the chosen time; `None` when nothing can be before it.
    pub fn earlier(&self) -> Option<Vec<&Measurement>> {
        let before = self.before.as_ref()?;
        Some(before.iter().filter_map(|i| self.all.get(*i)).collect())
    }

    pub fn check(&self, id: i64) -> Option<&Measurement> {
        self.all.iter().find(|m| m.id == id)
    }

    pub fn points(&self, metric: Metric) -> &[Point] {
        self.series
            .iter()
            .find(|(m, _)| *m == metric)
            .map_or(&[], |(_, p)| p)
    }

    /// The dashed line of the chart.
    pub fn reference(&self, phase: Phase) -> Option<Reference> {
        self.summary(phase).and_then(|s| s.usual.line())
    }

    pub fn summary(&self, phase: Phase) -> Option<&PhaseSummary> {
        self.summaries[usize::from(phase == Phase::Upload)].as_ref()
    }

    pub fn is_slow(&self, m: &Measurement, phase: Phase) -> bool {
        self.summary(phase)
            .is_some_and(|s| is_slow(m, phase, &s.usual, &self.prefs.settings) == Some(true))
    }

    /// The chosen time as limits for checks.
    pub fn limits(&self) -> (Option<i64>, Option<i64>) {
        self.prefs.range.resolve(dom::now() as i64, &dom::offset)
    }

    /// Pulses for the chart: the exact ones, or else those of the whole time.
    pub fn pulses(&self) -> Option<&ApiPulses> {
        self.view_pulses.as_ref().or(self.range_pulses.as_ref())
    }

    /// Colours are given out once per server, from all checks and not from the filtered ones.
    pub fn assign_colors(&mut self) {
        let down = choices(&self.all, |m| m.download_server.as_deref());
        let up = choices(&self.all, |m| m.upload_server.as_deref());
        let down = assign_slots(&self.prefs.down_slots, &down);
        let up = assign_slots(&self.prefs.up_slots, &up);
        // This runs with every refresh, and without need it must not write over what another
        // tab has stored.
        if self.prefs.set_slots(down, up) {
            self.save();
        }
    }

    /// Applies the filters. `show_all` also resets the zoom.
    pub fn recompute(&mut self, show_all: bool) {
        let now = dom::now();
        let (from_ms, to_ms) = self.limits();
        let filter = Filter {
            from_ms,
            to_ms,
            ..self.prefs.filter.clone()
        };
        self.shown = (0..self.all.len())
            .filter(|i| filter.matches(&self.all[*i]))
            .collect();

        self.before = from_ms.map(|from| {
            let end = to_ms.unwrap_or(now as i64);
            let before = Filter {
                from_ms: Some(earlier_from(from, end)),
                to_ms: Some(from - 1),
                ..self.prefs.filter.clone()
            };
            (0..self.all.len())
                .filter(|i| before.matches(&self.all[*i]))
                .collect()
        });

        let first = self.all.first().map_or(now, |m| m.started_at_ms as f64);
        let from = from_ms.map_or(first, |t| t as f64);
        let bounds = Window::new(from, to_ms.map_or(now, |t| t as f64).min(now).max(from));
        self.view = if show_all {
            bounds
        } else {
            self.view.follow(&self.bounds, &bounds)
        };
        self.bounds = bounds;
        self.derive();
    }

    fn derive(&mut self) {
        let set = &self.prefs.settings;
        let checks = self.checks();
        let earlier = self.earlier();
        let [down, up] = [Phase::Download, Phase::Upload]
            .map(|p| summarize(&checks, earlier.as_deref(), p, set));
        let series = METRICS
            .into_iter()
            .map(|metric| {
                let judged = |m: &Measurement| match metric {
                    Metric::Download => is_slow(m, Phase::Download, &down.usual, set),
                    Metric::Upload => is_slow(m, Phase::Upload, &up.usual, set),
                    _ => None,
                };
                (metric, points(&checks, metric, judged))
            })
            .collect();
        let gap = max_gap(checks.iter().map(|m| m.started_at_ms as f64));
        self.series = series;
        self.gap = gap;
        self.summaries = [Some(down), Some(up)];
    }

    /// After a changed filter or setting.
    pub fn changed(&mut self, new_time: bool) {
        self.save();
        self.apply(new_time);
    }

    /// Another tab has stored something. It is not saved again, or else two tabs could answer
    /// each other without end.
    pub fn take_over(&mut self) {
        if let Some(prefs) = self.prefs.changed_elsewhere(stored().as_deref()) {
            let new_time = prefs.range != self.prefs.range;
            let same_checks = !new_time && prefs.filter == self.prefs.filter;
            let page = self.table.page;
            self.prefs = prefs;
            self.apply(new_time);
            if same_checks && page > 0 {
                self.table.page = page;
                panels::render(self);
            }
        }
    }

    fn apply(&mut self, new_time: bool) {
        self.table.page = 0;
        self.hover = None;
        self.recompute(new_time);
        panels::render(self);
        if new_time {
            // They belong to the time before and would hide the new ones.
            self.view_pulses = None;
            net::load_range_pulses(self);
            net::load_view_pulses_soon(self);
        }
    }

    pub fn set_view(&mut self, view: Window) {
        if view != self.view {
            self.view = view;
            net::load_view_pulses_soon(self);
            self.redraw();
        }
    }

    /// Draws with the next frame; many calls give one drawing.
    pub fn redraw(&mut self) {
        if self.frame_wanted {
            return;
        }
        let callback = Closure::once_into_js(|| {
            with(|app| {
                app.frame_wanted = false;
                draw::frame(app);
            });
        });
        self.frame_wanted = dom::window()
            .request_animation_frame(callback.unchecked_ref())
            .is_ok();
    }
}

fn storage() -> Option<web_sys::Storage> {
    dom::window().local_storage().ok().flatten()
}

fn stored() -> Option<String> {
    storage()?.get_item(STORE).ok().flatten()
}
