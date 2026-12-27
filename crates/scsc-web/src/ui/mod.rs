// SPDX-License-Identifier: GPL-3.0-or-later
//! The part that needs a browser: page elements, canvas, events and requests.
//! It holds no calculations worth testing; those are in the modules next to it.

mod app;
mod dom;
mod draw;
mod events;
mod net;
mod panels;

use wasm_bindgen::prelude::*;

#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    let app = app::App::new();
    panels::theme(&app);
    app::install(app);
    events::listen();
    net::refresh();
    let tick = Closure::<dyn FnMut()>::new(net::tick);
    let _ = dom::window().set_interval_with_callback_and_timeout_and_arguments_0(
        tick.as_ref().unchecked_ref(),
        5_000,
    );
    tick.forget();
}
