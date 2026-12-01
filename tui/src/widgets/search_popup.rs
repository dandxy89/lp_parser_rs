//! Telescope-style search pop-up overlay.
//!
//! Renders a centred floating pop-up with:
//! - Top bar: search input with mode indicator and match count
//! - Left pane: ranked results list with match highlighting and diff badges
//! - Right pane: detail preview of the currently highlighted result
//! - Bottom bar: hint line showing the mode prefixes

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, List, ListItem, ListState, Paragraph, ScrollbarState};

use crate::app::App;
use crate::search;
use crate::state::{SearchResult, Section};
use crate::theme::theme;
use crate::widgets::{detail, kind_prefix, kind_style, panel_block, selection_cursor, selection_style, sidebar, summary, zebra_style};

/// Section tag prefix for display in results list.
const fn section_tag(section: Section) -> &'static str {
    match section {
        Section::Summary => "[sum]",
        Section::Variables => "[var]",
        Section::Constraints => "[con]",
        Section::Objectives => "[obj]",
        Section::Numerics => "[num]",
    }
}

/// Draw the search pop-up overlay on top of the current frame.
pub fn draw_search_popup(frame: &mut Frame, area: Rect, app: &App) {
    // A zero-sized area is an environmental condition (shrunken terminal), not a
    // programming error: drawing into it is a no-op.
    if area.width == 0 || area.height == 0 {
        return;
    }
    let popup = centred_rect(area);

    // Clear the background behind the pop-up.
    frame.render_widget(Clear, popup);

    let (mode, _) = search::parse_query(app.search_popup.query.value());
    let mode_label = mode.label();
    let match_count = app.search_popup.results.len();

    let (v_chunks, h_chunks) = popup_layout(popup, app.search_popup.regex_error.is_some());

    // Top bar: search input
    draw_search_input(frame, v_chunks[0], &app.search_popup.query, mode_label, match_count);

    // Regex error line under the input, so an invalid pattern is not mistaken
    // for a query that matches nothing.
    if let Some(error) = &app.search_popup.regex_error {
        let t = theme();
        let error_line =
            Line::from(Span::styled(format!(" invalid regex: {error}"), Style::default().fg(t.removed).add_modifier(Modifier::BOLD)));
        frame.render_widget(Paragraph::new(error_line), v_chunks[1]);
    }

    // Fuzzy results carry no matched characters; the rows in view find theirs.
    let fuzzy_query =
        (mode == search::SearchMode::Fuzzy && !app.search_popup.query.value().is_empty()).then(|| app.search_popup.query.value());
    draw_results_list(
        frame,
        h_chunks[0],
        &app.search_popup.results,
        &app.search_name_buffer,
        app.mode.shows_diff_badges(),
        app.search_popup.selected,
        fuzzy_query,
    );
    draw_detail_preview(frame, h_chunks[1], app);

    // Bottom bar: hints
    draw_hints(frame, v_chunks[3]);
}

/// The pop-up's regions: `[input, regex error, main, hints]` stacked, and the
/// main area split into `[results list, detail preview]`.
fn popup_layout(popup: Rect, has_error: bool) -> (std::rc::Rc<[Rect]>, std::rc::Rc<[Rect]>) {
    // Top input (3 rows with border), optional regex error row, main content,
    // bottom hints (3 rows with border).
    let v_chunks = Layout::vertical([
        Constraint::Length(3),                    // search input bar
        Constraint::Length(u16::from(has_error)), // regex error line (collapsed when absent)
        Constraint::Min(1),                       // main content area
        Constraint::Length(3),                    // hint bar
    ])
    .split(popup);
    let h_chunks = Layout::horizontal([
        Constraint::Percentage(40), // results list
        Constraint::Percentage(60), // detail preview
    ])
    .split(v_chunks[2]);
    (v_chunks, h_chunks)
}

/// The rows of the results list inside its border, for mouse hit-testing.
pub fn result_rows(screen: Rect, has_error: bool) -> Rect {
    let (_, h_chunks) = popup_layout(centred_rect(screen), has_error);
    panel_block(Style::default()).inner(h_chunks[0])
}

