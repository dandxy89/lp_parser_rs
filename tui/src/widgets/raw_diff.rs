//! Side-by-side raw text diff widget.
//!
//! Shows the actual file text for the currently selected entry, one column per
//! file. A word on a line that the same line of the other file does not have is
//! drawn in the removal colour on the left and the addition colour on the
//! right, so a changed coefficient stands out of a long row. Only the rows in
//! view are built, however long the entry.

use std::collections::HashMap;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::theme::theme;
use crate::widgets::panel_block;

/// The raw text of an entry in one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawText<'a> {
    /// The entry's source text.
    Text(&'a str),
    /// The file has no such entry.
    Absent,
    /// The entry exists but the file's format keeps no source positions (MPS).
    Unavailable,
}

/// Lines ahead of an entry's text: the column label and a blank line.
const HEADER_LINES: usize = 2;

/// Render a side-by-side raw text diff into `area`.
///
/// Returns the maximum line count across both columns (used for scroll clamping).
pub fn draw_raw_diff(
    frame: &mut Frame,
    area: Rect,
    old_text: RawText<'_>,
    new_text: RawText<'_>,
    scroll: usize,
    border_style: Style,
) -> usize {
    let block = panel_block(border_style)
        .title(Span::styled(" Raw Text \u{b7} r:parsed ", Style::default().fg(theme().accent).add_modifier(Modifier::BOLD)));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width < 5 || inner.height < 1 {
        return 0;
    }

    // Split into two columns with a 1-char divider.
    let chunks = Layout::horizontal([Constraint::Percentage(50), Constraint::Length(1), Constraint::Percentage(50)]).split(inner);

    let height = usize::from(inner.height);
    let left = build_column_lines(old_text, new_text, Side::Left, "File 1", scroll, height);
    let right = build_column_lines(new_text, old_text, Side::Right, "File 2", scroll, height);
    let max_lines = left.total.max(right.total);

    frame.render_widget(Paragraph::new(left.lines), chunks[0]);
    render_divider(frame, chunks[1], inner.height);
    frame.render_widget(Paragraph::new(right.lines), chunks[2]);

    max_lines
}

/// Which column a text is drawn in, which picks its highlight colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

/// The rows of one column that are in view, and how many rows it has in all.
struct Column<'a> {
    lines: Vec<Line<'a>>,
    total: usize,
}

/// The rows of a single column from `scroll`, at most `height` of them.
fn build_column_lines<'a>(text: RawText<'a>, other: RawText<'a>, side: Side, label: &str, scroll: usize, height: usize) -> Column<'a> {
    let t = theme();

    match text {
        RawText::Text(content) if !content.trim().is_empty() => {
            let header_style = Style::default().fg(t.accent).add_modifier(Modifier::BOLD);
            let other_lines: Vec<&str> = match other {
                RawText::Text(other) => other.lines().collect(),
                RawText::Absent | RawText::Unavailable => Vec::new(),
            };
            let compare = matches!(other, RawText::Text(_));
            let total = HEADER_LINES + content.lines().count();
            let mut lines = Vec::with_capacity(height.min(total));
            // The header scrolls away with the first rows.
            if scroll == 0 {
                lines.push(Line::from(Span::styled(format!(" {label}"), header_style)));
            }
            if scroll <= 1 {
                lines.push(Line::default());
            }
            let first = scroll.saturating_sub(HEADER_LINES);
            for (index, line) in content.lines().enumerate().skip(first).take(height.saturating_sub(lines.len())) {
                let counterpart = if compare { other_lines.get(index).copied() } else { None };
                lines.push(highlighted_line(line, counterpart, side));
            }
            Column { lines, total }
        }
        other => {
            let muted_style = Style::default().fg(t.muted);
            let note = if other == RawText::Unavailable { " [Raw text: LP files only]" } else { " [Not present in this file]" };
            let all =
                [Line::from(Span::styled(format!(" {label}"), muted_style)), Line::default(), Line::from(Span::styled(note, muted_style))];
            let total = all.len();
            Column { lines: all.into_iter().skip(scroll).take(height).collect(), total }
        }
    }
}

