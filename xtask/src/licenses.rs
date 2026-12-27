// SPDX-License-Identifier: GPL-3.0-or-later
//! Collects the license and copyright texts of everything that is compiled into the program.
//! Most of these licenses ask to pass their text on together with the program.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{Result, TARGET, root};

/// The program for each released target, and the dashboard inside it.
const PARTS: [(&str, &str); 3] = [
    ("scsc", "x86_64-unknown-linux-gnu"),
    ("scsc", "aarch64-unknown-linux-gnu"),
    ("scsc-web", TARGET),
];

/// Crates whose package holds no license text, with the text to show and where it is from.
/// An entry that is no longer needed is an error, so that the list stays true.
const EXCEPTIONS: [(&str, &str); 0] = [];

const NAMES: [&str; 6] = [
    "license",
    "licence",
    "copying",
    "copyright",
    "notice",
    "unlicense",
];
const ENDINGS: [&str; 3] = ["", "md", "txt"];

const SQLITE: &str = "libsqlite3-sys";
const SQLITE_NOTE: &str = "The author disclaims copyright to this source code.";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Crate {
    name: String,
    version: String,
    license: String,
}

impl Crate {
    fn id(&self) -> String {
        format!("{} {}", self.name, self.version)
    }
}

/// Writes both files for the archive into `target/licenses`.
pub fn write() -> Result<()> {
    let out = root().join("target/licenses");
    let error = |e| format!("{}: {e}", out.display());
    let mut crates = BTreeSet::new();
    for (package, target) in PARTS {
        crates.extend(parse_tree(&tree(package, target)?)?);
    }
    let text = document(&crates, &texts(&crates, &registry()?, &EXCEPTIONS)?);
    fs::create_dir_all(&out).map_err(error)?;
    fs::write(out.join("THIRD-PARTY-LICENSES.txt"), text).map_err(error)?;
    // The standard library is no crate of ours; Rust brings its own list.
    let rust = Path::new(run("rustc", &["--print", "sysroot"])?.trim())
        .join("share/doc/rust/COPYRIGHT-library.html");
    fs::copy(&rust, out.join("RUST-LIBRARY-LICENSES.html"))
        .map_err(|e| format!("{}: {e}", rust.display()))?;
    println!(
        "The license texts of {} crates are in {}",
        crates.len(),
        out.display()
    );
    Ok(())
}

fn run(program: &str, args: &[&str]) -> Result<String> {
    let path = std::env::var_os(program.to_uppercase()).unwrap_or_else(|| program.into());
    let output = Command::new(path)
        .args(args)
        .current_dir(root())
        .output()
        .map_err(|e| format!("{program} does not start: {e}"))?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr);
        return Err(format!("{program} {} failed:\n{reason}", args.join(" ")));
    }
    String::from_utf8(output.stdout).map_err(|e| format!("{program}: {e}"))
}

fn tree(package: &str, target: &str) -> Result<String> {
    #[rustfmt::skip]
    let args = [
        "tree", "--locked", "--package", package, "--target", target, "--edges", "normal",
        "--prefix", "none", "--no-dedupe", "--format", "{p}|{l}",
    ];
    run("cargo", &args)
}

/// Reads lines like `name v1.2.3|MIT`. The crates of this repository have their folder behind
/// the version, and are left out.
fn parse_tree(text: &str) -> Result<BTreeSet<Crate>> {
    let mut found = BTreeSet::new();
    for line in text.lines().filter(|line| !line.is_empty()) {
        let unknown = || format!("cargo tree printed a line that is not understood: {line}");
        let (package, license) = line.split_once('|').ok_or_else(unknown)?;
        let mut words = package.splitn(3, ' ');
        let name = words.next().ok_or_else(unknown)?;
        let version = words
            .next()
            .and_then(|v| v.strip_prefix('v'))
            .ok_or_else(unknown)?;
        match words.next() {
            None | Some("(proc-macro)") => found.insert(Crate {
                name: name.into(),
                version: version.into(),
                license: license.into(),
            }),
            Some(place) if place.contains(&*root().to_string_lossy()) => false,
            Some(_) => return Err(unknown()),
        };
    }
    Ok(found)
}

/// The folders in which Cargo keeps the unpacked crates, one for each registry.
fn registry() -> Result<Vec<PathBuf>> {
    let home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".cargo")))
        .ok_or("the folder of Cargo is not known; set CARGO_HOME")?;
    let sources = home.join("registry/src");
    let error = |e| format!("{}: {e}", sources.display());
    let entries = fs::read_dir(&sources).map_err(error)?;
    entries
        .map(|entry| entry.map(|e| e.path()).map_err(error))
        .collect()
}