/// Draw the search input bar at the top of the pop-up: an editable query on
/// the left (with the real terminal cursor) and the mode/match count on the right.
fn draw_search_input(frame: &mut Frame, area: Rect, query: &tui_input::Input, mode_label: &str, match_count: usize) {
    let t = theme();
    let block = panel_block(Style::default().fg(t.accent))
        .title(Span::styled(" Search ", Style::default().fg(t.accent).add_modifier(Modifier::BOLD)));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let right_text = format!("[{mode_label}] {match_count} matches");
    #[expect(clippy::cast_possible_truncation)] // label is a few dozen columns
    let right_len = (right_text.len() as u16).min(inner.width);
    let chunks = Layout::horizontal([Constraint::Min(0), Constraint::Length(right_len)]).split(inner);

    crate::widgets::draw_prompt_input(frame, chunks[0], query);
    frame.render_widget(Paragraph::new(Span::styled(right_text, Style::default().fg(t.muted))), chunks[1]);
}

/// Build styled `Line`s for `results`.
///
/// The popup calls this only for the rows in view, so the cost per frame is
/// the window height, not the result count. `show_badges` gates the
/// `[+]/[-]/[~]` diff prefix and its colour (mirroring the sidebar): diff mode
/// passes `true`; inspect mode passes `false` so results render as plain,
/// neutrally-coloured names with only the section tag.
///
/// `fuzzy_query` is the fuzzy query the results answer, if any: their matched
/// characters are not stored (a million results would cost a `Vec` each), so
/// the rows in view work them out here.
pub fn build_result_lines(results: &[SearchResult], names: &[String], show_badges: bool, fuzzy_query: Option<&str>) -> Vec<Line<'static>> {
    let t = theme();
    let config = frizbee::Config::default();
    let mut matcher = fuzzy_query.map(|query| frizbee::Matcher::new(query, &config));
    results
        .iter()
        .map(|r| {
            let tag = section_tag(r.section);
            let style = if show_badges { kind_style(r.kind) } else { crate::widgets::text() };

            debug_assert!(r.haystack_index < names.len(), "haystack_index {} out of bounds (len {})", r.haystack_index, names.len());
            let name = &names[r.haystack_index];
            let worked_out: Vec<usize>;
            let indices = match (&mut matcher, r.match_indices.is_empty()) {
                (Some(matcher), true) => {
                    // frizbee returns indices in reverse order; sort ascending for highlighting.
                    let mut found: Vec<usize> = matcher
                        .match_list_indices(std::slice::from_ref(name))
                        .into_iter()
                        .flat_map(|m| m.indices)
                        .map(|i| i as usize)
                        .collect();
                    found.sort_unstable();
                    worked_out = found;
                    &worked_out
                }
                _ => &r.match_indices,
            };
            let name_spans = build_highlighted_name_owned(name, indices, style);

            let mut spans = vec![Span::styled(format!("{tag} "), Style::default().fg(t.muted))];
            if show_badges {
                spans.push(Span::styled(format!("{} ", kind_prefix(r.kind)), style));
            }
            spans.extend(name_spans);

            Line::from(spans)
        })
        .collect()
}

/// Draw the ranked results list on the left side.
///
/// Only the rows in view are styled and handed to the `List`: the window is the
/// one a fresh `ListState` would scroll to (the selection on the last row once
/// it is past the first screenful).
fn draw_results_list(
    frame: &mut Frame,
    area: Rect,
    results: &[SearchResult],
    names: &[String],
    show_badges: bool,
    selected: usize,
    fuzzy_query: Option<&str>,
) {
    let t = theme();
    let result_count = results.len();
    let visible = area.height.saturating_sub(2) as usize;
    let offset = selected.saturating_sub(visible.saturating_sub(1)).min(result_count);
    let window = build_result_lines(&results[offset..(offset + visible).min(result_count)], names, show_badges, fuzzy_query);
    let items: Vec<ListItem> = window.into_iter().enumerate().map(|(i, line)| ListItem::new(line).style(zebra_style(offset + i))).collect();

    let block = panel_block(Style::default().fg(t.border)).title(" Results ");

    let mut state = ListState::default();
    if result_count > 0 {
        debug_assert!(selected >= offset, "the window starts at or above the selection");
        state.select(Some(selected - offset));
    }

    let list = List::new(items).block(block).highlight_style(selection_style(true)).highlight_symbol(selection_cursor());

    frame.render_stateful_widget(list, area, &mut state);

    // Scrollbar for long result lists.
    if result_count > area.height.saturating_sub(2) as usize {
        let mut scrollbar_state = ScrollbarState::new(result_count).position(selected);
        crate::widgets::render_panel_scrollbar(frame, area, &mut scrollbar_state);
    }
}