/// `line` with each word that `counterpart` (the same row of the other file)
/// lacks drawn in the side's change colour. A word counts once per occurrence,
/// so a coefficient that moves from one term to another still shows. With no
/// counterpart row, or none to compare against, the whole line is plain text.
fn highlighted_line<'a>(line: &'a str, counterpart: Option<&str>, side: Side) -> Line<'a> {
    let t = theme();
    let plain = Style::default().fg(t.text);
    let Some(counterpart) = counterpart else {
        return Line::from(Span::styled(line, plain));
    };
    let changed = Style::default().fg(if side == Side::Left { t.removed } else { t.added }).add_modifier(Modifier::BOLD);

    let mut remaining: HashMap<&str, usize> = HashMap::new();
    for word in counterpart.split_whitespace() {
        *remaining.entry(word).or_insert(0) += 1;
    }
    let mut spans: Vec<Span<'a>> = Vec::new();
    let mut run_start = 0;
    let mut run_changed = false;
    let flush = |end: usize, start: usize, is_changed: bool, spans: &mut Vec<Span<'a>>| {
        if end > start {
            spans.push(Span::styled(&line[start..end], if is_changed { changed } else { plain }));
        }
    };
    let mut cursor = 0;
    for word in line.split_whitespace() {
        // `split_whitespace` slices `line`, so the word's offset is the pointer distance.
        let at = word.as_ptr() as usize - line.as_ptr() as usize;
        let differs = match remaining.get_mut(word) {
            Some(count) if *count > 0 => {
                *count -= 1;
                false
            }
            _ => true,
        };
        if differs != run_changed {
            // Spaces between two runs belong to the earlier one, which keeps them unstyled in effect.
            flush(at, run_start, run_changed, &mut spans);
            run_start = at;
            run_changed = differs;
        }
        cursor = at + word.len();
    }
    flush(line.len().max(cursor), run_start, run_changed, &mut spans);
    if spans.is_empty() {
        spans.push(Span::styled(line, plain));
    }
    Line::from(spans)
}

/// Render a vertical divider line.
fn render_divider(frame: &mut Frame, area: Rect, height: u16) {
    let muted_style = Style::default().fg(theme().muted);
    let lines: Vec<Line<'_>> = (0..height).map(|_| Line::from(Span::styled("\u{2502}", muted_style))).collect();
    let para = Paragraph::new(lines);
    frame.render_widget(para, area);
}

/// Extract the raw LP text for an entry given its `byte_offset` in the source text.
///
/// Scans forward from `byte_offset` until a section keyword or the next named
/// entry (line starting with `identifier:`) is found, returning the slice.
pub fn extract_entry_text(raw_text: &str, byte_offset: usize) -> &str {
    debug_assert!(byte_offset <= raw_text.len(), "byte_offset {byte_offset} exceeds raw_text length {}", raw_text.len());

    if byte_offset >= raw_text.len() {
        return "";
    }

    let rest = &raw_text[byte_offset..];
    let end = find_next_entry_boundary(rest);
    rest[..end].trim()
}

/// Find the byte offset of the next entry or section boundary in `text`.
///
/// An entry ends when we encounter:
/// - A section keyword at the start of a line (case-insensitive):
///   `subject to`, `s.t.`, `st`, `bounds`, `binary`, `binaries`, `generals`,
///   `integers`, `semi-continuous`, `sos`, `end`, `minimize`, `maximize`, etc.
/// - A line that looks like a named entry: `identifier:` (but not `::` for SOS).
/// - EOF
fn find_next_entry_boundary(text: &str) -> usize {
    // `split_inclusive` keeps each line's terminator, so `offset` advances by
    // the bytes actually consumed: `lines()` strips `\r\n` as well as `\n`, and
    // counting one byte per terminator fell short on CRLF files.
    let mut offset = 0;

    for (line_number, line) in text.split_inclusive('\n').enumerate() {
        // Skip the first line (it's the start of the current entry).
        if line_number == 0 {
            offset += line.len();
            continue;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            offset += line.len();
            continue;
        }

        // Check for section keywords (case-insensitive).
        let lower = trimmed.to_ascii_lowercase();
        if is_section_keyword(&lower) {
            return offset;
        }

        // Check for named entry: identifier followed by `:` (but not `::` for SOS).
        if looks_like_named_entry(trimmed) {
            return offset;
        }

        offset += line.len();
    }

    debug_assert_eq!(offset, text.len(), "every byte of the text must be consumed");
    text.len()
}

/// Check if a lowercased, trimmed line starts with a section keyword.
fn is_section_keyword(lower: &str) -> bool {
    // Split on whitespace and check the first word, or check multi-word patterns.
    let first_word = lower.split_whitespace().next().unwrap_or("");

    matches!(
        first_word,
        "subject"
            | "such"
            | "s.t."
            | "st"
            | "st:"
            | "bounds"
            | "bound"
            | "binary"
            | "binaries"
            | "bin"
            | "generals"
            | "general"
            | "gen"
            | "integers"
            | "integer"
            | "semi-continuous"
            | "semis"
            | "semi"
            | "sos"
            | "end"
            | "minimize"
            | "minimise"
            | "minimum"
            | "min"
            | "maximize"
            | "maximise"
            | "maximum"
            | "max"
    )
}