/// Each different text, with the crates that use it.
type Texts = BTreeMap<String, BTreeSet<String>>;

fn texts(
    crates: &BTreeSet<Crate>,
    registry: &[PathBuf],
    exceptions: &[(&str, &str)],
) -> Result<Texts> {
    let mut texts = Texts::new();
    let mut problems = Vec::new();
    let mut unused: BTreeSet<&str> = exceptions.iter().map(|(name, _)| *name).collect();
    for one in crates {
        let folder = format!("{}-{}", one.name, one.version);
        let Some(folder) = registry
            .iter()
            .map(|r| r.join(&folder))
            .find(|f| f.is_dir())
        else {
            problems.push(format!(
                "{}: its source is not in the folder of Cargo",
                one.id()
            ));
            continue;
        };
        let mut own = Vec::new();
        collect(&folder, &mut own)?;
        if own.is_empty()
            && let Some((name, text)) = exceptions.iter().find(|(name, _)| *name == one.name)
        {
            unused.remove(name);
            own.push((*text).to_string());
        }
        if own.is_empty() {
            problems.push(format!("{}: no license text and no exception", one.id()));
        }
        if one.name == SQLITE {
            own.push(sqlite_note(&folder)?);
        }
        for text in own {
            texts.entry(tidy(&text)).or_default().insert(one.id());
        }
    }
    problems.extend(
        unused
            .iter()
            .map(|name| format!("{name}: its exception is not needed")),
    );
    if problems.is_empty() {
        Ok(texts)
    } else {
        Err(format!("License texts:\n  {}", problems.join("\n  ")))
    }
}

fn is_license_file(path: &Path) -> bool {
    let lower = |part: Option<&std::ffi::OsStr>| {
        part.map(|p| p.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    };
    let (name, ending) = (lower(path.file_name()), lower(path.extension()));
    // In names like LICENSE-APACHE-2.0 the part behind the dot is no file type.
    let is_text = ENDINGS.contains(&ending.as_str()) || ending.chars().all(|c| c.is_ascii_digit());
    is_text && NAMES.iter().any(|start| name.starts_with(start))
}

/// Looks into all folders: C code that a crate brings along has its own license.
fn collect(folder: &Path, texts: &mut Vec<String>) -> Result<()> {
    let error = |e| format!("{}: {e}", folder.display());
    for entry in fs::read_dir(folder).map_err(error)? {
        let entry = entry.map_err(error)?;
        let (path, kind) = (entry.path(), entry.file_type().map_err(error)?);
        if kind.is_dir() {
            collect(&path, texts)?;
        } else if kind.is_file() && is_license_file(&path) {
            let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            if !text.trim().is_empty() {
                texts.push(text);
            }
        }
    }
    Ok(())
}

/// SQLite is in the public domain. Its note stands in the source, not in a file of its own.
fn sqlite_note(folder: &Path) -> Result<String> {
    let path = folder.join("sqlite3/sqlite3.c");
    let source = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    note_in(&String::from_utf8_lossy(&source))
        .ok_or_else(|| format!("{}: the note on copyright is not found", path.display()))
}

fn note_in(source: &str) -> Option<String> {
    let start = "** The author disclaims copyright to this source code.";
    let lines: Vec<&str> = source
        .lines()
        .skip_while(|line| !line.starts_with(start))
        .take_while(|line| line.starts_with("**") && !line.starts_with("***"))
        .map(|line| line[2..].strip_prefix(' ').unwrap_or(&line[2..]))
        .collect();
    let note = format!("SQLite\n\n{}", lines.join("\n"));
    note.contains(SQLITE_NOTE).then_some(note)
}

/// Same words, same text: line ends and blank ends of lines do not count.
fn tidy(text: &str) -> String {
    let lines: Vec<&str> = text
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim_end)
        .collect();
    lines.join("\n").trim_matches('\n').to_string()
}

