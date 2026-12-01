//! Help pop-up overlay widget.
//!
//! Renders a centred pop-up listing all keybindings grouped by category.

use std::sync::LazyLock;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use crate::app::App;
use crate::theme::theme;
use crate::widgets::panel_block;

const HELP_TEXT: &[&str] = &[
    "",
    "  Navigation              Filters             Other",
    "  ─────────               ───────             ─────",
    "  j / ↓     Down          a   All             /       Search",
    "  k / ↑     Up            +   Added           Ctrl-p  Commands (or :)",
    "  g / Home  Top           -   Removed         ?       This help",
    "  G / End   Bottom        m   Modified        q       Quit",
    "  [ / ]     Prev/next     =   Renamed         Ctrl-C  Force quit",
    "            section       o   Ignore order",
    "  n / N     Next / prev",
    "            search match",
    "  Ctrl-d    Half page ↓                       Clipboard",
    "  Ctrl-u    Half page ↑                       ─────────",
    "  PgDn      Page ↓ (Ctrl-f)                   yy      Yank name",
    "  PgUp      Page ↑ (Ctrl-b)                   yo      Yank old (file 1)",
    "                                              yn      Yank new (file 2)",
    "                                              Y       Yank detail",
    "                                              w       Export CSV",
    "  Ctrl-o    Jump back",
    "  Ctrl-i    Jump forward",
    "",
    "  View",
    "  ────",
    "  r         Toggle raw text view",
    "  s         Cycle sort: name \u{2192} |\u{394}| \u{2192} rel\u{394}",
    "  t / T     Cycle rel / abs tolerance (rebuilds diff;",
    "            a non-preset CLI value restarts at off)",
    "  Tab       Next panel (⇧Tab too)",
    "  Enter     Go to detail",
    "  h / l     Sidebar / Detail (← / → too)",
    "  1–5       Jump to section (5: Numerics)",
    "  < / >     Narrow / widen the sidebar",
    "  M         Mouse capture on/off (off: select text)",
    "  Esc       Back to the list; in the list, clear the filter",
    "  :         Palette > 'Show recent messages'",
    "",
    "  Analyses",
    "  ────────",
    "  S         Solve problem",
    "  E         What-if: edit constraint RHS & re-solve",
    "  P         Rewrite: presolve & compare solves",
    "            (in the picker: l logs what our rules",
    "             remove, H what HiGHS's presolve does)",
    "  D         Diagnostics: why is the solve slow?",
    "  B         Solve profile: compare HiGHS configs",
    "  O         Probe a MIP at its root",
    "  U         Unbounded: which variables run away?",
    "  I         Infeasible: minimal conflicting set",
    "  R         Ranging: how far can a coefficient move?",
    "",
    "  Search (Telescope-style pop-up)",
    "  ──────────────────────────────",
    "  /             Open search pop-up",
    "  ↓ / Ctrl-n    Next result",
    "  ↑ / Ctrl-p    Prev result",
    "  Tab           Complete with selected name",
    "  Enter         Jump to selected entry",
    "  Esc           Cancel search",
    "  ←/→ Ctrl-w/u  Edit query (readline-style)",
    "",
    "  Search Modes (type prefix in pop-up)",
    "  ───────────────────────────────────",
    "  query       Fuzzy (default)",
    "  r:pattern   Regex",
    "  s:text      Substring",
    "  c:text      Content (variables, coefficients, RHS)",
    "",
    "  Solver Results (after S → solve)",
    "  ────────────────────────────────",
    "  y         Yank results to clipboard",
    "  w         Write results to CSV (diff in both mode)",
    "  d         Toggle diff-only (both mode)",
    "  t / T     Cycle delta threshold (both mode)",
    "  e         Diagnose infeasibility",
    "  1–5       Switch tab",
    "  Esc       Close (result cached until input changes)",
    "  Esc       While solving: interrupt HiGHS (q asks to quit)",
    "",
    "  Mouse: scroll wheel navigates, click selects.",
    "  To select text, hold Shift while dragging (Option",
    "  on macOS terminals), or press M to release the mouse.",
    "",
];

