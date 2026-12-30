// SPDX-License-Identifier: GPL-3.0-or-later
//! The canvas charts. Everything is drawn again with each frame, from data that is ready.

use std::f64::consts::TAU;
use std::ops::Range;

use scsc_core::analysis::Metric;
use scsc_core::{
    ApiPulses, ComputerStats, Level, Measurement, Phase, PingPoint, PulseBucket, PulseStats,
};
use wasm_bindgen::prelude::*;
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement, HtmlElement};

use super::app::{App, Samples};
use super::dom;
use crate::curve::{DOT, Edges, MARGIN, Place, Step, bends_in, cut, dense, lowered, shown, under};
use crate::details::{Tip, bucket_tip, check_tip, computer_tip, pulse_tip};
use crate::format::{duration, number};
use crate::pulses;
use crate::scale::{Tick, axis_limit, nice_axis, time_ticks};
use crate::series::visible;
use crate::series::{
    Mode, Point, Stop, Tie, above_spots, across, bucket_at, count_visible, extend_line,
    failed_spots, heights, lines, lone, mode, nearest, slow_spots, ties,
};
use crate::state::Theme;
use crate::time;
use crate::view::Window;

/// Space around each plot. All charts share it, so that their time axes line up.
pub const LEFT: f64 = 46.0;
pub const RIGHT: f64 = 14.0;
const TOP: f64 = 16.0;
const BOTTOM: f64 = 22.0;

struct Chart {
    id: &'static str,
    lines: &'static [(Metric, &'static str)],
    /// The axis reaches at least this high, so that small noise does not look large.
    at_least: f64,
}

const CHARTS: [Chart; 5] = [
    Chart {
        id: "c-speed",
        lines: &[(Metric::Upload, "up"), (Metric::Download, "down")],
        at_least: 1.0,
    },
    Chart {
        id: "c-ping",
        lines: &[(Metric::LoadedPing, "loaded"), (Metric::Ping, "net")],
        at_least: 10.0,
    },
    Chart {
        id: "c-jitter",
        lines: &[(Metric::Jitter, "net")],
        at_least: 5.0,
    },
    Chart {
        id: "c-loss",
        lines: &[(Metric::Loss, "net")],
        at_least: 5.0,
    },
    Chart {
        id: "c-path",
        lines: &[
            (Metric::GatewayJitter, "gateway"),
            (Metric::IspHopJitter, "isp"),
            (Metric::Jitter, "net"),
        ],
        at_least: 5.0,
    },
];

/// The three points of the path are often equally jittery, and then the last line would
/// hide the others. So a line is wider than those drawn over it, and its edges stay visible.
fn path_width(nth: usize) -> f64 {
    6.0 - 2.0 * nth as f64
}

pub const PULSES: &str = "c-pulse";
pub const OVERVIEW: &str = "c-overview";

pub fn chart_ids() -> impl Iterator<Item = &'static str> {
    CHARTS
        .iter()
        .map(|c| c.id)
        .chain([PULSES])
        .chain(COMPUTER_CHARTS.iter().map(|c| c.id))
}

type PickLevel = fn(&ComputerStats) -> Level;

/// A chart of how busy the computer was.
struct ComputerChart {
    id: &'static str,
    lines: &'static [(&'static str, PickLevel)],
    /// Shares go up to 100 %. The axis of a number of tasks follows the values.
    percent: bool,
}

const COMPUTER_CHARTS: [ComputerChart; 2] = [
    ComputerChart {
        id: "c-computer",
        lines: &[
            ("up", |c| c.mem_used_pct),
            ("down", |c| c.cpu_pct),
            ("net", |c| c.mem_wait_pct),
        ],
        percent: true,
    },
    ComputerChart {
        id: "c-waiting",
        lines: &[("up", |c| c.tasks_blocked), ("down", |c| c.tasks_waiting)],
        percent: false,
    },
];

const COLORS: [&str; 13] = [
    "ink", "ink-2", "surface", "grid", "axis", "down", "up", "net", "isp", "gateway", "loaded",
    "other", "critical",
];

/// Colours come from the style sheet, so that light and dark have one source. They are read
/// once per frame, because asking the browser for each dot would be slow.
struct Colors {
    values: Vec<(&'static str, String)>,
    /// Curves with a glow and an area below them, in place of plain straight lines.
    neon: bool,
}

impl Colors {
    fn load(theme: Theme) -> Option<Self> {
        let root = dom::document().document_element()?;
        let style = dom::window().get_computed_style(&root).ok()??;
        let read = |name| {
            let value = style
                .get_property_value(&format!("--{name}"))
                .unwrap_or_default();
            (name, value.trim().to_string())
        };
        Some(Self {
            values: COLORS.into_iter().map(read).collect(),
            neon: theme == Theme::Neon,
        })
    }

    fn get(&self, name: &str) -> &str {
        self.values
            .iter()
            .find(|(n, _)| *n == name)
            .map_or("", |(_, value)| value)
    }
}

/// The lines of one colour.
struct Series<'a> {
    color: &'a str,
    width: f64,
    lines: Vec<Vec<Stop>>,
    /// Dashed, where the lines do not go.
    ties: Vec<Tie>,
}

/// Colour of lines that step back. They have no glow and no area.
const QUIET: &str = "axis";

