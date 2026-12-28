// SPDX-License-Identifier: GPL-3.0-or-later
//! Writes the pictures of the dashboard for the documents into `docs/img`.
//!
//! Run `cargo xtask build` first, then `cargo run -p scsc-e2e --example screenshots`.

use std::fs;
use std::path::Path;

use scsc_e2e::{Page, Scsc};

const WIDTH: u32 = 1440;
/// High enough for the whole chart of the speeds.
const HEIGHT: u32 = 1260;

fn main() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/img");
    fs::create_dir_all(&folder).expect("the folder for the pictures");
    let scsc = Scsc::with_demo();
    let mut page = Page::open_sized(&scsc.url(), WIDTH, HEIGHT);
    page.prefer("light");
    page.wait_pulses();
    save(&mut page, &scsc, &folder.join("dashboard.png"));
    page.click("tab-jitter");
    page.scroll_to("tab-jitter");
    save(&mut page, &scsc, &folder.join("jitter.png"));
    page.click("tab-overview");
    page.scroll_to("every-minute");
    save(&mut page, &scsc, &folder.join("computer.png"));
    page.prefer("dark");
    page.click("tab-checks");
    page.click("row");
    page.wait_visible("d-pings", true);
    page.pixels("d-pings", "net");
    save(&mut page, &scsc, &folder.join("check-dark.png"));
    page.click("details-close");
    page.click("tab-overview");
    for _ in ["light", "dark", "neon"] {
        page.click("theme");
    }
    page.wait_text("theme", "neon");
    page.wait_pulses();
    page.eval("scrollTo(0, 0)");
    save(&mut page, &scsc, &folder.join("neon.png"));
    page.click("about-open");
    page.wait_visible("about", true);
    // The path in the footer is already replaced.
    fs::write(folder.join("about.png"), page.screenshot()).expect("a picture");
}

fn save(page: &mut Page, scsc: &Scsc, path: &Path) {
    // The real path belongs to this computer and has no place in a public picture.
    let private = scsc.db().display().to_string();
    page.replace_text("storage", &private, "~/scsc/demo.db");
    fs::write(path, page.screenshot()).expect("a picture");
    println!("{}", path.display());
}