/// Build owned spans for a name with fuzzy match positions highlighted.
///
/// Returns `Span<'static>` with owned strings, suitable for caching across frames.
///
/// `match_indices` are the byte positions frizbee reports, one per matched
/// *byte*: a multi-byte character (e.g. the `é` in an MPS name like `café`)
/// yields several. Names are walked by `char`, highlighting each character any
/// of whose bytes matched, so no slice ever splits a character. Indices past
/// the end of the name are ignored.
fn build_highlighted_name_owned(name: &str, match_indices: &[usize], base_style: Style) -> Vec<Span<'static>> {
    debug_assert!(match_indices.is_sorted(), "match indices must be ascending: {match_indices:?}");
    if match_indices.is_empty() {
        return vec![Span::styled(name.to_owned(), base_style)];
    }

    let highlight_style = base_style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut run = String::new();
    let mut run_highlighted = false;
    let mut pending = match_indices.iter().copied().peekable();

    for (start, character) in name.char_indices() {
        while pending.next_if(|&idx| idx < start).is_some() {}
        let highlighted = pending.peek().is_some_and(|&idx| idx < start + character.len_utf8());
        if highlighted != run_highlighted && !run.is_empty() {
            let style = if run_highlighted { highlight_style } else { base_style };
            spans.push(Span::styled(std::mem::take(&mut run), style));
        }
        run_highlighted = highlighted;
        run.push(character);
    }
    if !run.is_empty() {
        let style = if run_highlighted { highlight_style } else { base_style };
        spans.push(Span::styled(run, style));
    }

    spans
}

/// What to say when a query finds nothing. In diff mode only changed entries
/// are searched, so "No results" would read as "that entry does not exist".
fn no_results_message(app: &App) -> String {
    if app.mode != crate::state::AppMode::Diff || app.search_popup.query.value().is_empty() {
        return "No results".to_owned();
    }
    let unchanged =
        app.report.variables.counts.unchanged + app.report.constraints.counts.unchanged + app.report.objectives.counts.unchanged;
    match unchanged {
        0 => "No results".to_owned(),
        1 => "No changed entry matches; 1 unchanged entry is not listed".to_owned(),
        n => format!("No changed entry matches; {n} unchanged entries are not listed"),
    }
}

/// Draw the detail preview on the right side of the pop-up.
fn draw_detail_preview(frame: &mut Frame, area: Rect, app: &App) {
    detail::without_raw_hint(|| draw_detail_preview_inner(frame, area, app));
}