/// Inspect-mode keybindings: diff-only actions (filters, tolerance, raw view,
/// delta sorts, side yanks) are omitted since they do not apply to a single file.
const INSPECT_HELP_TEXT: &[&str] = &[
    "",
    "  Single-file inspect mode",
    "  ───────────────────────",
    "",
    "  Navigation                                      Other",
    "  ─────────                                       ─────",
    "  j / ↓            Down                           /       Search",
    "  k / ↑            Up                             Ctrl-p  Commands (or :)",
    "  g / Home         Top                            ?       This help",
    "  G / End          Bottom                         q       Quit",
    "  [ / ]            Prev/next section              Ctrl-C  Force quit",
    "  n / N            Next / prev match",
    "  Ctrl-d / Ctrl-u  Half page ↓ / ↑                Clipboard",
    "  PgDn / PgUp      Page ↓ / ↑ (Ctrl-f / Ctrl-b)   ─────────",
    "  Ctrl-o / Ctrl-i  Jump back / forward            yy      Yank name",
    "  Tab / ⇧Tab       Next panel (cycles)            Y       Yank detail",
    "  Enter            Go to detail                   w       Export CSV",
    "  h / l (← / →)    Sidebar / Detail",
    "  1–5              Jump to section (5: Numerics)",
    "  Esc              Back to the list",
    "  < / >            Narrow / widen the sidebar",
    "  M                Mouse capture on/off (off: select text)",
    "  :                Palette > 'Show recent messages'",
    "",
    "  Analyses",
    "  ────────",
    "  S         Solve this model",
    "  E         What-if: edit constraint RHS & re-solve",
    "  P         Rewrite: presolve & compare solves",
    "  D         Diagnostics: why is the solve slow?",
    "  B         Solve profile: compare HiGHS configs",
    "  O         Probe a MIP at its root",
    "  U         Unbounded: which variables run away?",
    "  I         Infeasible: minimal conflicting set",
    "  R         Ranging: how far can a coefficient move?",
    "",
    "  Search (Telescope-style pop-up)",
    "  ──────────────────────────────",
    "  /             Open search pop-up",
    "  ↓ / Ctrl-n    Next result",
    "  ↑ / Ctrl-p    Prev result",
    "  Tab           Complete with selected name",
    "  Enter         Jump to selected entry",
    "  Esc           Cancel search",
    "  ←/→ Ctrl-w/u  Edit query (readline-style)",
    "",
    "  Search Modes (type prefix in pop-up)",
    "  ───────────────────────────────────",
    "  query       Fuzzy (default)",
    "  r:pattern   Regex",
    "  s:text      Substring",
    "  c:text      Content (variables, coefficients, RHS)",
    "",
    "  Solver Results (after S → solve)",
    "  ────────────────────────────────",
    "  y         Yank results to clipboard",
    "  w         Write results to CSV (diff in both mode)",
    "  d         Toggle diff-only (both mode)",
    "  t / T     Cycle delta threshold (both mode)",
    "  e         Diagnose infeasibility",
    "  1–5       Switch tab",
    "  Esc       Close (result cached until input changes)",
    "  Esc       While solving: interrupt HiGHS (q asks to quit)",
    "",
    "  Mouse: scroll wheel navigates, click selects.",
    "  To select text, hold Shift while dragging (Option",
    "  on macOS terminals), or press M to release the mouse.",
    "",
];

/// The side-by-side key tables of each help text: the rows they span, and
/// the column at which each table after the first begins.
struct ColumnBlock {
    rows: std::ops::RangeInclusive<usize>,
    columns: &'static [usize],
}

/// `HELP_TEXT` rows 1–17: Navigation, Filters, and Other/Clipboard.
const HELP_COLUMNS: ColumnBlock = ColumnBlock { rows: 1..=17, columns: &[26, 46] };

/// `INSPECT_HELP_TEXT` rows 4–21: Navigation, and Other/Clipboard.
const INSPECT_HELP_COLUMNS: ColumnBlock = ColumnBlock { rows: 4..=21, columns: &[50] };

/// Narrowest the help pop-up ever gets, even for short text.
const MIN_POPUP_WIDTH: u16 = 60;

/// Desired popup width for a given help text: the longest line plus borders and
/// padding. The inspect help lays its keys out in two columns and needs more
/// room than the diff help; deriving the width keeps both legible instead of
/// silently cutting the right-hand column off mid-word.
fn desired_width<S: AsRef<str>>(text: &[S]) -> u16 {
    let longest = text.iter().map(|line| line.as_ref().chars().count()).max().unwrap_or(0);
    let longest = u16::try_from(longest).unwrap_or(u16::MAX);
    longest.saturating_add(4).max(MIN_POPUP_WIDTH)
}
/// Desired popup height for a given help text: all lines plus top/bottom borders.
/// Clamped to the terminal at draw time, so on short terminals the content
/// scrolls instead of being silently truncated.
const fn desired_height(lines: usize) -> u16 {
    #[expect(clippy::cast_possible_truncation)] // help text is a few dozen lines
    let lines = lines as u16;
    lines.saturating_add(2)
}

