// SPDX-License-Identifier: GPL-3.0-or-later
//! Build steps: the dashboard, and the program that embeds it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use wasm_bindgen_cli_support::Bindgen;

mod licenses;

const TARGET: &str = "wasm32-unknown-unknown";
const USAGE: &str = "Usage:
  cargo xtask web        build the dashboard into web/dist
  cargo xtask build      build the dashboard and then the release program
  cargo xtask licenses   write the license texts of all crates into target/licenses";

/// Starts the module, so that the page needs no script of its own.
const START: &str = r#"
__wbg_init().catch((error) => {
    console.error(error);
    document.getElementById("state-loading")?.setAttribute("hidden", "");
    document.getElementById("fatal")?.removeAttribute("hidden");
    document.getElementById("app")?.setAttribute("data-state", "error");
});
"#;

type Result<T> = std::result::Result<T, String>;

fn main() -> ExitCode {
    let task = std::env::args().nth(1);
    let result = match task.as_deref() {
        Some("web") => web(),
        Some("build") => web().and_then(|()| cargo(&["build", "--release", "-p", "scsc"], &[])),
        Some("licenses") => licenses::write(),
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn root() -> PathBuf {
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    own.parent().unwrap_or(own).to_path_buf()
}

fn cargo(args: &[&str], env: &[(&str, &str)]) -> Result<()> {
    let program = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(program)
        .args(args)
        .envs(env.iter().copied())
        .current_dir(root())
        .status()
        .map_err(|e| format!("cargo does not start: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("cargo {} failed", args.join(" ")))
    }
}

/// Without this the build fails with a long list of errors about a missing "core".
fn check_target() -> Result<()> {
    let program = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let output = Command::new(program)
        .args(["--print", "target-libdir", "--target", TARGET])
        .current_dir(root())
        .output()
        .map_err(|e| format!("rustc does not start: {e}"))?;
    let dir = String::from_utf8_lossy(&output.stdout).trim().to_string();
    target_is_there(Path::new(&dir))
}

fn target_is_there(libdir: &Path) -> Result<()> {
    let found = fs::read_dir(libdir).is_ok_and(|mut files| {
        files.any(|f| f.is_ok_and(|f| f.file_name().to_string_lossy().starts_with("libcore")))
    });
    if found {
        return Ok(());
    }
    Err(format!(
        "The Rust target {TARGET} is missing. Install it with:\n  rustup target add {TARGET}"
    ))
}

fn web() -> Result<()> {
    check_target()?;
    // wasm-bindgen reads the sections that the release profile would strip; it removes the
    // names itself afterwards.
    let args = ["build", "--release", "--target", TARGET, "-p", "scsc-web"];
    cargo(&args, &[("CARGO_PROFILE_RELEASE_STRIP", "none")])?;
    let target =
        std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| "target".into(), PathBuf::from);
    let wasm = root()
        .join(target)
        .join(TARGET)
        .join("release/scsc_web.wasm");
    let dist = root().join("web/dist");
    if dist.exists() {
        fs::remove_dir_all(&dist).map_err(|e| format!("{}: {e}", dist.display()))?;
    }
    fs::create_dir_all(&dist).map_err(|e| format!("{}: {e}", dist.display()))?;
    bindgen(&wasm, &dist).map_err(|e| format!("wasm-bindgen: {e}"))?;
    start_itself(&dist.join("scsc_web.js"))?;
    for name in ["index.html", "style.css"] {
        let from = root().join("web/static").join(name);
        fs::copy(&from, dist.join(name)).map_err(|e| format!("{}: {e}", from.display()))?;
    }
    println!("The dashboard is in {}", dist.display());
    Ok(())
}

fn bindgen(wasm: &Path, dist: &Path) -> std::result::Result<(), Box<dyn std::error::Error>> {
    Bindgen::new()
        .input_path(wasm)
        .out_name("scsc_web")
        .web(true)?
        .typescript(false)
        .remove_name_section(true)
        // Without this the script would not know where its .wasm file is.
        .omit_default_module_path(false)
        .generate(dist)?;
    Ok(())
}

fn start_itself(js: &Path) -> Result<()> {
    let error = |e| format!("{}: {e}", js.display());
    let code = fs::read_to_string(js).map_err(error)?;
    fs::write(js, with_start(&code)?).map_err(error)
}

fn with_start(code: &str) -> Result<String> {
    for part in ["function __wbg_init(", "scsc_web_bg.wasm"] {
        if !code.contains(part) {
            return Err(format!(
                "The script from wasm-bindgen has no \"{part}\": xtask must be adapted"
            ));
        }
    }
    Ok(format!("{code}{START}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_starts_itself() {
        let js =
            with_start("async function __wbg_init(x) { load('scsc_web_bg.wasm'); }\n").unwrap();
        assert!(js.ends_with(START) && js.starts_with("async function"));
        assert!(with_start("export {}").is_err());
        assert!(
            with_start("function __wbg_init() {}").is_err(),
            "it would load nothing"
        );
    }

    #[test]
    fn a_missing_target_says_how_to_get_it() {
        let message = target_is_there(Path::new("/does/not/exist")).unwrap_err();
        assert!(message.contains("rustup target add wasm32-unknown-unknown"));
    }

    #[test]
    fn the_root_is_the_workspace() {
        assert!(root().join("Cargo.lock").is_file());
    }
}
