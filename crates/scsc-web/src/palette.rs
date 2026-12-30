// SPDX-License-Identifier: GPL-3.0-or-later
//! Checks the style sheet without a browser: colours, sizes and long names (REQ-014, REQ-025).

const CSS: &str = include_str!("../../../web/static/style.css");

type Rgb = [f64; 3];

/// The variables of the block that starts with this selector.
fn block(selector: &str) -> &'static str {
    let (_, rest) = CSS.split_once(&format!("\n{selector} {{")).expect(selector);
    rest.split_once('}').expect("the end of the block").0
}

fn neon() -> &'static str {
    block(":root[data-theme=\"neon\"]")
}

fn value<'a>(block: &'a str, name: &str) -> &'a str {
    let (_, rest) = block.split_once(&format!("--{name}:")).expect(name);
    rest.split_once(';').expect("the end of the value").0.trim()
}

/// The value of a property in the first rule with this selector that sets it.
fn declared(css: &'static str, selector: &str, property: &str) -> Option<&'static str> {
    css.split('}').find_map(|rule| {
        let (head, body) = rule.rsplit_once('{')?;
        let mut selectors = head.lines().last()?.split(',');
        selectors.find(|s| s.trim() == selector)?;
        body.split(';').find_map(|line| {
            let (name, value) = line.split_once(':')?;
            (name.trim() == property).then(|| value.trim())
        })
    })
}

/// The value of a property inside of the media blocks with this condition.
fn declared_when(condition: &str, selector: &str, property: &str) -> Option<&'static str> {
    CSS.split("\n@media ").skip(1).find_map(|rest| {
        let (query, _) = rest.split_once('{')?;
        let (rules, _) = rest.split_once("\n}")?;
        let rules = query.contains(condition).then_some(rules)?;
        declared(rules, selector, property)
    })
}

fn hex(text: &str) -> Rgb {
    assert_eq!(
        text.len(),
        7,
        "{text}: the canvas and the tests need #rrggbb"
    );
    [1, 3, 5].map(|i| f64::from(u8::from_str_radix(&text[i..i + 2], 16).expect("a colour")))
}

/// A colour with its opacity, such as rgba(1, 2, 3, 0.4).
fn rgba(text: &str) -> (Rgb, f64) {
    let inner = text.strip_prefix("rgba(").and_then(|t| t.strip_suffix(')'));
    let parts: Vec<f64> = inner
        .expect(text)
        .split(',')
        .map(|p| p.trim().parse().expect("a number"))
        .collect();
    ([parts[0], parts[1], parts[2]], parts[3])
}

fn over((top, alpha): (Rgb, f64), below: Rgb) -> Rgb {
    [0, 1, 2].map(|i| top[i] * alpha + below[i] * (1.0 - alpha))
}

/// The filter "saturate" of the panels, as in the Filter Effects specification.
fn saturated(c: Rgb, by: f64) -> Rgb {
    let grey = 0.213 * c[0] + 0.715 * c[1] + 0.072 * c[2];
    c.map(|v| (grey + (v - grey) * by).clamp(0.0, 255.0))
}

fn linear(c: Rgb) -> Rgb {
    c.map(|v| {
        let v = v / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    })
}

/// Contrast as defined by the WCAG.
fn contrast(a: Rgb, b: Rgb) -> f64 {
    let light = |c: Rgb| {
        let [r, g, b] = linear(c);
        0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
    };
    let (a, b) = (light(a), light(b));
    a.max(b) / a.min(b)
}

/// "axis" too: with "Colour by server" the lines of the speeds have this colour.
const LINES: [&str; 9] = [
    "down", "up", "net", "isp", "gateway", "loaded", "other", "critical", "axis",
];
const TEXTS: [&str; 4] = ["ink", "ink-2", "good-ink", "bad-ink"];

/// What can lie below a panel: the ground alone, and the middle of each light. All places
/// between them are darker than the brightest of these.
fn grounds() -> Vec<(&'static str, Rgb)> {
    ["bg", "blob-1", "blob-2", "blob-3", "blob-4"]
        .map(|name| (name, hex(value(neon(), name))))
        .to_vec()
}

fn panel(ground: Rgb) -> Rgb {
    let filter = value(neon(), "glass-filter");
    let (_, by) = filter.split_once("saturate(").expect("a saturation");
    let by = by.trim_end_matches(')').parse().expect("a number");
    let glass = over(rgba(value(neon(), "glass")), saturated(ground, by));
    // The reflection at the top edge is the brightest place.
    over(rgba(value(neon(), "sheen")), glass)
}