/// Blur of the glow in pixels. Nothing of it is seen beyond twice this distance.
const GLOW: f64 = 10.0;

struct Plot<'a> {
    ctx: CanvasRenderingContext2d,
    colors: &'a Colors,
    /// Pixels of the screen for each pixel of the page.
    ratio: f64,
    /// Size of the area inside the axes.
    w: f64,
    h: f64,
}

impl<'a> Plot<'a> {
    /// Empty and in the resolution of the screen. `None` while the canvas is hidden.
    fn open(id: &str, colors: &'a Colors) -> Option<Self> {
        let canvas: HtmlCanvasElement = dom::by_id(id)?;
        let (w, h) = (
            f64::from(canvas.client_width()),
            f64::from(canvas.client_height()),
        );
        if w <= LEFT + RIGHT || h <= TOP + BOTTOM {
            return None;
        }
        let ratio = dom::window().device_pixel_ratio().max(1.0);
        let (pixels_w, pixels_h) = ((w * ratio).round() as u32, (h * ratio).round() as u32);
        if canvas.width() != pixels_w || canvas.height() != pixels_h {
            canvas.set_width(pixels_w);
            canvas.set_height(pixels_h);
        }
        let ctx: CanvasRenderingContext2d = canvas.get_context("2d").ok()??.dyn_into().ok()?;
        ctx.set_transform(ratio, 0.0, 0.0, ratio, 0.0, 0.0).ok()?;
        ctx.clear_rect(0.0, 0.0, w, h);
        ctx.set_font("12px system-ui, sans-serif");
        ctx.set_line_join("round");
        ctx.set_line_cap("round");
        Some(Self {
            ctx,
            colors,
            ratio,
            w: w - LEFT - RIGHT,
            h: h - TOP - BOTTOM,
        })
    }

    fn fill(&self, color: &str) {
        self.ctx.set_fill_style_str(self.colors.get(color));
    }

    fn stroke(&self, color: &str, width: f64) {
        self.ctx.set_stroke_style_str(self.colors.get(color));
        self.ctx.set_line_width(width);
    }

    fn edges(&self) -> Edges {
        Edges {
            left: LEFT,
            right: LEFT + self.w,
            top: TOP,
            bottom: TOP + self.h,
        }
    }

    fn x(&self, share: f64) -> f64 {
        LEFT + share * self.w
    }

    fn y(&self, v: f64, top: f64) -> f64 {
        TOP + self.h * (1.0 - v / top)
    }

    fn text(&self, text: &str, x: f64, y: f64, align: &str) {
        self.ctx.set_text_align(align);
        let _ = self.ctx.fill_text(text, x, y);
    }

    fn segment(&self, from: (f64, f64), to: (f64, f64)) {
        self.ctx.begin_path();
        self.ctx.move_to(from.0, from.1);
        self.ctx.line_to(to.0, to.1);
        self.ctx.stroke();
    }

    fn path(&self, points: impl Iterator<Item = (f64, f64)>) {
        self.ctx.begin_path();
        for (i, (x, y)) in points.enumerate() {
            if i == 0 {
                self.ctx.move_to(x, y)
            } else {
                self.ctx.line_to(x, y)
            }
        }
    }

    /// The part of a line to draw: also what lies so close to the plot that its glow is seen.
    /// `None` if there is no piece of it.
    fn in_sight(&self, points: &[Place]) -> Option<Range<usize>> {
        Some(shown(points, &self.edges(), 2.0 * GLOW)).filter(|part| part.len() > 1)
    }

    /// Goes on with the current path: smooth in the theme "Neon", else straight. The points
    /// next to the part only give the curve its shape. Nothing goes above `top`, a place on the
    /// canvas.
    fn follow(&self, points: &[Place], part: Range<usize>, top: f64) {
        let mut from = points[part.start];
        let mut go = |step: Step| {
            for piece in under(from, step, top).into_iter().flatten() {
                match piece {
                    Step::Line((x, y)) => self.ctx.line_to(x, y),
                    Step::Curve(b) => self
                        .ctx
                        .bezier_curve_to(b.c1.0, b.c1.1, b.c2.0, b.c2.1, b.to.0, b.to.1),
                }
            }
            from = step.end();
        };
        if self.colors.neon && !dense(points) {
            for bend in bends_in(points, part) {
                go(Step::Curve(bend));
            }
        } else {
            for to in points[part].iter().skip(1) {
                go(Step::Line(*to));
            }
        }
    }

    /// One line, with one shadow for all of it as its glow.
    fn line(&self, points: &[Place], top: f64, color: &str, width: f64) {
        let Some(part) = self.in_sight(points) else {
            return;
        };
        let (x, y) = lowered(points[part.start], top);
        self.ctx.begin_path();
        self.ctx.move_to(x, y);
        self.follow(points, part, top);
        self.stroke(color, width);
        if self.colors.neon && color != QUIET {
            self.ctx.set_shadow_color(self.colors.get(color));
            // The browser does not scale the shadow with the page.
            self.ctx.set_shadow_blur(GLOW * self.ratio);
        }
        self.ctx.stroke();
        self.ctx.set_shadow_blur(0.0);
    }

