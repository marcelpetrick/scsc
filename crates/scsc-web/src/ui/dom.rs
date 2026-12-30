// SPDX-License-Identifier: GPL-3.0-or-later
//! Small helpers around web-sys.

use wasm_bindgen::prelude::*;
use web_sys::{
    AddEventListenerOptions, Document, Element, Event, EventTarget, HtmlElement, Window,
};

pub fn window() -> Window {
    web_sys::window().expect("runs in a browser page")
}

pub fn document() -> Document {
    window().document().expect("a page has a document")
}

pub fn now() -> f64 {
    js_sys::Date::now()
}

/// Local offset from UTC in minutes, as the browser knows it for that time.
pub fn offset(ms: f64) -> i32 {
    let minutes = js_sys::Date::new(&JsValue::from_f64(ms)).get_timezone_offset();
    if minutes.is_finite() {
        -minutes as i32
    } else {
        0
    }
}

/// An element of index.html. A missing one is a mistake in the page; the rest goes on.
pub fn by_id<T: JsCast>(id: &str) -> Option<T> {
    let found = document()
        .get_element_by_id(id)
        .and_then(|e| e.dyn_into().ok());
    if found.is_none() {
        web_sys::console::error_1(&format!("element #{id} is missing").into());
    }
    found
}

pub fn with_id(id: &str, f: impl FnOnce(&HtmlElement)) {
    if let Some(e) = by_id::<HtmlElement>(id) {
        f(&e);
    }
}

/// Only writes changes, so that screen readers do not repeat unchanged text.
pub fn set_text(id: &str, text: &str) {
    with_id(id, |e| {
        if e.text_content().as_deref() != Some(text) {
            e.set_text_content(Some(text));
        }
    });
}

pub fn show(id: &str, visible: bool) {
    with_id(id, |e| e.set_hidden(!visible));
}

pub fn set_attr(e: &Element, name: &str, value: &str) {
    // Fails only for impossible names, and all names here are fixed.
    let _ = e.set_attribute(name, value);
}

/// New element; the text is never read as HTML.
pub fn make(tag: &str, class: &str, text: &str) -> HtmlElement {
    let e: HtmlElement = document()
        .create_element(tag)
        .expect("a plain tag name")
        .unchecked_into();
    if !class.is_empty() {
        e.set_class_name(class);
    }
    if !text.is_empty() {
        e.set_text_content(Some(text));
    }
    e
}

pub fn add(parent: &Element, child: &Element) {
    let _ = parent.append_child(child);
}

pub fn clear(e: &Element) {
    e.set_text_content(None);
}

pub fn set_style(e: &HtmlElement, name: &str, value: &str) {
    let _ = e.style().set_property(name, value);
}

pub fn percent(share: f64) -> String {
    format!("{:.2}%", (share * 100.0).clamp(0.0, 100.0))
}

/// Listens as long as the page lives.
pub fn on<E: JsCast + 'static>(target: &EventTarget, name: &str, mut f: impl FnMut(E) + 'static) {
    let closure = Closure::<dyn FnMut(Event)>::new(move |e: Event| f(e.unchecked_into()));
    let options = AddEventListenerOptions::new();
    // Wheel events must be stoppable, or else the page scrolls while the chart zooms.
    options.set_passive(false);
    let _ = target.add_event_listener_with_callback_and_add_event_listener_options(
        name,
        closure.as_ref().unchecked_ref(),
        &options,
    );
    closure.forget();
}

pub fn on_id<E: JsCast + 'static>(id: &str, name: &str, f: impl FnMut(E) + 'static) {
    if let Some(e) = by_id::<EventTarget>(id) {
        on(&e, name, f);
    }
}

/// Value of an attribute of the clicked element or the nearest one around it.
pub fn clicked(e: &Event, attribute: &str) -> Option<String> {
    let target: Element = e.target()?.dyn_into().ok()?;
    target
        .closest(&format!("[{attribute}]"))
        .ok()??
        .get_attribute(attribute)
}

pub fn later(ms: i32, f: impl FnOnce() + 'static) -> Option<i32> {
    let callback = Closure::once_into_js(f);
    window()
        .set_timeout_with_callback_and_timeout_and_arguments_0(callback.unchecked_ref(), ms)
        .ok()
}

/// Rebuilds a part of the page and gives the focus back to the element with the same
/// `data-focus`.
pub fn keep_focus(container: &Element, render: impl FnOnce()) {
    let key = document()
        .active_element()
        .filter(|e| container.contains(Some(e)))
        .and_then(|e| e.get_attribute("data-focus"));
    render();
    if let Some(key) = key {
        focus_key(container, &key);
    }
}

/// After a dialog has closed: the browser gives the focus back, but not to an element that was
/// built again in the meantime. Then the one with this `data-focus` gets it.
pub fn focus_if_lost(id: &str, key: &str) {
    // The button in the closed dialog can keep the focus until the next drawing.
    let lost = |e: Element| {
        let hidden = e.closest("dialog:not([open])");
        e.tag_name().eq_ignore_ascii_case("body") || hidden.is_ok_and(|d| d.is_some())
    };
    if document().active_element().is_none_or(lost) {
        with_id(id, |container| focus_key(container, key));
    }
}

fn focus_key(container: &Element, key: &str) {
    let Ok(all) = container.query_selector_all("[data-focus]") else {
        return;
    };
    for i in 0..all.length() {
        let found = all.item(i).and_then(|n| n.dyn_into::<HtmlElement>().ok());
        if let Some(e) = found.filter(|e| e.get_attribute("data-focus").as_deref() == Some(key)) {
            focus_in_place(&e);
            return;
        }
    }
}

/// Without scrolling: the user may read another part of the page by now.
fn focus_in_place(e: &HtmlElement) {
    let options = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&options, &"preventScroll".into(), &JsValue::TRUE);
    let focus = js_sys::Reflect::get(e, &"focus".into());
    if let Some(focus) = focus
        .ok()
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok())
    {
        let _ = focus.call1(e, &options);
    }
}