// REQ-025
#[test]
fn neon_texts_are_readable_over_every_light() {
    for (name, ground) in grounds() {
        let panel = panel(ground);
        let chart = over(rgba(value(neon(), "chart")), panel);
        let button = over(rgba(value(neon(), "control")), panel);
        for text in TEXTS {
            let ink = hex(value(neon(), text));
            for (place, below) in [
                ("page", ground),
                ("panel", panel),
                ("chart", chart),
                ("button", button),
            ] {
                let ratio = contrast(ink, below);
                assert!(
                    ratio >= 4.5,
                    "{text} on the {place} over {name}: {ratio:.2}"
                );
            }
        }
    }
    // Dialogs and tooltips lie over texts and lines, at worst over plain white.
    for place in ["dialog", "tip"] {
        let below = over(rgba(value(neon(), place)), [255.0; 3]);
        let below = over(rgba(value(neon(), "sheen")), below);
        for text in TEXTS {
            let ratio = contrast(hex(value(neon(), text)), below);
            assert!(ratio >= 4.5, "{text} on the {place}: {ratio:.2}");
        }
    }
    let on = |name| hex(value(neon(), name));
    assert!(contrast(on("control-on"), on("control-on-ink")) >= 4.5);
}

// REQ-025
#[test]
fn neon_lines_stand_out_over_every_light() {
    for (name, ground) in grounds() {
        let chart = over(rgba(value(neon(), "chart")), panel(ground));
        for line in LINES {
            let ratio = contrast(hex(value(neon(), line)), chart);
            assert!(ratio >= 3.0, "{line} over {name}: {ratio:.2}");
        }
    }
}

/// How a colour looks: with usual sight, and without one of the three kinds of cones
/// (Machado, Oliveira and Fernandes 2009, full strength, on linear values).
const SIGHTS: [(&str, [f64; 9]); 4] = [
    ("usual", [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
    (
        "protanopia",
        [
            0.152286, 1.052583, -0.204868, 0.114503, 0.786281, 0.099216, -0.003882, -0.048116,
            1.051998,
        ],
    ),
    (
        "deuteranopia",
        [
            0.367322, 0.860646, -0.227968, 0.280085, 0.672501, 0.047413, -0.011820, 0.042940,
            0.968881,
        ],
    ),
    (
        "tritanopia",
        [
            1.255528, -0.076749, -0.178779, -0.078411, 0.930809, 0.147602, 0.004733, 0.691367,
            0.303900,
        ],
    ),
];

/// Place in the colour space OKLab, where equal steps look about equally large.
fn seen(color: Rgb, sight: &[f64; 9]) -> Rgb {
    let c = linear(color);
    let [r, g, b] = [0, 3, 6]
        .map(|n| (sight[n] * c[0] + sight[n + 1] * c[1] + sight[n + 2] * c[2]).clamp(0.0, 1.0));
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    [
        0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
    ]
}

/// The smallest distance between two of these colours.
fn closest(block: &'static str, names: &[&str], sight: &[f64; 9]) -> f64 {
    let places: Vec<Rgb> = names
        .iter()
        .map(|n| seen(hex(value(block, n)), sight))
        .collect();
    let mut least = f64::INFINITY;
    for (i, a) in places.iter().enumerate() {
        for b in &places[i + 1..] {
            let square: f64 = (0..3).map(|k| (a[k] - b[k]).powi(2)).sum();
            least = least.min(square.sqrt());
        }
    }
    least
}

// REQ-025
#[test]
fn neon_series_are_told_apart_at_least_as_well_as_dark_ones() {
    let dark = block(":root[data-theme=\"dark\"]");
    // The colours that meet in one chart.
    for names in [
        &["down", "up", "net"][..],
        &["net", "loaded"],
        &["net", "isp", "gateway"],
        &["down", "up", "net", "other"],
    ] {
        for (sight, matrix) in &SIGHTS {
            let (ours, theirs) = (closest(neon(), names, matrix), closest(dark, names, matrix));
            assert!(
                ours >= theirs,
                "{names:?}, {sight}: {ours:.3}, dark {theirs:.3}"
            );
        }
    }
}

// REQ-025
#[test]
fn neon_sets_every_colour_itself() {
    // With a dark system the block of the dark theme also applies and would show through.
    let names = |block: &'static str| {
        block
            .split(';')
            .filter_map(|line| Some(line.trim().strip_prefix("--")?.split_once(':')?.0))
            .collect::<Vec<&str>>()
    };
    let own = names(neon());
    let missing: Vec<&str> = names(block(":root"))
        .into_iter()
        .filter(|name| !own.contains(name))
        .collect();
    assert_eq!(missing, [""; 0]);
}

// REQ-025
#[test]
fn the_banner_keeps_its_red_bar_in_neon() {
    let bar = |rule: &'static str| {
        let (_, rest) = rule.split_once("border-left:").expect("a bar");
        rest.split(';').next().expect("its value").trim()
    };
    let glass = ":root[data-theme=\"neon\"] :is(.glass, .tip)";
    let banner = ":root[data-theme=\"neon\"] .banner";
    assert!(block(glass).contains("border:"), "it would hide the bar");
    assert_eq!(bar(block(banner)), bar(block(".banner")));
    // Both selectors weigh the same, so the later one wins.
    assert!(CSS.find(banner) > CSS.find(glass));
}