    /// Fades out from the highest point of the line to the bottom.
    fn area(&self, points: &[Place], top: f64, color: &str, bottom: f64) {
        let Some(part) = self.in_sight(points) else {
            return;
        };
        let (first, last) = (lowered(points[part.start], top), points[part.end - 1]);
        let highest = points[part.clone()]
            .iter()
            .map(|p| p.1.max(top))
            .fold(bottom, f64::min);
        let fade = self.ctx.create_linear_gradient(0.0, highest, 0.0, bottom);
        let color = self.colors.get(color);
        // Two more digits are the opacity.
        for (place, opacity) in [(0.0, "47"), (1.0, "00")] {
            let _ = fade.add_color_stop(place, &format!("{color}{opacity}"));
        }
        self.ctx.begin_path();
        self.ctx.move_to(first.0, bottom);
        self.ctx.line_to(first.0, first.1);
        self.follow(points, part, top);
        self.ctx.line_to(last.0, bottom);
        self.ctx.close_path();
        self.ctx.set_fill_style_canvas_gradient(&fade);
        self.ctx.fill();
    }

    fn dot(&self, x: f64, y: f64, r: f64) {
        self.ctx.begin_path();
        let _ = self.ctx.arc(x, y, r, 0.0, TAU);
    }

    /// Full: a filled dot with a ring in the colour of the surface. Hollow: checks under load.
    fn mark(&self, x: f64, y: f64, r: f64, color: &str, hollow: bool) {
        if hollow {
            self.dot(x, y, r.max(3.0));
            self.fill("surface");
            self.ctx.fill();
            self.stroke(color, 1.6);
            self.ctx.stroke();
            return;
        }
        if r >= 4.0 {
            self.dot(x, y, r + 2.0);
            self.fill("surface");
            self.ctx.fill();
        }
        self.dot(x, y, r);
        self.fill(color);
        self.ctx.fill();
    }

    /// Small triangle above a slow value: shape and colour say the same.
    fn slow_mark(&self, x: f64, y: f64) {
        let y = (y - 8.0).max(TOP);
        self.path([(x - 5.0, y - 8.0), (x + 5.0, y - 8.0), (x, y)].into_iter());
        self.ctx.close_path();
        self.fill("critical");
        self.ctx.fill();
    }

    /// The value is higher than the axis.
    fn above_mark(&self, x: f64, color: &str) {
        self.path([(x - 4.0, TOP + 7.0), (x + 4.0, TOP + 7.0), (x, TOP)].into_iter());
        self.ctx.close_path();
        self.fill(color);
        self.ctx.fill();
    }

    /// Small square below the marks at the top edge: a failed check. It has no value, and at the
    /// bottom it would look like a speed of zero.
    fn failed_mark(&self, x: f64) {
        self.fill("ink-2");
        self.ctx.fill_rect(x - 4.0, TOP + 9.0, 8.0, 8.0);
    }

    fn cross(&self, x: f64, y: f64) {
        self.stroke("critical", 2.0);
        self.segment((x - 3.5, y - 3.5), (x + 3.5, y + 3.5));
        self.segment((x - 3.5, y + 3.5), (x + 3.5, y - 3.5));
    }

    fn grid(&self, values: &[f64], top: f64) {
        for v in values {
            let y = self.y(*v, top).round() + 0.5;
            self.stroke(if *v == 0.0 { "axis" } else { "grid" }, 1.0);
            self.segment((LEFT, y), (LEFT + self.w, y));
            self.fill("ink-2");
            self.text(&number(*v), LEFT - 6.0, y + 4.0, "right");
        }
    }

    fn time_axis(&self, ticks: &[Tick], w: &Window) {
        for tick in ticks {
            let x = self.x(w.x_of(tick.t, 1.0)).round() + 0.5;
            self.stroke("grid", 1.0);
            self.segment((x, TOP), (x, TOP + self.h));
            self.fill("ink-2");
            // Labels at the edges would be cut off in the middle.
            let align = match x {
                x if x < LEFT + 24.0 => "left",
                x if x > LEFT + self.w - 24.0 => "right",
                _ => "center",
            };
            self.text(&tick.label, x, TOP + self.h + 16.0, align);
        }
    }

    /// Lines end at the sides of the plot. Dots and marks may stand out a little.
    fn clipped(&self, sides: f64, below: f64, draw: impl FnOnce()) {
        let [x, y, w, h] = self.edges().clip(sides, below);
        self.ctx.save();
        self.ctx.begin_path();
        self.ctx.rect(x, y, w, h);
        self.ctx.clip();
        draw();
        self.ctx.restore();
    }

    /// Also above the axis or outside of the window: a line needs its real ends for its slope.
    fn place(&self, (t, v): (f64, f64), w: &Window, top: f64) -> Place {
        (self.x(w.x_of(t, 1.0)), self.y(v, top))
    }

    fn series(&self, all: &[Series], w: &Window, top: f64) {
        self.clipped(0.0, MARGIN, || self.all_lines(all, w, top));
        // A line of one place would be invisible.
        self.clipped(MARGIN, MARGIN, || {
            for s in all {
                for dot in s.lines.iter().filter_map(|line| lone(line, w)) {
                    let (x, y) = lowered(self.place(dot, w, top), TOP);
                    self.mark(x, y, DOT, s.color, false);
                }
            }
        });
        // As wide as a mark, so that they do not melt into one bar.
        let apart = w.span() / self.w * 8.0;
        self.clipped(6.0, 6.0, || {
            for s in all {
                for t in above_spots(&s.lines, w, top, apart) {
                    self.above_mark(self.x(w.x_of(t, 1.0)), s.color);
                }
            }
        });
    }