/// Re-flow `text` for a narrow terminal: the side-by-side key tables in
/// `block` are stacked one above the next instead, so no table is cut off at
/// the right edge. Blank runs inside a table collapse to one separator line.
fn stack_columns(text: &[&str], block: &ColumnBlock) -> Vec<String> {
    let slice = |line: &str, from: usize, to: Option<usize>| -> String {
        let chars = line.chars().skip(from);
        let segment: String = match to {
            Some(to) => chars.take(to.saturating_sub(from)).collect(),
            None => chars.collect(),
        };
        segment.trim_end().to_owned()
    };
    let rows = &text[block.rows.clone()];
    let mut out: Vec<String> = text[..*block.rows.start()].iter().map(|line| (*line).to_owned()).collect();
    let mut starts = vec![0];
    starts.extend_from_slice(block.columns);
    for (index, &from) in starts.iter().enumerate() {
        let to = starts.get(index + 1).copied();
        let mut column: Vec<String> = Vec::new();
        for row in rows {
            let segment = slice(row, from, to);
            // Later tables begin mid-line; indent them like the first.
            let segment = if index > 0 && !segment.is_empty() { format!("  {segment}") } else { segment };
            if segment.is_empty() && column.last().is_none_or(String::is_empty) {
                continue;
            }
            column.push(segment);
        }
        while column.last().is_some_and(String::is_empty) {
            column.pop();
        }
        if index > 0 {
            out.push(String::new());
        }
        out.extend(column);
    }
    out.extend(text[block.rows.end() + 1..].iter().map(|line| (*line).to_owned()));
    out
}

/// Style the help text so its structure is visible: the rules under group
/// headings drop back to the muted colour, and the heading each rule sits under
/// comes forward in the accent. The help screen is otherwise one flat wall of
/// text, and it is the screen a new user reads first.
fn style_help<S: AsRef<str>>(text: &[S]) -> Vec<Line<'static>> {
    let t = theme();
    let body = Style::default().fg(t.text);
    let rule = Style::default().fg(t.muted);
    let heading = Style::default().fg(t.heading).add_modifier(Modifier::BOLD);
    let is_rule = |line: &str| {
        let trimmed = line.trim();
        !trimmed.is_empty() && trimmed.chars().all(|c| c == '\u{2500}' || c == ' ')
    };
    text.iter()
        .enumerate()
        .map(|(index, line)| {
            let line = line.as_ref();
            let style = if is_rule(line) {
                rule
            } else if text.get(index + 1).is_some_and(|next| is_rule(next.as_ref())) {
                heading
            } else {
                body
            };
            Line::from(Span::styled(line.to_owned(), style))
        })
        .collect()
}

/// The diff help with its key tables stacked, for narrow terminals.
static NARROW_HELP_TEXT: LazyLock<Vec<String>> = LazyLock::new(|| stack_columns(HELP_TEXT, &HELP_COLUMNS));

/// The inspect help with its key tables stacked, for narrow terminals.
static NARROW_INSPECT_HELP_TEXT: LazyLock<Vec<String>> = LazyLock::new(|| stack_columns(INSPECT_HELP_TEXT, &INSPECT_HELP_COLUMNS));

/// The rows that list the source editor's keys, shown only when it is built in.
const EDITOR_HELP_ROWS: &[&str] = &[
    "  Source editor",
    "  ─────────────",
    "  v         Open the source at the selected entry",
    "  V         Open the source from the top",
    "  Enter     In the editor: back to the parsed view",
    "",
];

/// `text` with the source editor's rows inserted before the search section
/// when `built`; unchanged otherwise, so the help never lists keys that do
/// nothing.
fn with_editor_rows(mut text: Vec<String>, built: bool) -> Vec<String> {
    if built && let Some(at) = text.iter().position(|line| line.trim_start().starts_with("Search (Telescope")) {
        text.splice(at..at, EDITOR_HELP_ROWS.iter().map(|row| (*row).to_owned()));
    }
    text
}