// REQ-025
#[test]
fn neon_respects_less_transparency_and_never_moves_by_itself() {
    let from = CSS.find("/* Theme \"Neon\"").expect("the start");
    let to = CSS.find("/* End of the theme \"Neon\"").expect("the end");
    let theme = &CSS[from..to];
    let (_, calm) = theme
        .split_once("@media (prefers-reduced-transparency: reduce)")
        .expect("a part for less transparency");
    for name in ["glass", "chart", "dialog", "tip"] {
        let (_, alpha) = rgba(value(calm, name));
        assert!((0.95..1.0).contains(&alpha), "{name}: nearly solid");
    }
    for moving in ["animation", "@keyframes"] {
        assert!(!theme.contains(moving), "{moving}");
    }
    assert!(!CSS.contains("infinite"), "nothing moves all the time");
}

const FORCED: &str = "(forced-colors: active)";

// REQ-014
#[test]
fn forced_colours_still_show_what_is_chosen() {
    // The variables reach every rule for a chosen button, also the heavier ones of the tabs.
    for (variable, property, system) in [
        ("--control-on", "background", "Highlight"),
        ("--control-on-ink", "color", "HighlightText"),
    ] {
        for chosen in [
            "button[aria-pressed=\"true\"]",
            "button[aria-selected=\"true\"]",
        ] {
            let usual = declared(CSS, chosen, property);
            assert_eq!(usual, Some(format!("var({variable})").as_str()), "{chosen}");
            let forced = |name| declared_when(FORCED, chosen, name);
            assert_eq!(forced("forced-color-adjust"), Some("none"), "{chosen}");
            assert_eq!(forced(variable), Some(system), "{chosen}");
        }
    }
    assert_eq!(
        declared_when(FORCED, "canvas", "forced-color-adjust"),
        Some("none"),
        "the labels of a chart need the ground of their theme"
    );
}

// REQ-014, REQ-025
#[test]
fn charts_are_readable_on_white_paper_and_with_forced_colours() {
    assert_eq!(
        declared(CSS, "canvas", "print-color-adjust"),
        Some("exact"),
        "browsers print no grounds by themselves"
    );
    // The panels of Neon have no ground of their own there, so white can lie below a chart.
    for condition in ["print", FORCED] {
        let chart = declared_when(condition, ":root[data-theme=\"neon\"]", "--chart");
        let ground = match chart.unwrap_or(value(neon(), "chart")) {
            "var(--surface)" => hex(value(neon(), "surface")),
            clear => over(rgba(clear), [255.0; 3]),
        };
        for text in ["ink", "ink-2"] {
            let ratio = contrast(hex(value(neon(), text)), ground);
            assert!(ratio >= 4.5, "{condition}, {text}: {ratio:.2}");
        }
    }
}

// REQ-014
#[test]
fn long_names_of_connections_wrap() {
    for text in [
        "#basis",
        "#reference-text",
        "#s-for",
        "#offline",
        "#error-text",
    ] {
        let wrap = declared(CSS, text, "overflow-wrap");
        assert_eq!(wrap, Some("anywhere"), "{text}");
    }
}

// REQ-014
#[test]
fn all_texts_follow_the_font_size_of_the_browser() {
    let fonts = CSS.split([';', '{', '}']).map(str::trim);
    let fixed: Vec<&str> = fonts
        .filter(|line| line.starts_with("font:") || line.starts_with("font-size:"))
        .filter(|line| line.contains("px"))
        .collect();
    assert_eq!(fixed, [""; 0]);
    // 15 px with the usual size of 16 px.
    let body = declared(CSS, "body", "font").expect("a font");
    assert!(body.starts_with("0.9375rem/"), "{body}");
}
