//! Terminal-capability switches that change which glyphs and how much motion the UI uses.
//!
//! Both are process-wide and set once at startup, from `--ascii` / `--reduce-motion`
//! (and, for ASCII, a non-UTF-8 locale).

use std::sync::atomic::{AtomicBool, Ordering};

use ratatui::buffer::Buffer;

#[cfg(not(test))]
static ASCII: AtomicBool = AtomicBool::new(false);
static REDUCE_MOTION: AtomicBool = AtomicBool::new(false);

// Tests run in parallel threads and some render with ASCII on to check the
// guard below, so under test the switch is per thread rather than process-wide.
#[cfg(test)]
thread_local! {
    static ASCII: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(not(test))]
pub fn set_ascii(on: bool) {
    ASCII.store(on, Ordering::Relaxed);
}

#[cfg(not(test))]
pub fn ascii() -> bool {
    ASCII.load(Ordering::Relaxed)
}

#[cfg(test)]
pub fn set_ascii(on: bool) {
    ASCII.with(|flag| flag.set(on));
}

#[cfg(test)]
pub fn ascii() -> bool {
    ASCII.with(std::cell::Cell::get)
}

/// The single ASCII character that stands in for a non-ASCII glyph, one cell
/// for one cell so no layout shifts. `None` for anything else, which is
/// content (a name with an accent) rather than chrome.
pub const fn ascii_equivalent(glyph: char) -> Option<char> {
    Some(match glyph {
        // Box drawing: verticals, horizontals and dashes, then every corner and junction.
        '\u{2502}' | '\u{2503}' | '\u{2551}' => '|',
        '\u{2500}' | '\u{2501}' | '\u{2550}' | '\u{2014}' | '\u{2013}' | '\u{2212}' => '-',
        '\u{250c}' | '\u{2510}' | '\u{2514}' | '\u{2518}' | '\u{251c}' | '\u{2524}' | '\u{252c}' | '\u{2534}' | '\u{253c}' | '\u{256d}'
        | '\u{256e}' | '\u{256f}' | '\u{2570}' | '\u{250f}' | '\u{2513}' | '\u{2517}' | '\u{251b}' | '\u{2531}' | '\u{2532}'
        | '\u{2539}' | '\u{253a}' | '\u{21e7}' => '+',
        '\u{b7}' | '\u{2022}' => '.',
        '\u{2192}' | '\u{21c4}' | '\u{25b8}' | '\u{25ba}' => '>',
        '\u{2190}' => '<',
        '\u{2191}' => '^',
        '\u{2193}' | '\u{2713}' => 'v',
        '\u{394}' => 'D',
        '\u{d7}' | '\u{2717}' => 'x',
        '\u{2605}' | '\u{25cf}' => '*',
        // Backstop only: numbers are formatted with `infinity()`, which reads better.
        '\u{2026}' | '\u{221e}' => '~',
        _ => return None,
    })
}

/// Replace every chrome glyph in a finished frame by its ASCII stand-in.
///
/// Run once over the whole buffer when `--ascii` is on, so a glyph written
/// directly into a widget cannot leak out: the promise of the flag is kept at
/// the one place every cell passes through.
pub fn asciify(buffer: &mut Buffer) {
    for cell in &mut buffer.content {
        let mut chars = cell.symbol().chars();
        if let (Some(glyph), None) = (chars.next(), chars.next())
            && let Some(replacement) = ascii_equivalent(glyph)
        {
            cell.set_char(replacement);
        }
    }
}

pub fn set_reduce_motion(on: bool) {
    REDUCE_MOTION.store(on, Ordering::Relaxed);
}

pub fn reduce_motion() -> bool {
    REDUCE_MOTION.load(Ordering::Relaxed)
}

/// Infinity: `∞`, or `inf`.
pub fn infinity() -> &'static str {
    if ascii() { "inf" } else { "\u{221e}" }
}

/// The marker for a renamed entry (`⇄`).
pub fn renamed() -> &'static str {
    if ascii() { ">" } else { "\u{21c4}" }
}

/// A filled status dot (`●`).
pub fn dot() -> &'static str {
    if ascii() { "*" } else { "\u{25cf}" }
}

/// A completion tick (`✓`).
pub fn tick() -> &'static str {
    if ascii() { "v" } else { "\u{2713}" }
}

/// Whether the locale (`LC_ALL`, then `LC_CTYPE`, then `LANG`; the first one set wins)
/// names a non-UTF-8 charset. An unset locale is taken to be UTF-8.
pub fn locale_is_not_utf8(lc_all: Option<&str>, lc_ctype: Option<&str>, lang: Option<&str>) -> bool {
    [lc_all, lc_ctype, lang].into_iter().flatten().find(|value| !value.is_empty()).is_some_and(|value| {
        let lower = value.to_ascii_lowercase();
        !(lower.contains("utf-8") || lower.contains("utf8"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_locale_variable_set_decides() {
        assert!(!locale_is_not_utf8(None, None, None), "unset is UTF-8");
        assert!(!locale_is_not_utf8(None, None, Some("en_GB.UTF-8")));
        assert!(!locale_is_not_utf8(Some("C.utf8"), None, Some("C")), "LC_ALL outranks LANG");
        assert!(locale_is_not_utf8(None, None, Some("C")));
        assert!(locale_is_not_utf8(Some("POSIX"), None, Some("en_GB.UTF-8")));
        assert!(!locale_is_not_utf8(Some(""), None, Some("en_GB.UTF-8")), "empty counts as unset");
    }

    #[test]
    fn asciify_replaces_chrome_one_cell_for_one_cell_and_leaves_content() {
        let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 6, 1));
        buffer.set_string(0, 0, "\u{2502}\u{2192}\u{394}\u{e9}a\u{2014}", ratatui::style::Style::default());
        asciify(&mut buffer);
        let text: String = buffer.content.iter().map(ratatui::buffer::Cell::symbol).collect();
        assert_eq!(text, "|>D\u{e9}a-", "an accented letter is content, not chrome");
    }

    #[test]
    fn every_replacement_is_a_single_ascii_character() {
        for glyph in ('\u{80}'..='\u{2fff}').filter(|glyph| ascii_equivalent(*glyph).is_some()) {
            assert!(ascii_equivalent(glyph).is_some_and(|c| c.is_ascii() && !c.is_control()), "{glyph:?}");
        }
    }
}