/// Draw a centred help pop-up overlay on top of the current frame.
///
/// Takes `&mut App` so the scroll offset can be clamped to the real content
/// height: `G`/End sets `help_scroll` to `usize::MAX`, which is corrected here
/// once the visible window is known.
///
/// Below the width the side-by-side key tables need, the stacked layout is
/// drawn instead, so the right-hand table is never cut off.
pub fn draw_help(frame: &mut Frame, area: Rect, app: &mut App) {
    // A zero-sized area is an environmental condition (shrunken terminal), not a
    // programming error: drawing into it is a no-op.
    if area.width == 0 || area.height == 0 {
        return;
    }
    let inspect = app.mode == crate::state::AppMode::Inspect;
    let wide_text = if inspect { INSPECT_HELP_TEXT } else { HELP_TEXT };
    let narrow = area.width < desired_width(wide_text);
    // Styled per draw, not cached: the lines carry theme colours, and the theme can change.
    let text: Vec<String> = match (inspect, narrow) {
        (false, false) => HELP_TEXT.iter().map(|line| (*line).to_owned()).collect(),
        (true, false) => INSPECT_HELP_TEXT.iter().map(|line| (*line).to_owned()).collect(),
        (false, true) => NARROW_HELP_TEXT.clone(),
        (true, true) => NARROW_INSPECT_HELP_TEXT.clone(),
    };
    let text = with_editor_rows(text, cfg!(feature = "editor"));
    let (width, help_lines) = (desired_width(&text), style_help(&text));

    let popup = super::centred_rect(area, width, desired_height(help_lines.len()));

    let inner_height = popup.height.saturating_sub(2) as usize;
    let max_scroll = help_lines.len().saturating_sub(inner_height);
    app.help_scroll = app.help_scroll.min(max_scroll);

    let t = theme();
    let border_style = Style::default().fg(t.accent).add_modifier(Modifier::BOLD);
    let title = if max_scroll > 0 {
        super::title_with_hints("Keybindings", "j/k:scroll  Esc:close", border_style)
    } else {
        Line::styled(" Keybindings ", border_style)
    };
    let block = panel_block(border_style).title(title);

    let paragraph = Paragraph::new(help_lines).block(block).scroll((u16::try_from(app.help_scroll).unwrap_or(u16::MAX), 0));

    frame.render_widget(Clear, popup);
    frame.render_widget(paragraph, popup);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stacked_help_keeps_every_key_and_fits_a_narrow_terminal() {
        for (text, block) in [(HELP_TEXT, &HELP_COLUMNS), (INSPECT_HELP_TEXT, &INSPECT_HELP_COLUMNS)] {
            let stacked = stack_columns(text, block);
            assert!(desired_width(&stacked) <= 64, "the stacked help must fit 64 columns: {}", desired_width(&stacked));
            for key in ["Ctrl-p  Commands (or :)", "yy      Yank name", "Ctrl-C  Force quit", "Search Modes"] {
                assert!(stacked.iter().any(|line| line.contains(key)), "{key:?} must survive the re-flow");
            }
        }
        let stacked = stack_columns(HELP_TEXT, &HELP_COLUMNS);
        assert!(stacked.iter().any(|line| line.trim_start().starts_with("a   All")), "the Filters table is stacked");
    }

    /// Every direct key in the command table appears in the help of each mode
    /// that offers the command, so a new binding cannot be left out of `?`.
    #[test]
    fn help_lists_every_direct_key_of_the_command_table() {
        use crate::state::{AppMode, PaletteCommand};

        // Keys that the help writes as a range or pair rather than one row each.
        const COVERED_BY_GROUPING: &[&str] = &["1", "2", "3", "4", "5", "[", "]", "<", ">", "^o", "^i", "n", "N", "yy", "yo", "yn", "o"];
        for (mode, text) in [(AppMode::Diff, HELP_TEXT), (AppMode::Inspect, INSPECT_HELP_TEXT)] {
            let joined = text.join("\n");
            for index in 0..PaletteCommand::COUNT {
                let command = PaletteCommand::at(index);
                let key = command.hint();
                if key.is_empty() || (mode == AppMode::Inspect && !command.available_in_inspect()) || COVERED_BY_GROUPING.contains(&key) {
                    continue;
                }
                let listed = joined.lines().any(|line| {
                    let line = line.trim_start();
                    line.starts_with(&format!("{key} "))
                        || line.contains(&format!(" {key} "))
                        || line.contains(&format!("/ {key} "))
                        || line.contains(&format!(" {key}   "))
                });
                assert!(listed, "{mode:?} help does not list the key {key:?} ({})", command.label());
            }
        }
    }

    #[test]
    fn the_editor_rows_appear_only_when_the_editor_is_built() {
        let text: Vec<String> = HELP_TEXT.iter().map(|line| (*line).to_owned()).collect();
        let without = with_editor_rows(text.clone(), false);
        assert_eq!(without, text, "unchanged without the editor");
        let with = with_editor_rows(text, true);
        assert!(with.iter().any(|line| line.contains("Open the source at the selected entry")));
        let search = with.iter().position(|line| line.contains("Search (Telescope")).expect("the search section");
        let editor = with.iter().position(|line| line.contains("Source editor")).expect("the editor section");
        assert!(editor < search, "the editor section sits before search");
    }
}