    /// First all areas, then all dashes, then the lines: so no line is dimmed by an area.
    fn all_lines(&self, all: &[Series], w: &Window, top: f64) {
        let glowing = |s: &&Series| self.colors.neon && s.color != QUIET;
        for s in all.iter().filter(glowing) {
            for line in &s.lines {
                let middle: Vec<Place> = line
                    .iter()
                    .map(|p| self.place((p.t, p.v), w, top))
                    .collect();
                self.area(&middle, TOP, s.color, TOP + self.h);
            }
        }
        for s in all {
            self.dashes(&s.ties, w, top, s.color);
        }
        for s in all {
            for line in &s.lines {
                self.band_and_line(line, w, top, s.color, s.width);
            }
        }
    }

    /// Thin and half transparent: these are no measurements.
    fn dashes(&self, ties: &[Tie], w: &Window, top: f64, color: &str) {
        const DASH: f64 = 4.0;
        const SPACE: f64 = 3.0;
        self.ctx.save();
        self.ctx.set_global_alpha(0.7);
        self.ctx.set_line_cap("butt");
        self.stroke(color, 1.3);
        let pattern = js_sys::Array::of2(&DASH.into(), &SPACE.into());
        let _ = self.ctx.set_line_dash(&pattern);
        for [from, to] in ties {
            let (from, to) = (self.place(*from, w, top), self.place(*to, w, top));
            if let Some((from, to, before)) = cut(from, to, &self.edges()) {
                self.ctx.set_line_dash_offset(before % (DASH + SPACE));
                self.segment(from, to);
            }
        }
        self.ctx.restore();
    }

    fn band_and_line(&self, line: &[Stop], w: &Window, top: f64, color: &str, width: f64) {
        let places = |value: fn(&Stop) -> f64| -> Vec<Place> {
            line.iter()
                .map(|s| self.place((s.t, value(s)), w, top))
                .collect()
        };
        if line.iter().any(|s| s.high > s.low) {
            let (upper, mut lower) = (places(|s| s.high), places(|s| s.low));
            lower.reverse();
            if let (Some(there), Some(back)) = (self.in_sight(&upper), self.in_sight(&lower)) {
                let start = lowered(upper[there.start], TOP);
                let turn = lowered(lower[back.start], TOP);
                self.ctx.begin_path();
                self.ctx.move_to(start.0, start.1);
                self.follow(&upper, there, TOP);
                self.ctx.line_to(turn.0, turn.1);
                self.follow(&lower, back, TOP);
                self.ctx.close_path();
                self.ctx.set_global_alpha(0.16);
                self.fill(color);
                self.ctx.fill();
                self.ctx.set_global_alpha(1.0);
            }
        }
        self.line(&places(|s| s.v), TOP, color, width);
    }

    fn crosshair(&self, x: f64) {
        self.stroke("ink-2", 1.0);
        self.segment((x, TOP), (x, TOP + self.h));
    }

    fn selection(&self, app: &App) {
        let Some((from, to)) = app.selection else {
            return;
        };
        let x = |t: f64| self.x(app.view.x_of(t, 1.0));
        self.ctx.set_global_alpha(0.18);
        self.fill("down");
        self.ctx
            .fill_rect(x(from.min(to)), TOP, (x(from) - x(to)).abs(), self.h);
        self.ctx.set_global_alpha(1.0);
    }
}

pub fn frame(app: &App) {
    let Some(colors) = Colors::load(app.prefs.theme) else {
        return;
    };
    let (from, to) = (app.view.from as i64, app.view.to as i64);
    let readout = format!(
        "{} ({})",
        time::span(from, to, &dom::offset),
        duration(to - from)
    );
    dom::set_text("readout", &readout);
    dom::with_id("readout", |e| {
        dom::set_attr(e, "data-from", &from.to_string());
        dom::set_attr(e, "data-to", &to.to_string());
    });
    overview(app, &colors);
    let mut tip = None;
    for chart in &CHARTS {
        tip = checks_chart(app, &colors, chart).or(tip);
    }
    tip = pulse_chart(app, &colors).or(tip);
    for chart in &COMPUTER_CHARTS {
        tip = computer_chart(app, &colors, chart).or(tip);
    }
    show_tip(app, tip);
    detail_charts(app, &colors);
}

fn day_offset(app: &App) -> i64 {
    i64::from(dom::offset(app.bounds.to)) * time::MINUTE
}