fn draw_detail_preview_inner(frame: &mut Frame, area: Rect, app: &App) {
    let t = theme();
    let border_style = Style::default().fg(t.muted);

    if app.search_popup.results.is_empty() {
        sidebar::draw_empty_detail(frame, area, &no_results_message(app), border_style);
        return;
    }

    let selected = app.search_popup.selected.min(app.search_popup.results.len().saturating_sub(1));
    let result = &app.search_popup.results[selected];
    let scroll = usize::from(app.search_popup.scroll);
    // Inspect mode previews through the neutral single-model renderers so no
    // diff badge or added/removed colouring leaks into the pop-up.
    let inspect = app.mode == crate::state::AppMode::Inspect;

    match result.section {
        Section::Variables => {
            if let Some(entry) = app.report.variables.entries.get(result.entry_index) {
                if inspect {
                    let usage = app.variable_usage.as_ref().map(|usage| usage.of(&app.report, &entry.name));
                    detail::render_inspect_variable(frame, area, entry, usage.as_ref(), border_style, scroll);
                } else {
                    detail::render_variable_detail(frame, area, entry, border_style, scroll);
                }
            } else {
                sidebar::draw_empty_detail(frame, area, "Entry not found", border_style);
            }
        }
        Section::Constraints => {
            if let Some(entry) = app.report.constraints.entries.get(result.entry_index) {
                if inspect {
                    detail::render_inspect_constraint(frame, area, entry, border_style, scroll, &app.report.interner);
                } else {
                    detail::render_constraint_detail(frame, area, entry, border_style, scroll, None, &app.report.interner);
                }
            } else {
                sidebar::draw_empty_detail(frame, area, "Entry not found", border_style);
            }
        }
        Section::Objectives => {
            if let Some(entry) = app.report.objectives.entries.get(result.entry_index) {
                if inspect {
                    detail::render_inspect_objective(frame, area, entry, border_style, scroll, &app.report.interner);
                } else {
                    detail::render_objective_detail(frame, area, entry, border_style, scroll, None, &app.report.interner);
                }
            } else {
                sidebar::draw_empty_detail(frame, area, "Entry not found", border_style);
            }
        }
        Section::Summary => {
            // Summary entries don't appear in search results, but handle gracefully.
            let block = panel_block(border_style).title(" Summary ");
            let inner = block.inner(area);
            frame.render_widget(block, area);
            summary::draw_summary(frame, inner, &app.summary_lines, scroll);
        }
        Section::Numerics => {
            // Like Summary, Numerics entries never appear in search results.
            let block = panel_block(border_style).title(" Numerics ");
            let inner = block.inner(area);
            frame.render_widget(block, area);
            summary::draw_summary(frame, inner, &app.numerics_lines, scroll);
        }
    }
}

/// Draw the hint bar at the bottom of the pop-up.
fn draw_hints(frame: &mut Frame, area: Rect) {
    let t = theme();
    // The mode prefixes are typed, not pressed, but render the same way — and
    // `r:regex` spells the very prefix to type.
    let mut spans = vec![Span::raw(" ")];
    // Only the prefixes: moving, selecting and cancelling are in the status
    // bar underneath, and a second copy clipped on a narrower pop-up.
    spans.extend(crate::widgets::key_hint_spans(&["r:regex", "s:substring", "c:content", "(none):fuzzy"]));
    let hints = Line::from(spans);

    let block = panel_block(Style::default().fg(t.muted));

    let paragraph = Paragraph::new(hints).block(block);
    frame.render_widget(paragraph, area);
}

