// SPDX-License-Identifier: GPL-3.0-or-later

//! Embeds the dashboard from `web/dist` into the program.

use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::{env, fs, io};

const FILES: [&str; 4] = ["index.html", "style.css", "scsc_web.js", "scsc_web_bg.wasm"];

const PLACEHOLDER: &str = "<!DOCTYPE html>
<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
<html lang=\"en\"><head><meta charset=\"utf-8\"><title>SCSC</title></head><body>
<h1>The dashboard is not built in yet</h1>
<p>Run <code>cargo xtask web</code>, then build <code>scsc</code> again.</p>
</body></html>
";

fn main() -> io::Result<()> {
    let variable = |name| {
        env::var_os(name)
            .map(PathBuf::from)
            .ok_or(io::ErrorKind::NotFound)
    };
    let web = variable("CARGO_MANIFEST_DIR")?.join("../../web");
    let out = variable("OUT_DIR")?;
    println!("cargo::rerun-if-changed=build.rs");

    let paths = FILES.map(|name| web.join("dist").join(name));
    let missing = paths.iter().any(|path| !path.is_file());
    let assets = if missing {
        println!("cargo::warning=no dashboard in web/dist; run `cargo xtask web` first");
        watch_for_dist(&web, &paths);
        let page = out.join("placeholder.html");
        fs::write(&page, PLACEHOLDER)?;
        vec![(FILES[0], page)]
    } else {
        for path in &paths {
            println!("cargo::rerun-if-changed={}", path.display());
        }
        FILES.into_iter().zip(paths).collect()
    };
    fs::write(out.join("assets.rs"), table(&assets))
}

/// Cargo looks through a whole directory, so a new `dist` in it is noticed. A path that
/// does not exist makes Cargo run this script each time, which also finds it.
fn watch_for_dist(web: &Path, paths: &[PathBuf]) {
    if web.is_dir() {
        println!("cargo::rerun-if-changed={}", web.display());
    } else {
        println!("cargo::rerun-if-changed={}", paths[0].display());
    }
}

fn table(assets: &[(&str, PathBuf)]) -> String {
    let mut code = String::from("static ASSETS: &[(&str, &[u8])] = &[\n");
    for (name, path) in assets {
        let path = path.display().to_string();
        let _ = writeln!(code, "    ({name:?}, include_bytes!({path:?})),");
    }
    code + "];\n"
}