/// Draws one chart. Gives the tooltip if the pointer is on it.
fn checks_chart(app: &App, colors: &Colors, chart: &Chart) -> Option<Tip> {
    let plot = Plot::open(chart.id, colors)?;
    let view = &app.view;
    let sight = count_visible(app.points(chart.lines[0].0), view);
    let mode = mode(sight, view, plot.w, day_offset(app));
    let drawn: Vec<(Metric, &str, Vec<Vec<Stop>>)> = chart
        .lines
        .iter()
        .map(|(m, color)| (*m, *color, lines(app.points(*m), view, mode, app.gap)))
        .collect();
    let speed = chart.id == "c-speed";
    let top = axis_top(app, chart, &drawn, mode, speed);
    let (top, ticks) = nice_axis(top, 4);
    plot.grid(&ticks, top);
    plot.time_axis(&time_ticks(view, plot.w, &dom::offset), view);
    let by_server = app.prefs.color_by.filter(|_| speed);
    let series = drawn.iter().enumerate().map(|(nth, (m, color, segments))| {
        // Colour means the server then, so the lines step back.
        let (color, width) = if by_server.is_some() {
            (QUIET, 1.5)
        } else if chart.id == "c-path" {
            (*color, path_width(nth))
        } else {
            (*color, 2.0)
        };
        Series {
            color,
            width,
            lines: segments.clone(),
            ties: dashed(app, || ties(app.points(*m), view, mode, app.gap, segments)),
        }
    });
    let series: Vec<Series> = series.collect();
    count_ties(chart.id, &series);
    plot.series(&series, view, top);
    if speed {
        reference_lines(app, &plot, top);
    }
    plot.clipped(6.0, 6.0, || {
        for (metric, color, segments) in &drawn {
            let phase = phase_of(*metric);
            match by_server {
                Some(p) if phase == Some(p) => server_dots(app, &plot, p, top),
                Some(_) => {}
                None => dots(&plot, app.points(*metric), view, mode, top, color, sight),
            }
            if phase.is_some() {
                slow_buckets(app, &plot, segments, top);
            }
        }
        if speed {
            for t in failed_spots(&app.checks(), view, mode) {
                plot.failed_mark(plot.x(view.x_of(t, 1.0)));
            }
        }
    });
    plot.selection(app);
    hover(app, &plot, chart, mode, top)
}

/// With "Colour by server" a line has no colour of its own, and dashes would only confuse.
fn dashed(app: &App, ties: impl FnOnce() -> Vec<Tie>) -> Vec<Tie> {
    if app.prefs.color_by.is_some() {
        return Vec::new();
    }
    ties()
}

/// Half transparent dashes cannot be found by their colour, so the canvas tells their number.
fn count_ties(id: &str, series: &[Series]) {
    let count: usize = series.iter().map(|s| s.ties.len()).sum();
    dom::with_id(id, |e| dom::set_attr(e, "data-dashes", &count.to_string()));
}

fn phase_of(metric: Metric) -> Option<Phase> {
    match metric {
        Metric::Download => Some(Phase::Download),
        Metric::Upload => Some(Phase::Upload),
        _ => None,
    }
}

fn axis_top(
    app: &App,
    chart: &Chart,
    drawn: &[(Metric, &str, Vec<Vec<Stop>>)],
    mode: Mode,
    speed: bool,
) -> f64 {
    let mut values: Vec<f64> = Vec::new();
    for (metric, _, segments) in drawn {
        if mode == Mode::Single || app.prefs.color_by.is_some_and(|_| speed) {
            let points = app.points(*metric);
            let inside = points[visible(points, &app.view)].iter();
            values.extend(
                inside
                    .filter(|p| app.view.contains(p.t))
                    .filter_map(|p| p.v),
            );
        } else {
            values.extend(heights(segments, &app.view));
        }
    }
    let limit = axis_limit(&values, chart.at_least);
    if !speed {
        return limit;
    }
    [Phase::Download, Phase::Upload]
        .into_iter()
        .filter_map(|p| app.reference(p))
        .fold(limit, |top, r| top.max(r.mbps))
}

/// Names and numbers stand below the title: on the plot they would cover the lines.
fn reference_lines(app: &App, plot: &Plot, top: f64) {
    for phase in [Phase::Download, Phase::Upload] {
        let Some(base) = app.reference(phase) else {
            continue;
        };
        let y = plot.y(base.mbps, top);
        plot.stroke("ink-2", 1.5);
        let dash = js_sys::Array::of2(&6.into(), &4.into());
        let _ = plot.ctx.set_line_dash(&dash);
        plot.segment((LEFT, y), (LEFT + plot.w, y));
        let _ = plot.ctx.set_line_dash(&js_sys::Array::new());
    }
}

/// Dots of single checks. With many checks only those under load are drawn one by one.
fn dots(
    plot: &Plot,
    points: &[Point],
    view: &Window,
    mode: Mode,
    top: f64,
    color: &str,
    sight: usize,
) {
    let r = if sight as f64 * 12.0 <= plot.w {
        4.0
    } else {
        2.5
    };
    for p in points[visible(points, view)]
        .iter()
        .filter(|p| view.contains(p.t))
    {
        let Some(v) = p.v else { continue };
        if mode != Mode::Single && !p.busy {
            continue;
        }
        let x = plot.x(view.x_of(p.t, 1.0));
        if v > top {
            plot.above_mark(x, color);
            continue;
        }
        plot.mark(x, plot.y(v, top), r, color, p.busy);
        if p.slow {
            plot.slow_mark(x, plot.y(v, top));
        }
    }
}

