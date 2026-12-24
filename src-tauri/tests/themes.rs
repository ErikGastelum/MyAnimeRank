//! The themes (PRD 4.45): every theme names every color, its text can be read,
//! and neither page writes a color of its own.

use std::collections::BTreeMap;

const CSS: &str = include_str!("../../frontend/themes.css");
const INDEX: &str = include_str!("../../frontend/index.html");
const MINI: &str = include_str!("../../frontend/mini.html");

type Theme = BTreeMap<String, String>;

fn themes() -> BTreeMap<String, Theme> {
    let mut out = BTreeMap::new();
    for part in CSS.split("[data-theme=\"").skip(1) {
        let (id, rest) = part.split_once("\"]{").expect("a theme's block");
        let body = rest.split_once('}').expect("the block's end").0;
        let names = body.split(';').filter_map(|d| d.trim().strip_prefix("--")?.split_once(':'));
        out.insert(id.to_string(), names.map(|(n, v)| (n.to_string(), v.to_string())).collect());
    }
    out
}

fn luminance(hex: &str) -> f64 {
    let hex = hex.trim_start_matches('#');
    assert_eq!(hex.len(), 6, "#{hex} isn't a six-digit color");
    let channel = |i: usize| {
        let c = f64::from(u8::from_str_radix(&hex[i..i + 2], 16).unwrap()) / 255.0;
        if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(0) + 0.7152 * channel(2) + 0.0722 * channel(4)
}

fn contrast(a: &str, b: &str) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[test]
fn every_theme_has_every_color_and_a_tile_in_settings() {
    let themes = themes();
    assert_eq!(themes.len(), 6);
    let names: Vec<_> = themes["midnight"].keys().collect();
    for (id, theme) in &themes {
        assert_eq!(theme.keys().collect::<Vec<_>>(), names, "{id}");
        assert!(INDEX.contains(&format!("['{id}','")), "{id} has no tile in Settings");
    }
}

/// `color` at `share` over `under`, as `color-mix(in srgb, …, transparent)` draws it.
fn tint(color: &str, share: f64, under: &str) -> String {
    let channel = |hex: &str, i: usize| f64::from(u8::from_str_radix(&hex[i..i + 2], 16).unwrap());
    let mix = |i| (channel(color, i) * share + channel(under, i) * (1.0 - share)).round() as u8;
    format!("#{:02x}{:02x}{:02x}", mix(1), mix(3), mix(5))
}

#[test]
fn text_can_be_read_in_every_theme() {
    let mut low = Vec::new();
    for (id, t) in themes() {
        let mut check = |text: &str, on: &str, least: f64| {
            let c = contrast(&t[text], &t[on]);
            if c < least {
                low.push(format!("{id}: {text} on {on} is {c:.2}"));
            }
        };
        for surface in ["bg0", "bg1", "s1", "s2", "s3"] {
            for text in ["t1", "t2", "t3", "t4", "accent", "friend", "good", "bad", "warn", "streak"] {
                check(text, surface, 4.5);
            }
        }
        for fill in ["accent", "accent-hover", "warn", "streak"] {
            check("on", fill, 4.5);
        }
        check("on-soft", "accent", 4.5);
        check("bg1", "accent", 4.5);
        for n in 1..=8 {
            check(&format!("hue{n}"), "bg1", 3.0);
        }
        // "Favorited" sits on an 18% tint of its own color, on the page.
        for page in ["bg1", "glow"] {
            let c = contrast(&t["fav"], &tint(&t["fav"], 0.18, &t[page]));
            if c < 4.5 {
                low.push(format!("{id}: fav on its tint over {page} is {c:.2}"));
            }
        }
    }
    assert!(low.is_empty(), "{low:#?}");
}

/// `color-scheme` picks the look of what the browser draws itself, such as a
/// date field's calendar icon, so it belongs to the theme alone.
#[test]
fn only_the_theme_says_whether_it_is_light_or_dark() {
    for part in CSS.split("[data-theme=\"").skip(1) {
        let (id, rest) = part.split_once("\"]{").expect("a theme's block");
        let page = &themes()[id]["bg1"];
        let scheme = if luminance(page) > 0.5 { "light" } else { "dark" };
        let body = rest.split_once('}').expect("the block's end").0;
        assert!(body.contains(&format!("color-scheme:{scheme};")), "{id} should be {scheme}");
    }
    for (page, html) in [("index.html", INDEX), ("mini.html", MINI)] {
        for (n, line) in html.lines().enumerate() {
            let line = line.to_ascii_lowercase();
            assert!(!line.contains("color-scheme") && !line.contains("colorscheme"), "{page}:{} sets its own color-scheme", n + 1);
        }
    }
}

/// Colors that stay the same in every theme: the initials and edge of a cover
/// that has no picture, and the close button's red.
#[test]
fn the_pages_write_no_colors_of_their_own() {
    const FIXED: [&str; 2] = ["#c0392b", "#fff"];
    let mut found = Vec::new();
    for (page, html) in [("index.html", INDEX), ("mini.html", MINI)] {
        for (n, line) in html.lines().enumerate() {
            for (i, _) in line.match_indices('#') {
                let digits: String = line[i + 1..].chars().take_while(char::is_ascii_alphanumeric).collect();
                let color = matches!(digits.len(), 3 | 6 | 8) && digits.chars().all(|c| c.is_ascii_hexdigit());
                // In a comment "#425" is a pull request, and "&#8677;" a character.
                let not_css = line[..i].ends_with('&') || digits.chars().all(|c| c.is_ascii_digit()) && digits.len() == 3;
                if color && !not_css && !FIXED.contains(&format!("#{digits}").as_str()) {
                    found.push(format!("{page}:{} #{digits}", n + 1));
                }
            }
            for (i, _) in line.match_indices("rgba(") {
                if !line[i..].starts_with("rgba(255,255,255,") {
                    found.push(format!("{page}:{} {}", n + 1, line[i..].chars().take(20).collect::<String>()));
                }
            }
        }
    }
    assert!(found.is_empty(), "use a name from themes.css: {found:#?}");
}

#[test]
fn every_color_name_the_pages_use_exists() {
    let names = &themes()["midnight"];
    for (page, html) in [("index.html", INDEX), ("mini.html", MINI)] {
        for (i, _) in html.match_indices("var(--") {
            let name: String = html[i + 6..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
            // Text sizes, the wrap's cover color, the focus outline's and the
            // height of what covers the list are set by the page.
            let own = name.starts_with("fs-") || ["wr-accent", "focus", "bulk-top"].contains(&name.as_str());
            // `var(--hue${n})`: the rest of the name is worked out later.
            let own = own || html[i + 6 + name.len()..].starts_with('$');
            assert!(own || names.contains_key(&name), "{page} uses --{name}, which themes.css doesn't have");
        }
    }
}
