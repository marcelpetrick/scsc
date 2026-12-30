// SPDX-License-Identifier: GPL-3.0-or-later
//! Requests to the local server.

use scsc_core::{ApiInfo, ApiMeasurements, ApiPulses, ApiSamples, Measurement};
use serde::de::DeserializeOwned;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{AbortController, AbortSignal, RequestInit, Response};

use super::app::{App, Samples, with};
use super::{dom, panels};
use crate::data::{another_file, both, merge, take_in};
use crate::pulses::wanted;
use crate::text::{NO_ANSWER, server_error};
use crate::view::Window;

const TIMEOUT_MS: u32 = 20_000;
const REFRESH_MS: f64 = 60_000.0;
/// After a failure the page looks more often, to be back soon.
const RETRY_MS: f64 = 5_000.0;

async fn get<T: DeserializeOwned>(url: &str, signal: &AbortSignal) -> Result<T, String> {
    let options = RequestInit::new();
    options.set_signal(Some(signal));
    let answer = JsFuture::from(dom::window().fetch_with_str_and_init(url, &options))
        .await
        .map_err(|_| NO_ANSWER.to_string())?;
    let response: Response = answer
        .dyn_into()
        .map_err(|_| "Unexpected answer".to_string())?;
    let text = async { JsFuture::from(response.text()?).await }.await;
    if !response.ok() {
        let body = text.ok().and_then(|t| t.as_string()).unwrap_or_default();
        return Err(server_error(response.status(), url, &body));
    }
    let text = text.map_err(|_| "The answer of the server broke off".to_string())?;
    serde_json::from_str(&text.as_string().unwrap_or_default())
        .map_err(|e| format!("The answer of the server cannot be read: {e}"))
}

fn timeout() -> AbortSignal {
    AbortSignal::timeout_with_u32(TIMEOUT_MS)
}

/// Asks only for what is new, unless something does not fit together. Until the first answer
/// it asks for both at once: with a large file each of them takes a while.
async fn load(last: Option<i64>, first_time: bool) -> Result<(), String> {
    let url = match last {
        Some(t) => format!("/api/measurements?from={t}"),
        None => "/api/measurements".to_string(),
    };
    // The time limit of each request begins when it is sent.
    let info = async { get::<ApiInfo>("/api/info", &timeout()).await };
    let new = async { get::<ApiMeasurements>(&url, &timeout()).await };
    let (info, new) = if first_time {
        both(info, new).await?
    } else {
        (info.await?, new.await?)
    };
    let reload = with(|app| {
        let known = std::mem::take(&mut app.all);
        if another_file(app.info.as_ref(), &info) {
            // The time of that answer says nothing about the new file.
            app.last_answer = None;
            app.forget_pulses();
            // The browser reports the closing later, outside of this borrow.
            panels::close_dialog("details");
        }
        let (all, reload) = take_in(known, app.info.as_ref(), &info, new.measurements);
        accept(app, all, first_time);
        app.info = Some(info);
        reload
    });
    // At once also means that a check can finish between the two answers.
    if (last.is_some() || first_time) && reload == Some(true) {
        let all: ApiMeasurements = get("/api/measurements", &timeout()).await?;
        with(|app| accept(app, merge(Vec::new(), all.measurements, None), false));
    }
    Ok(())
}

/// The first time the charts show the whole chosen time; later the zoom stays.
fn accept(app: &mut App, all: Vec<Measurement>, first_time: bool) {
    app.all = all;
    app.assign_colors();
    app.recompute(first_time);
}

pub fn refresh() {
    let last = with(|app| {
        let start = !app.loading;
        app.loading = true;
        app.last_try = dom::now();
        let last = app.all.last().map(|m| m.started_at_ms);
        start.then_some((last, last.is_none() && app.last_answer.is_none()))
    });
    let Some(Some((last, first_time))) = last else {
        return;
    };
    spawn_local(async move {
        let result = load(last, first_time).await;
        with(|app| {
            app.loading = false;
            // On failure the old data stays on the screen.
            app.failed = result.err();
            if app.failed.is_none() {
                app.last_answer = Some(dom::now());
                load_range_pulses(app);
                load_view_pulses_soon(app);
            }
            panels::render(app);
        });
    });
}

/// Called every few seconds.
pub fn tick() {
    let due = with(|app| {
        let wait = if app.failed.is_some() {
            RETRY_MS
        } else {
            REFRESH_MS
        };
        dom::now() - app.last_try >= wait - 500.0
    });
    if due == Some(true) {
        refresh();
    }
}

fn pulse_url(w: &Window, bounds: &Window) -> String {
    let (from, to) = wanted(w, bounds);
    format!("/api/pulses?from={from}&to={to}")
}

/// The whole chosen time, for the outages and for the search for the origin of jitter.
pub fn load_range_pulses(app: &mut App) {
    app.range_turn += 1;
    let turn = app.range_turn;
    let url = pulse_url(&app.bounds, &app.bounds);
    spawn_local(async move {
        let result = get::<ApiPulses>(&url, &timeout()).await;
        with(|app| {
            if app.range_turn != turn {
                return;
            }
            // Without an answer nothing is shown: the old numbers may be of another time.
            app.range_pulses = result.ok();
            panels::render_pulses(app);
            app.redraw();
        });
    });
}

/// Waits until the zoom rests, then replaces a request that is still running.
pub fn load_view_pulses_soon(app: &mut App) {
    if let Some(timer) = app.pulse_timer.take() {
        dom::window().clear_timeout_with_handle(timer);
    }
    app.pulse_timer = dom::later(200, || {
        with(load_view_pulses);
    });
}

fn load_view_pulses(app: &mut App) {
    app.pulse_timer = None;
    if let Some(old) = app.pulse_request.take() {
        old.abort();
    }
    let Ok(control) = AbortController::new() else {
        return;
    };
    let signal = control.signal();
    app.pulse_request = Some(control);
    app.pulse_turn += 1;
    let turn = app.pulse_turn;
    let url = pulse_url(&app.view, &app.bounds);
    spawn_local(async move {
        let result = get::<ApiPulses>(&url, &signal).await;
        with(|app| {
            if app.pulse_turn != turn {
                return;
            }
            app.pulse_request = None;
            // Without an answer those of the whole time are shown: the old ones may be of
            // another part.
            app.view_pulses = result.ok();
            app.redraw();
        });
    });
}

pub fn load_samples(id: i64) {
    spawn_local(async move {
        let url = format!("/api/measurements/{id}/samples");
        let result = get::<ApiSamples>(&url, &timeout()).await;
        with(|app| {
            if let Some(detail) = app.detail.as_mut().filter(|d| d.id == id) {
                detail.samples = match result {
                    Ok(samples) => Samples::Ready(samples),
                    Err(e) => Samples::Failed(e),
                };
                panels::render_samples(app);
                app.redraw();
            }
        });
    });
}