fn slow_buckets(app: &App, plot: &Plot, segments: &[Vec<Stop>], top: f64) {
    for (t, v) in slow_spots(segments, &app.view) {
        plot.slow_mark(plot.x(app.view.x_of(t, 1.0)), plot.y(v, top));
    }
}

/// Colour variables of the three places for servers.
const SERVER_COLORS: [&str; 3] = ["down", "up", "net"];

fn server_of(m: &Measurement, phase: Phase) -> Option<&String> {
    match phase {
        Phase::Download => m.download_server.as_ref(),
        Phase::Upload => m.upload_server.as_ref(),
    }
}

fn server_color(m: &Measurement, phase: Phase, slots: &[String]) -> &'static str {
    server_of(m, phase)
        .and_then(|s| slots.iter().position(|n| n == s))
        .map_or("other", |n| SERVER_COLORS[n % SERVER_COLORS.len()])
}

fn server_dots(app: &App, plot: &Plot, phase: Phase, top: f64) {
    let points = app.points(Metric::speed(phase));
    let slots = app.prefs.slots(phase);
    for i in visible(points, &app.view) {
        let p = &points[i];
        let check = app.shown.get(i).and_then(|n| app.all.get(*n));
        let (Some(m), Some(v), true) = (check, p.v, app.view.contains(p.t)) else {
            continue;
        };
        let color = server_color(m, phase, slots);
        let x = plot.x(app.view.x_of(p.t, 1.0));
        if v > top {
            plot.above_mark(x, color);
        } else {
            plot.mark(x, plot.y(v, top), 3.5, color, p.busy);
        }
        if p.slow {
            plot.slow_mark(x, plot.y(v, top));
        }
    }
}

/// Vertical line at the check or group nearest to the pointer, in all charts. The chart below
/// the pointer also gives the text.
fn hover(app: &App, plot: &Plot, chart: &Chart, mode: Mode, top: f64) -> Option<Tip> {
    let h = app.hover.as_ref()?;
    let own = h.canvas == chart.id;
    let points = app.points(chart.lines[0].0);
    let at = nearest(points, h.t, &app.view)?;
    let check = app.shown.get(at).and_then(|i| app.all.get(*i))?;
    if let Mode::Buckets {
        width_ms,
        offset_ms,
    } = mode
    {
        let (from, to) = bucket_at(check.started_at_ms, width_ms, offset_ms);
        let middle = (from + to) as f64 / 2.0;
        plot.crosshair(plot.x(app.view.x_of(middle, 1.0).clamp(0.0, 1.0)));
        let checks = app.checks();
        let inside = |m: &&&Measurement| (from..to).contains(&m.started_at_ms);
        let group: Vec<&Measurement> = checks.iter().filter(inside).copied().collect();
        return own.then(|| bucket_tip(&group, from, to, &dom::offset));
    }
    let x = plot.x(app.view.x_of(points[at].t, 1.0));
    plot.crosshair(x);
    for (metric, color) in chart.lines {
        let p = app.points(*metric)[at];
        let color = match (app.prefs.color_by, phase_of(*metric)) {
            (Some(by), Some(phase)) if by == phase => {
                server_color(check, phase, app.prefs.slots(phase))
            }
            (Some(_), Some(_)) => "axis",
            _ => color,
        };
        if let Some(v) = p.v.filter(|v| *v <= top) {
            plot.mark(x, plot.y(v, top), 5.0, color, p.busy);
        }
    }
    let slow = (
        app.is_slow(check, Phase::Download),
        app.is_slow(check, Phase::Upload),
    );
    own.then(|| check_tip(check, slow, &dom::offset))
}

type Pick = fn(&PulseBucket) -> &PulseStats;
const PULSE_LINES: [(&str, Pick); 3] = [
    ("gateway", |b| &b.gateway),
    ("isp", |b| &b.isp_hop),
    ("net", |b| &b.internet),
];

fn no_pulses() -> ApiPulses {
    ApiPulses {
        bucket_ms: time::MINUTE,
        buckets: Vec::new(),
        outages: Vec::new(),
        jitter: Vec::new(),
        watched_ms: 0,
    }
}

/// Lines with a band up to the 95 % value.
fn every_minute<'a>(
    app: &App,
    color: &'a str,
    width: f64,
    bucket_ms: i64,
    lines: &[Vec<pulses::Triple>],
) -> Series<'a> {
    let stop = |(t, v, high): &pulses::Triple| Stop {
        t: *t,
        v: *v,
        low: *v,
        high: *high,
        slow: false,
        half: bucket_ms as f64 / 2.0,
    };
    let lines: Vec<Vec<Stop>> = lines
        .iter()
        .map(|line| line.iter().map(stop).collect())
        .collect();
    Series {
        color,
        width,
        ties: dashed(app, || across(&lines)),
        lines,
    }
}