/// Compute a centred rectangle at ~80% of terminal size, clamped.
fn centred_rect(area: Rect) -> Rect {
    let width = ((area.width * 4) / 5).max(40).min(area.width);
    let height = ((area.height * 4) / 5).max(15).min(area.height);

    super::centred_rect(area, width, height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff_model::DiffKind;

    /// The windowed list must draw exactly what a `List` of every cached line
    /// would, wherever the selection sits.
    #[test]
    fn the_windowed_results_list_matches_the_full_list() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let names: Vec<String> = (0..100).map(|i| format!("result{i}")).collect();
        let results: Vec<SearchResult> = (0..100).map(|i| result(i, DiffKind::Added)).collect();
        let lines = build_result_lines(&results, &names, true, None);
        let area = Rect::new(0, 0, 30, 12);
        let draw = |f: &dyn Fn(&mut Frame)| {
            let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).expect("test terminal must build");
            terminal.draw(|frame| f(frame)).expect("draw must succeed");
            terminal.backend().buffer().clone()
        };
        for selected in [0, 1, 9, 10, 11, 57, 99] {
            let windowed = draw(&|frame| draw_results_list(frame, area, &results, &names, true, selected, None));
            let full = draw(&|frame| {
                let items: Vec<ListItem> =
                    lines.iter().enumerate().map(|(i, line)| ListItem::new(line.clone()).style(zebra_style(i))).collect();
                let block = panel_block(Style::default().fg(theme().border)).title(" Results ");
                let mut state = ListState::default();
                state.select(Some(selected));
                let list = List::new(items).block(block).highlight_style(selection_style(true)).highlight_symbol(selection_cursor());
                frame.render_stateful_widget(list, area, &mut state);
                let mut scrollbar_state = ScrollbarState::new(lines.len()).position(selected);
                crate::widgets::render_panel_scrollbar(frame, area, &mut scrollbar_state);
            });
            assert_eq!(windowed, full, "results list differs with row {selected} selected");
        }
    }

    fn result(name_index: usize, kind: DiffKind) -> SearchResult {
        SearchResult { section: Section::Variables, entry_index: 0, match_indices: Vec::new(), haystack_index: name_index, kind }
    }

    /// Concatenate a rendered line's span contents into one string.
    fn line_text(line: &Line<'_>) -> String {
        line.spans.iter().map(|span| span.content.as_ref()).collect()
    }

    /// The highlighted spans' text, in order.
    fn highlighted(spans: &[Span<'_>]) -> Vec<String> {
        spans.iter().filter(|span| span.style.add_modifier.contains(Modifier::BOLD)).map(|span| span.content.to_string()).collect()
    }

    #[test]
    fn test_non_ascii_names_highlight_by_character_without_panicking() {
        // Regression: each matched byte was sliced as a one-byte range, so a
        // match on a multi-byte character sliced through it and panicked.
        let names = ["café".to_owned(), "é_x".to_owned()];
        let config = frizbee::Config::default();
        let matches = frizbee::Matcher::new("é", &config).match_list_indices(&names);
        assert_eq!(matches.len(), 2, "both names contain the needle");
        for matched in matches {
            let name = &names[matched.index as usize];
            let mut indices: Vec<usize> = matched.indices.into_iter().map(|i| i as usize).collect();
            indices.sort_unstable();
            let spans = build_highlighted_name_owned(name, &indices, Style::default());
            let text: String = spans.iter().map(|span| span.content.as_ref()).collect();
            assert_eq!(&text, name, "highlighting must not drop or split characters");
            assert_eq!(highlighted(&spans), ["é"], "the matched character is highlighted in {name:?}");
        }
    }

    #[test]
    fn rows_in_view_work_out_their_own_fuzzy_highlights() {
        let names = vec!["cap_plant".to_owned()];
        let lines = build_result_lines(&[result(0, DiffKind::Added)], &names, true, Some("pl"));
        let marked: Vec<String> = lines[0]
            .spans
            .iter()
            .filter(|span| span.style.add_modifier.contains(Modifier::UNDERLINED))
            .map(|span| span.content.to_string())
            .collect();
        assert_eq!(marked, ["pl"], "the matched characters are underlined: {lines:?}");
    }

    #[test]
    fn test_out_of_range_match_indices_are_ignored() {
        let spans = build_highlighted_name_owned("ab", &[1, 5], Style::default());
        assert_eq!(highlighted(&spans), ["b"]);
    }

    #[test]
    fn test_diff_mode_result_lines_carry_kind_badges() {
        let names = vec!["x1".to_owned()];
        let lines = build_result_lines(&[result(0, DiffKind::Added)], &names, true, None);
        assert_eq!(lines.len(), 1);
        let text = line_text(&lines[0]);
        assert!(text.contains("[+]"), "diff mode must show the kind badge, got {text:?}");
        assert!(text.contains("x1"), "entry name must be present, got {text:?}");
    }

    #[test]
    fn test_inspect_mode_result_lines_have_no_badges() {
        let names = vec!["x1".to_owned()];
        // Inspect entries are internally Added (diffed against an empty base);
        // the rendered line must still be badge-free.
        let lines = build_result_lines(&[result(0, DiffKind::Added)], &names, false, None);
        assert_eq!(lines.len(), 1);
        let text = line_text(&lines[0]);
        assert!(!text.contains("[+]"), "inspect mode must not show a diff badge, got {text:?}");
        assert!(text.contains("[var]"), "section tag remains, got {text:?}");
        assert!(text.contains("x1"), "entry name must be present, got {text:?}");
        // The name spans use the neutral text style, not the Added colour.
        let t = theme();
        let name_span = lines[0].spans.iter().find(|span| span.content.as_ref() == "x1").expect("name span present");
        assert_eq!(name_span.style.fg, Some(t.text), "name must be neutrally coloured in inspect mode");
    }
}