/// Check if a line looks like a named constraint/objective entry (`name: ...`).
///
/// Heuristic: the line contains `:` (not `::`) and the part before `:` looks
/// like a single identifier (no spaces, no operators).
fn looks_like_named_entry(line: &str) -> bool {
    if let Some(colon_pos) = line.find(':') {
        // Exclude `::` (SOS weight separator).
        if line[colon_pos..].starts_with("::") {
            return false;
        }
        let before = line[..colon_pos].trim();
        // Must be a single token (no spaces) and non-empty.
        !before.is_empty() && !before.contains(' ') && !before.contains('\t')
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text of the spans drawn in `colour`, in order.
    fn coloured<'a>(line: &'a Line<'_>, colour: ratatui::style::Color) -> Vec<&'a str> {
        line.spans.iter().filter(|span| span.style.fg == Some(colour)).map(|span| span.content.as_ref()).collect()
    }

    #[test]
    fn a_changed_word_is_drawn_in_the_side_colour_and_the_rest_is_plain() {
        let t = theme();
        let old = highlighted_line("c1: 3 x + 2 y >= 4", Some("c1: 3 x + 5 y >= 4"), Side::Left);
        assert_eq!(coloured(&old, t.removed), ["2 "], "only the old coefficient is marked: {old:?}");
        let new = highlighted_line("c1: 3 x + 5 y >= 4", Some("c1: 3 x + 2 y >= 4"), Side::Right);
        assert_eq!(coloured(&new, t.added), ["5 "], "{new:?}");
        let text: String = new.spans.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(text, "c1: 3 x + 5 y >= 4", "no character is lost");
    }

    #[test]
    fn identical_lines_and_lines_with_no_counterpart_are_plain() {
        let t = theme();
        let same = highlighted_line("c1: x >= 1", Some("c1: x >= 1"), Side::Left);
        assert_eq!(coloured(&same, t.removed).len(), 0);
        let alone = highlighted_line("c1: x >= 1", None, Side::Right);
        assert_eq!(coloured(&alone, t.added).len(), 0);
    }

    #[test]
    fn only_the_rows_in_view_are_built() {
        let text = (0..10_000).fold(String::new(), |mut text, i| {
            use std::fmt::Write as _;
            writeln!(text, "row{i}: x{i} >= 1").expect("writing to a String cannot fail");
            text
        });
        let column = build_column_lines(RawText::Text(&text), RawText::Absent, Side::Left, "File 1", 5_000, 20);
        assert_eq!(column.total, 10_002, "the count covers every row and the header");
        assert_eq!(column.lines.len(), 20, "but a screenful is built");
        let first: String = column.lines[0].spans.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(first, "row4998: x4998 >= 1", "scrolling skips the two header lines too");
    }

    #[test]
    fn test_extract_entry_text_simple() {
        let text = "minimize\nobj: x1 + x2\nsubject to\nc1: x1 <= 10\nend\n";
        // "obj" starts at some offset; let's find it.
        let obj_offset = text.find("obj:").unwrap();
        let extracted = extract_entry_text(text, obj_offset);
        assert_eq!(extracted, "obj: x1 + x2");
    }

    #[test]
    fn test_extract_entry_text_constraint() {
        let text = "subject to\nc1: x1 + x2 <= 10\nc2: x3 >= 5\nend\n";
        let c1_offset = text.find("c1:").unwrap();
        let extracted = extract_entry_text(text, c1_offset);
        assert_eq!(extracted, "c1: x1 + x2 <= 10");
    }

    #[test]
    fn test_extract_entry_text_last_before_section() {
        let text = "subject to\nc1: x1 <= 10\nbounds\n0 <= x1 <= 5\nend\n";
        let c1_offset = text.find("c1:").unwrap();
        let extracted = extract_entry_text(text, c1_offset);
        assert_eq!(extracted, "c1: x1 <= 10");
    }

    #[test]
    fn test_extract_entry_text_crlf_keeps_the_whole_entry() {
        // Regression: offsets counted one byte per line terminator, so on CRLF
        // files each line lost a byte and a multi-line entry lost its tail.
        let text = "subject to\r\nc1: x1\r\n + x2\r\n + x3\r\n <= 10\r\nc2: x3 >= 5\r\nend\r\n";
        let c1_offset = text.find("c1:").unwrap();
        let extracted = extract_entry_text(text, c1_offset);
        assert_eq!(extracted, "c1: x1\r\n + x2\r\n + x3\r\n <= 10");
    }

    #[test]
    fn test_is_section_keyword() {
        assert!(is_section_keyword("bounds"));
        assert!(is_section_keyword("end"));
        assert!(is_section_keyword("subject to"));
        assert!(is_section_keyword("minimize"));
        assert!(!is_section_keyword("c1: x1 <= 10"));
        assert!(!is_section_keyword("x1"));
    }

    #[test]
    fn test_looks_like_named_entry() {
        assert!(looks_like_named_entry("c1: x1 <= 10"));
        assert!(looks_like_named_entry("obj: x1 + x2"));
        assert!(!looks_like_named_entry("x1 + x2 <= 10"));
        // `V1:1` looks like a named entry (single token before colon); this is an
        // acceptable false positive — SOS weights like this appear inside SOS entries
        // rather than at line boundaries the scanner encounters.
        assert!(looks_like_named_entry("V1:1"));
        // Double colon (SOS separator) should not match.
        assert!(!looks_like_named_entry("V1::1"));
    }
}