fn computer_chart(app: &App, colors: &Colors, chart: &ComputerChart) -> Option<Tip> {
    let plot = Plot::open(chart.id, colors)?;
    let view = &app.view;
    let empty = no_pulses();
    let pulses = app.pulses().unwrap_or(&empty);
    let highest = if chart.percent {
        100.0
    } else {
        // Up to the highest value: the peaks are what matters here.
        pulses::most_waiting(pulses, view)
            .into_iter()
            .fold(4.0, f64::max)
    };
    let (top, ticks) = nice_axis(highest, 4);
    plot.grid(&ticks, top);
    plot.time_axis(&time_ticks(view, plot.w, &dom::offset), view);
    let series = chart.lines.iter().map(|(color, pick)| {
        let lines = pulses::computer_lines(pulses, pick);
        every_minute(app, color, 2.0, pulses.bucket_ms, &lines)
    });
    let series: Vec<Series> = series.collect();
    let known = series.iter().any(|s| !s.lines.is_empty());
    count_ties(chart.id, &series);
    plot.series(&series, view, top);
    plot.selection(app);
    if !known {
        plot.fill("ink-2");
        let text = if app.pulses().is_some() {
            "Not recorded in this time"
        } else {
            "The every-minute values are not loaded"
        };
        plot.text(text, LEFT + plot.w / 2.0, TOP + plot.h / 2.0, "center");
    }
    let h = app.hover.as_ref()?;
    let bucket = pulses::nearest(pulses, h.t, view)?;
    let t = pulses::spot(bucket, pulses.bucket_ms, view);
    plot.crosshair(plot.x(view.x_of(t, 1.0)));
    (h.canvas == chart.id).then(|| computer_tip(bucket, pulses.bucket_ms, &dom::offset))
}

fn pulse_chart(app: &App, colors: &Colors) -> Option<Tip> {
    let plot = Plot::open(PULSES, colors)?;
    let view = &app.view;
    let empty = no_pulses();
    let pulses = app.pulses().unwrap_or(&empty);
    let (top, ticks) = nice_axis(axis_limit(&pulses::heights(pulses, view), 10.0), 4);
    plot.grid(&ticks, top);
    plot.time_axis(&time_ticks(view, plot.w, &dom::offset), view);
    let x = |t: f64| plot.x(view.x_of(t, 1.0));
    let series = PULSE_LINES.into_iter().enumerate();
    let series: Vec<Series> = series
        .map(|(nth, (color, pick))| {
            let lines = pulses::lines(pulses, pick);
            every_minute(app, color, path_width(nth), pulses.bucket_ms, &lines)
        })
        .collect();
    count_ties(PULSES, &series);
    plot.clipped(0.0, 0.0, || {
        plot.ctx.set_global_alpha(0.28);
        plot.fill("critical");
        for o in &pulses.outages {
            let (from, to) = pulses::outage_span(o);
            // Short outages must not vanish when a month is shown.
            plot.ctx
                .fill_rect(x(from), TOP, (x(to) - x(from)).max(3.0), plot.h);
        }
        plot.ctx.set_global_alpha(1.0);
    });
    plot.series(&series, view, top);
    plot.clipped(6.0, 6.0, || {
        for t in pulses::lost_spots(pulses, view) {
            // Below the marks at the top edge.
            plot.cross(x(t), TOP + 13.0);
        }
    });
    plot.selection(app);
    if pulses.buckets.is_empty() {
        let text = if app.pulses().is_some() {
            "No every-minute pings in this time"
        } else {
            "The every-minute pings are not loaded"
        };
        plot.fill("ink-2");
        plot.text(text, LEFT + plot.w / 2.0, TOP + plot.h / 2.0, "center");
    }
    let h = app.hover.as_ref()?;
    let bucket = pulses::nearest(pulses, h.t, view);
    let t = bucket.map_or(h.t, |b| pulses::spot(b, pulses.bucket_ms, view));
    if view.contains(t) {
        plot.crosshair(x(t));
    }
    let slack = view.span() / plot.w * 6.0;
    let outage = pulses::outage_at(&pulses.outages, h.t, slack);
    let known = bucket.is_some() || outage.is_some();
    (known && h.canvas == PULSES).then(|| pulse_tip(bucket, pulses.bucket_ms, outage, &dom::offset))
}

/// Download over the whole chosen time, and which part of it the charts show.
fn overview(app: &App, colors: &Colors) {
    let Some(plot) = Plot::open(OVERVIEW, colors) else {
        return;
    };
    let bounds = &app.bounds;
    let points = app.points(Metric::Download);
    let mode = mode(points.len(), bounds, plot.w, day_offset(app));
    let segments = lines(points, bounds, mode, app.gap);
    let values: Vec<f64> = segments.iter().flatten().map(|s| s.v).collect();
    let top = axis_limit(&values, 1.0) * 1.1;
    let floor = TOP + plot.h + BOTTOM;
    // This strip has no axis labels and uses the full height.
    let y = |v: f64| floor - 4.0 - (v / top) * (floor - 10.0);
    let x = |t: f64| plot.x(bounds.x_of(t, 1.0));
    for line in &segments {
        // Between two long breaks a check stands alone, and a line of one place is invisible.
        if let Some((t, v)) = lone(line, bounds) {
            let (x, y) = lowered((x(t), y(v)), y(top));
            plot.mark(x, y, DOT, "down", false);
        }
        let line: Vec<Place> = line.iter().map(|s| (x(s.t), y(s.v))).collect();
        if colors.neon {
            plot.area(&line, y(top), "down", floor);
        }
        plot.line(&line, y(top), "down", 1.5);
    }
    let (from, to) = (x(app.view.from), x(app.view.to));
    plot.ctx.set_global_alpha(0.55);
    plot.fill("grid");
    plot.ctx.fill_rect(LEFT, 0.0, from - LEFT, floor);
    plot.ctx.fill_rect(to, 0.0, LEFT + plot.w - to, floor);
    plot.ctx.set_global_alpha(1.0);
    plot.stroke("ink-2", 1.5);
    plot.ctx
        .stroke_rect(from, 1.0, (to - from).max(2.0), floor - 2.0);
    plot.fill("ink-2");
    for edge in [from, to] {
        plot.ctx.fill_rect(edge - 3.0, floor / 2.0 - 9.0, 6.0, 18.0);
    }
}