fn document(crates: &BTreeSet<Crate>, texts: &Texts) -> String {
    let line = "=".repeat(80);
    let mut out = String::from(
        "SCSC contains the following software of other people. SCSC itself is under the GNU\n\
         General Public License, version 3 or later; see LICENSE. The licenses of the Rust\n\
         standard library are in RUST-LIBRARY-LICENSES.html.\n\n",
    );
    // Writing to a String cannot fail.
    for one in crates {
        let _ = writeln!(out, "{}: {}", one.id(), one.license);
    }
    for (text, users) in texts {
        let users: Vec<&str> = users.iter().map(String::as_str).collect();
        let _ = write!(
            out,
            "\n{line}\nUsed by: {}\n{line}\n\n{text}\n",
            users.join(", ")
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(name: &str) -> Crate {
        Crate {
            name: name.into(),
            version: "1.0.0".into(),
            license: "MIT".into(),
        }
    }

    /// A folder of crates below `target`, removed at the end.
    struct Registry(PathBuf);

    impl Registry {
        fn new(test: &str, files: &[(&str, &str)]) -> Self {
            let base = std::env::temp_dir().join(format!("scsc-{}-{test}", std::process::id()));
            for (path, text) in files {
                let path = base.join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
            Self(base)
        }

        fn texts(&self, names: &[&str], exceptions: &[(&str, &str)]) -> Result<Texts> {
            let crates = names.iter().map(|name| one(name)).collect();
            texts(&crates, std::slice::from_ref(&self.0), exceptions)
        }
    }

    impl Drop for Registry {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn own_crates_are_left_out_and_unknown_places_are_an_error() {
        let own = format!(
            "scsc v0.1.0 ({}/crates/scsc)|GPL-3.0-or-later",
            root().display()
        );
        let text = format!("{own}\na v1.0.0|MIT\n\nb v1.0.0 (proc-macro)|MIT\na v1.0.0|MIT\n");
        assert_eq!(
            parse_tree(&text).unwrap(),
            BTreeSet::from([one("a"), one("b")])
        );
        assert!(parse_tree("a v1.0.0 (https://example.com/a#123)|MIT").is_err());
        assert!(parse_tree("warning").is_err());
    }

    #[test]
    fn a_crate_without_text_needs_an_exception() {
        let files = [
            ("a-1.0.0/src/license.rs", "code"),
            ("a-1.0.0/LICENSE", " \n"),
        ];
        let registry = Registry::new("missing", &files);
        let error = registry.texts(&["a"], &[]).unwrap_err();
        assert!(error.contains("a 1.0.0: no license text"), "{error}");
        let texts = registry
            .texts(&["a"], &[("a", "from its web page")])
            .unwrap();
        assert!(texts.contains_key("from its web page"));
        let error = registry.texts(&["a", "gone"], &[("a", "x")]).unwrap_err();
        assert!(error.contains("gone 1.0.0: its source"), "{error}");
    }

    #[test]
    fn an_exception_that_is_not_needed_is_an_error() {
        let registry = Registry::new("unused", &[("a-1.0.0/LICENSE", "MIT")]);
        assert!(registry.texts(&["a"], &[("a", "x")]).is_err());
        assert!(registry.texts(&["a"], &[("b", "x")]).is_err());
    }

    #[test]
    fn equal_texts_appear_once_and_deep_ones_are_found() {
        let files = [
            ("a-1.0.0/LICENSE-MIT", "Copyright Zoë\r\nfree \r\n"),
            ("b-1.0.0/licence.md", "Copyright Zoë\nfree\n"),
            ("b-1.0.0/vendor/c/COPYING", "deep"),
        ];
        let registry = Registry::new("equal", &files);
        let texts = registry.texts(&["a", "b"], &[]).unwrap();
        let text = document(&BTreeSet::from([one("a"), one("b")]), &texts);
        assert_eq!(text.matches("Copyright Zoë\nfree\n").count(), 1);
        assert!(text.contains("Used by: a 1.0.0, b 1.0.0\n"));
        assert!(text.contains("Used by: b 1.0.0\n") && text.contains("\ndeep\n"));
    }

    #[test]
    fn a_version_at_the_end_of_a_name_is_no_file_type() {
        let files = [
            ("a-1.0.0/LICENSE-APACHE-2.0", "Apache"),
            ("a-1.0.0/LICENSE-2.0.html", "page"),
            ("a-1.0.0/release-2.0", "notes"),
        ];
        let registry = Registry::new("version", &files);
        let texts = registry.texts(&["a"], &[]).unwrap();
        assert_eq!(texts.keys().collect::<Vec<_>>(), ["Apache"]);
    }

    #[test]
    fn the_note_of_sqlite_is_required() {
        let source = "/*\n** 2001\n**\n** The author disclaims copyright to this source code.  In place of\n\
                      ** a legal notice, here is a blessing:\n**\n**    May you do good.\n**\n\
                      ****\n** Other text\n";
        let note = note_in(source).unwrap();
        assert!(note.contains("place of\na legal notice") && note.contains("   May you do good."));
        assert!(!note.contains("Other text") && !note.contains("2001"));
        assert_eq!(note_in("/* nothing */"), None);
    }
}