fn show_tip(app: &App, tip: Option<Tip>) {
    let Some(target) = dom::by_id::<HtmlElement>("tip") else {
        return;
    };
    let (Some(tip), Some(h)) = (tip, app.hover.as_ref()) else {
        target.set_hidden(true);
        return;
    };
    // A screen reader reads it again each time it is built, so only new content is built.
    let content = format!("{tip:?}");
    if target.get_attribute("data-content").as_deref() != Some(&content) {
        dom::clear(&target);
        dom::add(&target, &dom::make("div", "tip-title", &tip.title));
        for line in &tip.lines {
            let row = dom::make("div", "line", "");
            dom::add(&row, &dom::make("i", &format!("key k-{}", line.key), ""));
            dom::add(&row, &dom::make("strong", "", &line.value));
            dom::add(&row, &dom::make("span", "", line.label));
            dom::add(&target, &row);
        }
        for note in &tip.notes {
            dom::add(&target, &dom::make("div", "note", note));
        }
        dom::set_attr(&target, "data-content", &content);
    }
    target.set_hidden(false);
    let page = dom::document().document_element();
    let (page_w, page_h) = page.map_or((0.0, 0.0), |p| {
        (f64::from(p.client_width()), f64::from(p.client_height()))
    });
    let (w, height) = (
        f64::from(target.offset_width()),
        f64::from(target.offset_height()),
    );
    let right = h.x + 16.0;
    let left = if right + w > page_w - 8.0 {
        h.x - 16.0 - w
    } else {
        right
    };
    dom::set_style(&target, "left", &format!("{}px", left.max(8.0)));
    let y = (h.y + 12.0).min(page_h - height - 8.0).max(8.0);
    dom::set_style(&target, "top", &format!("{y}px"));
}

/// Milliseconds and value; without a value the ping was lost.
type Timed = Vec<(i64, Option<f64>)>;

/// The two charts in the details of a check. Their axis is the time since the start.
fn detail_charts(app: &App, colors: &Colors) {
    let Some(detail) = &app.detail else { return };
    let Samples::Ready(data) = &detail.samples else {
        return;
    };
    let speed = |phase: Phase| -> Timed {
        let own = data.samples.iter().filter(|s| s.phase == phase);
        own.map(|s| (s.t_ms, Some(s.mbps))).collect()
    };
    let ping = |point: PingPoint| -> Timed {
        let own = data.pings.iter().filter(|p| p.point == point);
        own.map(|p| (p.t_ms, p.rtt_ms)).collect()
    };
    let speeds = [
        ("up", speed(Phase::Upload)),
        ("down", speed(Phase::Download)),
    ];
    short_chart("d-speed", colors, &speeds);
    let pings = [
        ("gateway", ping(PingPoint::Gateway)),
        ("isp", ping(PingPoint::IspHop)),
        ("net", ping(PingPoint::Server)),
    ];
    short_chart("d-pings", colors, &pings);
}

fn short_chart(id: &str, colors: &Colors, series: &[(&str, Timed)]) {
    let Some(plot) = Plot::open(id, colors) else {
        return;
    };
    let all = || series.iter().flat_map(|(_, values)| values);
    let end = all().map(|(t, _)| *t).max().unwrap_or(0).max(1) as f64 / 1000.0;
    let highest = all().filter_map(|(_, v)| *v).fold(0.0, f64::max);
    let (top, ticks) = nice_axis(highest, 4);
    plot.grid(&ticks, top);
    let (_, seconds) = nice_axis(end, 6);
    let w = Window { from: 0.0, to: end };
    let ticks: Vec<Tick> = seconds
        .into_iter()
        .filter(|s| *s <= end)
        .map(|t| Tick {
            t,
            label: format!("{} s", number(t)),
        })
        .collect();
    plot.time_axis(&ticks, &w);
    let mut all = Vec::new();
    for (color, values) in series {
        let mut segments = Vec::new();
        let mut broken = false;
        for (t, v) in values {
            let t = *t as f64 / 1000.0;
            match v {
                Some(v) => extend_line(&mut segments, t, *v, f64::INFINITY, broken),
                None => plot.cross(plot.x(w.x_of(t, 1.0)), TOP + 5.0),
            }
            broken = v.is_none();
        }
        let stop = |(t, v)| Stop {
            t,
            v,
            low: v,
            high: v,
            slow: false,
            half: 0.0,
        };
        let lines = segments
            .into_iter()
            .map(|line: Vec<(f64, f64)>| line.into_iter().map(stop).collect());
        all.push(Series {
            color,
            width: 2.0,
            lines: lines.collect(),
            ties: Vec::new(),
        });
    }
    plot.series(&all, &w, top);
}
