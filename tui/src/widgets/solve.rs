//! Solver overlay widgets — file picker, progress, results, and error display.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use crate::app::{App, CachedDiffRow, SolveRenderCache};
use crate::solver::{
    DiffCounts, SolveDiffResult, SolveResult, VarDiffRow, rank_by_magnitude, rank_constraints_by_shadow_delta,
    rank_variables_by_reduced_cost_delta, status_is_infeasible,
};
use crate::state::{DiagnosisState, SolveState, SolveTab, SolveViewState};
use crate::theme::theme;
use crate::widgets::{panel_block, rule_str, spinner_frame, truncate_with_ellipsis, zebra_style};

/// Name column width for a table: the space left after `fixed` columns,
/// clamped so very narrow or very wide terminals stay readable.
fn name_column_width(inner_width: u16, fixed: usize) -> usize {
    (inner_width as usize).saturating_sub(fixed).clamp(12, 48)
}

/// Draw the solver overlay on top of the current frame, based on the current solve state.
///
/// Takes `app` mutably to write back the results view's scroll offset,
/// clamped to the content, so scrolling past the end does not leave a dead
/// zone that `k` has to climb back out of.
pub fn draw_solve_overlay(frame: &mut Frame, area: Rect, app: &mut App) {
    // A zero-sized area is an environmental condition (shrunken terminal), not a
    // programming error: drawing into it is a no-op.
    if area.width == 0 || area.height == 0 {
        return;
    }
    match &app.solver.state {
        SolveState::Idle => {}
        SolveState::Picking => draw_picker(frame, area, app),
        SolveState::Running { file, started } => draw_running(frame, area, file, started.elapsed(), app.solver.confirm_quit),
        SolveState::RunningBoth { file1, file2, result1, result2, started } => {
            let sides = [(file1.as_str(), result1.is_some()), (file2.as_str(), result2.is_some())];
            draw_running_both(frame, area, sides, started.elapsed(), app.solver.confirm_quit);
        }
        SolveState::Done(result) => {
            app.layout.solve_tabs = (area.y.saturating_add(1), tab_bounds(area.x.saturating_add(1)));
            let scroll = draw_done(frame, area, result, &app.solver.view, &app.solver.render_cache, &app.solver.diagnosis);
            let tab = app.solver.view.tab.index();
            app.solver.view.scroll[tab] = scroll;
        }
        SolveState::DoneBoth(diff) => {
            app.layout.solve_tabs = (area.y.saturating_add(1), tab_bounds(area.x.saturating_add(1)));
            let scroll = draw_done_both(frame, area, diff, &app.solver.view, &app.solver.render_cache, &app.solver.diagnosis);
            let tab = app.solver.view.tab.index();
            app.solver.view.scroll[tab] = scroll;
        }
        SolveState::Failed(error) => draw_failed(frame, area, error),
    }
}

fn draw_picker(frame: &mut Frame, area: Rect, app: &App) {
    let t = theme();
    let popup = super::centred_rect(area, 60, 10);
    let lines = vec![
        Line::from(""),
        Line::from(Span::styled("  Choose a file to solve:", Style::default().fg(t.text).add_modifier(Modifier::BOLD))),
        Line::from(""),
        Line::from(vec![
            Span::styled("  [1] ", Style::default().fg(t.accent).add_modifier(Modifier::BOLD)),
            Span::styled(app.file1_path.display().to_string(), Style::default().fg(t.text)),
        ]),
        Line::from(vec![
            Span::styled("  [2] ", Style::default().fg(t.accent).add_modifier(Modifier::BOLD)),
            Span::styled(app.file2_path.display().to_string(), Style::default().fg(t.text)),
        ]),
        Line::from(vec![
            Span::styled("  [3] ", Style::default().fg(t.secondary_accent).add_modifier(Modifier::BOLD)),
            Span::styled("Both (diff)", Style::default().fg(t.text)),
        ]),
        Line::from(""),
    ];

    let block = panel_block(Style::default().fg(t.accent).add_modifier(Modifier::BOLD))
        .title(Span::styled(" Solve LP ", Style::default().fg(t.accent).add_modifier(Modifier::BOLD)));

    let paragraph = Paragraph::new(lines).block(block);
    frame.render_widget(Clear, popup);
    frame.render_widget(paragraph, popup);
}

/// A solve label for the running pop-up: a file path is shortened to its
/// file name (keeping a `baseline: ` style prefix), since the full path is
/// already in the tab bar's world and only crowds the pop-up. Labels that
/// describe an edit rather than name a file are left alone.
fn short_label(label: &str) -> String {
    let is_model_path = |path: &str| {
        let extension = std::path::Path::new(path).extension().and_then(std::ffi::OsStr::to_str).unwrap_or("");
        ["lp", "mps", "gz", "bz2", "xz"].iter().any(|known| extension.eq_ignore_ascii_case(known))
    };
    match label.split_once(": ") {
        Some((prefix, path)) if is_model_path(path) => format!("{prefix}: {}", super::short_filename(path)),
        None if is_model_path(label) => super::short_filename(label),
        _ => label.to_owned(),
    }
}

/// The last line of a running pop-up: how to cancel, or — after `q` — the
/// quit confirmation.
fn running_footer(confirm_quit: bool) -> Line<'static> {
    let t = theme();
    if confirm_quit {
        Line::from(vec![
            Span::styled("  Solve running \u{2014} quit? ", Style::default().fg(t.modified).add_modifier(Modifier::BOLD)),
            Span::styled("y", Style::default().fg(t.accent).add_modifier(Modifier::BOLD)),
            Span::styled("/", Style::default().fg(t.muted)),
            Span::styled("n", Style::default().fg(t.accent).add_modifier(Modifier::BOLD)),
        ])
    } else {
        let mut spans = vec![Span::raw("  ")];
        spans.extend(super::key_hint_spans(&["Esc:cancel", "q:quit"]));
        Line::from(spans)
    }
}

fn draw_running(frame: &mut Frame, area: Rect, file: &str, elapsed: std::time::Duration, confirm_quit: bool) {
    let t = theme();
    let popup = super::centred_rect(area, 50, 6);
    let lines = vec![
        Line::from(""),
        Line::from(vec![
            Span::styled(format!("  {} Solving ", spinner_frame(elapsed)), Style::default().fg(t.modified).add_modifier(Modifier::BOLD)),
            Span::styled(short_label(file), Style::default().fg(t.text)),
            Span::styled(format!(" ({}s)", elapsed.as_secs()), Style::default().fg(t.modified)),
        ]),
        Line::from(""),
        running_footer(confirm_quit),
    ];

    let block = panel_block(Style::default().fg(t.modified).add_modifier(Modifier::BOLD))
        .title(Span::styled(" Solver ", Style::default().fg(t.modified).add_modifier(Modifier::BOLD)));

    let paragraph = Paragraph::new(lines).block(block);
    frame.render_widget(Clear, popup);
    frame.render_widget(paragraph, popup);
}

/// Draw a single solve's results, returning the scroll offset actually used:
/// the requested one, clamped so the last line can still reach the bottom.
fn draw_done(
    frame: &mut Frame,
    area: Rect,
    result: &SolveResult,
    view: &SolveViewState,
    cache: &SolveRenderCache,
    diagnosis: &DiagnosisState,
) -> usize {
    let t = theme();
    // Full screen bar the bottom row, so the status bar stays visible.
    let popup = Rect { height: area.height.saturating_sub(1), ..area };

    let active = view.tab;
    let scroll = view.scroll[active.index()];

    // Dynamic lines rebuilt each frame. Kept in owned locals so the reference
    // list below can borrow them alongside the cached tab lines.
    let tab_bar = build_tab_bar(active);
    let blank = Line::from("");

    // The cache is always populated before the state becomes `Done`, so the
    // cached tab lines are the only source of content.
    let SolveRenderCache::Single(tabs) = cache else {
        debug_assert!(false, "render cache must be Single when solve state is Done");
        return scroll;
    };
    let cached: &[Line<'static>] = &tabs[active.index()];

    // The diagnosis block changes while the background solve runs, so it is
    // appended dynamically rather than baked into the render cache.
    let mut diag: Vec<Line<'static>> = Vec::new();
    if active == SolveTab::Summary && status_is_infeasible(&result.status) {
        append_diagnosis_block(&mut diag, diagnosis);
    }

    // Assemble the render order as references — cached line content is never cloned.
    let mut lines: Vec<&Line> = Vec::with_capacity(cached.len() + diag.len() + 4);
    lines.push(&tab_bar);
    lines.push(&blank);
    lines.extend(cached.iter());
    lines.extend(diag.iter());

    let block = panel_block(Style::default().fg(t.added).add_modifier(Modifier::BOLD))
        .title(Span::styled(" Solve Results ", Style::default().fg(t.added).add_modifier(Modifier::BOLD)));
    let inner = block.inner(popup);
    frame.render_widget(Clear, popup);
    frame.render_widget(block, popup);
    let scroll = clamp_scroll(scroll, lines.len(), inner.height);

    // Windowed render honouring vertical scroll (same idiom as `draw_summary`),
    // clipping long lines to width like the previous unwrapped `Paragraph`.
    let buf = frame.buffer_mut();
    for (i, line) in lines.iter().skip(scroll).take(inner.height as usize).enumerate() {
        #[expect(clippy::cast_possible_truncation)] // i < inner.height (u16)
        let y = inner.y + i as u16;
        buf.set_line(inner.x, y, line, inner.width);
    }
    scroll
}

/// Per-tab `(start_x, end_x)` columns of [`build_tab_bar`] when the results
/// panel's inner area starts at `inner_x`, for mouse hit-testing.
pub fn tab_bounds(inner_x: u16) -> [(u16, u16); 5] {
    let mut bounds = [(0, 0); 5];
    // A leading space, then `1 Summary`, ` │ `, ...
    let mut x = inner_x.saturating_add(1);
    for (i, tab) in SolveTab::ALL.iter().enumerate() {
        #[expect(clippy::cast_possible_truncation)] // labels are a few characters
        let width = (2 + tab.label().chars().count()) as u16;
        bounds[i] = (x, x.saturating_add(width));
        x = x.saturating_add(width + 3);
    }
    bounds
}

/// Build the tab bar line with the active tab highlighted.
fn build_tab_bar(active: SolveTab) -> Line<'static> {
    let t = theme();
    let mut spans = vec![Span::raw(" ")];
    // The same look as the main tab bar: a digit, the name, a divider.
    for (i, tab) in SolveTab::ALL.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" \u{2502} ", Style::default().fg(t.border)));
        }
        if *tab == active {
            let style = Style::default().fg(t.accent).add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
            spans.push(Span::styled(format!("{} ", i + 1), style));
            spans.push(Span::styled(tab.label(), style));
        } else {
            spans.push(Span::styled(format!("{} ", i + 1), Style::default().fg(t.muted)));
            spans.push(Span::styled(tab.label(), Style::default().fg(t.muted)));
        }
    }
    Line::from(spans)
}

fn build_summary_tab(lines: &mut Vec<Line<'static>>, result: &SolveResult) {
    let t = theme();
    lines.push(Line::from(vec![
        Span::styled("  Status:    ", Style::default().fg(t.muted)),
        Span::styled(result.status.clone(), status_style(&result.status)),
    ]));

    if let Some(obj) = result.objective_value {
        lines.push(Line::from(vec![
            Span::styled("  Objective: ", Style::default().fg(t.muted)),
            Span::styled(format!("{obj}"), Style::default().fg(t.text).add_modifier(Modifier::BOLD)),
        ]));
    }

    if result.skipped_sos > 0 {
        lines.push(Line::from(vec![
            Span::styled("  Warning:   ", Style::default().fg(t.modified).add_modifier(Modifier::BOLD)),
            Span::styled(
                format!(
                    "{} skipped \u{2014} solution may not satisfy them",
                    crate::format::plural(result.skipped_sos, "SOS constraint", "SOS constraints")
                ),
                Style::default().fg(t.modified),
            ),
        ]));
    }

    if !result.variables.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::styled("  Variables:    ", Style::default().fg(t.muted)),
            Span::styled(format!("{}", result.variables.len()), Style::default().fg(t.text)),
        ]));
    }

    if !result.shadow_prices.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("  Constraints:  ", Style::default().fg(t.muted)),
            Span::styled(format!("{}", result.shadow_prices.len()), Style::default().fg(t.text)),
        ]));
    }

    // Timing breakdown.
    let total = result.build_time + result.solve_time + result.extract_time;
    crate::widgets::push_heading(lines, "Timings", "");
    lines.push(Line::from(vec![
        Span::styled("  Build:         ", Style::default().fg(t.muted)),
        Span::styled(crate::format::fmt_duration(result.build_time), Style::default().fg(t.accent)),
    ]));
    lines.push(Line::from(vec![
        Span::styled("  Solve:         ", Style::default().fg(t.muted)),
        Span::styled(crate::format::fmt_duration(result.solve_time), Style::default().fg(t.accent)),
    ]));
    lines.push(Line::from(vec![
        Span::styled("  Extract:       ", Style::default().fg(t.muted)),
        Span::styled(crate::format::fmt_duration(result.extract_time), Style::default().fg(t.accent)),
    ]));
    lines.push(Line::from(vec![
        Span::styled("  Total:         ", Style::default().fg(t.muted)),
        Span::styled(crate::format::fmt_duration(total), Style::default().fg(t.text).add_modifier(Modifier::BOLD)),
    ]));
}

fn build_variables_tab(lines: &mut Vec<Line<'static>>, result: &SolveResult, name_w: usize) {
    let t = theme();
    if result.variables.is_empty() {
        lines.push(Line::from(Span::styled("  No variable values available.", Style::default().fg(t.muted))));
        return;
    }

    lines.push(Line::from(Span::styled(
        format!("  Variables ({})", result.variables.len()),
        Style::default().fg(t.muted).add_modifier(Modifier::BOLD),
    )));

    // Header
    lines.push(Line::from(vec![
        Span::styled(format!("  {:<name_w$}", "Name"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>12}", "Value"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>14}", "Reduced Cost"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
    ]));
    lines.push(Line::from(Span::styled(format!("  {}", rule_str(name_w + 26)), Style::default().fg(t.muted))));

    let has_reduced_costs = !result.reduced_costs.is_empty();
    for (i, (name, val)) in result.variables.iter().enumerate() {
        let val_style = if val.abs() < 1e-10 { Style::default().fg(t.muted) } else { Style::default().fg(t.text) };
        let mut spans = vec![
            Span::styled(format!("  {:<name_w$}", truncate_with_ellipsis(name, name_w)), Style::default().fg(t.text)),
            Span::styled(format!("{val:>12.6}"), val_style),
        ];
        if has_reduced_costs {
            let reduced_cost = result.reduced_costs.get(i).map_or(0.0, |(_, v)| *v);
            let reduced_cost_style =
                if reduced_cost.abs() < 1e-10 { Style::default().fg(t.muted) } else { Style::default().fg(t.modified) };
            spans.push(Span::styled(format!("{reduced_cost:>14.6}"), reduced_cost_style));
        }
        lines.push(Line::from(spans).style(zebra_style(i)));
    }
}

fn build_constraints_tab(lines: &mut Vec<Line<'static>>, result: &SolveResult, name_w: usize) {
    let t = theme();
    if result.shadow_prices.is_empty() && result.row_values.is_empty() {
        lines.push(Line::from(Span::styled("  No constraint data available.", Style::default().fg(t.muted))));
        return;
    }

    lines.push(Line::from(Span::styled(
        format!("  Constraints ({})", result.shadow_prices.len()),
        Style::default().fg(t.muted).add_modifier(Modifier::BOLD),
    )));

    // Header
    lines.push(Line::from(vec![
        Span::styled(format!("  {:<name_w$}", "Name"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>12}", "Activity"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>14}", "Shadow Price"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
    ]));
    lines.push(Line::from(Span::styled(format!("  {}", rule_str(name_w + 26)), Style::default().fg(t.muted))));

    for (i, (name, shadow_price)) in result.shadow_prices.iter().enumerate() {
        let row_value = result.row_values.get(i).map_or(0.0, |(_, v)| *v);
        let row_value_style = if row_value.abs() < 1e-10 { Style::default().fg(t.muted) } else { Style::default().fg(t.text) };
        let shadow_price_style = if shadow_price.abs() < 1e-10 { Style::default().fg(t.muted) } else { Style::default().fg(t.modified) };
        lines.push(
            Line::from(vec![
                Span::styled(format!("  {:<name_w$}", truncate_with_ellipsis(name, name_w)), Style::default().fg(t.text)),
                Span::styled(format!("{row_value:>12.6}"), row_value_style),
                Span::styled(format!("{shadow_price:>14.6}"), shadow_price_style),
            ])
            .style(zebra_style(i)),
        );
    }
}

fn build_log_tab(lines: &mut Vec<Line<'static>>, result: &SolveResult) {
    const MAX_LOG_LINES: usize = 200;

    let t = theme();
    if result.solver_log.is_empty() {
        lines.push(Line::from(Span::styled("  No solver log available.", Style::default().fg(t.muted))));
        return;
    }

    lines.push(crate::widgets::heading_line("Solver log"));

    // Count total lines first, then skip/take to avoid collecting into a Vec.
    let total_lines = result.solver_log.lines().count();
    let skip = total_lines.saturating_sub(MAX_LOG_LINES);

    if total_lines > MAX_LOG_LINES {
        lines.push(Line::from(Span::styled(
            format!("  ... ({} lines truncated)", total_lines - MAX_LOG_LINES),
            Style::default().fg(t.modified),
        )));
    }

    for log_line in result.solver_log.lines().skip(skip) {
        lines.push(Line::from(Span::styled(format!("  {log_line}"), Style::default().fg(t.muted))));
    }
}

/// Maximum rows shown per ranked table in the Duals tab.
const MAX_DUAL_ROWS: usize = 100;

/// Maximum violated constraints shown in the infeasibility diagnosis block.
const MAX_VIOLATION_ROWS: usize = 15;

/// Build the single-solve Duals tab: constraints ranked by `|shadow price|`
/// (which constraints bind hardest) and variables ranked by `|reduced cost|`
/// (which variables are most expensive to force into the basis).
fn build_duals_tab(lines: &mut Vec<Line<'static>>, result: &SolveResult, name_w: usize) {
    let t = theme();
    if result.shadow_prices.is_empty() && result.reduced_costs.is_empty() {
        lines.push(Line::from(Span::styled("  No dual values available.", Style::default().fg(t.muted))));
        return;
    }

    let value_w = 14;

    // Constraints ranked by |shadow price|.
    lines.push(Line::from(Span::styled("  Constraints by |shadow price|", Style::default().fg(t.muted).add_modifier(Modifier::BOLD))));
    lines.push(Line::from(vec![
        Span::styled(format!("  {:<name_w$}", "Name"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>value_w$}", "Shadow Price"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
    ]));
    lines.push(Line::from(Span::styled(format!("  {}", rule_str(name_w + value_w)), Style::default().fg(t.muted))));
    append_magnitude_ranked_rows(lines, &result.shadow_prices, name_w, value_w);

    lines.push(Line::from(""));

    // Variables ranked by |reduced cost|.
    lines.push(Line::from(Span::styled("  Variables by |reduced cost|", Style::default().fg(t.muted).add_modifier(Modifier::BOLD))));
    lines.push(Line::from(vec![
        Span::styled(format!("  {:<name_w$}", "Name"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>value_w$}", "Reduced Cost"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
    ]));
    lines.push(Line::from(Span::styled(format!("  {}", rule_str(name_w + value_w)), Style::default().fg(t.muted))));
    append_magnitude_ranked_rows(lines, &result.reduced_costs, name_w, value_w);
}

/// Append `(name, value)` rows ranked by descending magnitude, capped at [`MAX_DUAL_ROWS`].
fn append_magnitude_ranked_rows(lines: &mut Vec<Line<'static>>, values: &[(String, f64)], name_w: usize, value_w: usize) {
    let t = theme();
    if values.is_empty() {
        lines.push(Line::from(Span::styled("  (none)", Style::default().fg(t.muted))));
        return;
    }
    let ranked = rank_by_magnitude(values);
    for (rank, &i) in ranked.iter().take(MAX_DUAL_ROWS).enumerate() {
        let (name, value) = &values[i];
        let value_style = if value.abs() < 1e-10 { Style::default().fg(t.muted) } else { Style::default().fg(t.modified) };
        lines.push(
            Line::from(vec![
                Span::styled(format!("  {:<name_w$}", truncate_with_ellipsis(name, name_w)), Style::default().fg(t.text)),
                Span::styled(format!("{value:>value_w$.6}"), value_style),
            ])
            .style(zebra_style(rank)),
        );
    }
    if ranked.len() > MAX_DUAL_ROWS {
        lines.push(Line::from(Span::styled(format!("  ... ({} more)", ranked.len() - MAX_DUAL_ROWS), Style::default().fg(t.modified))));
    }
}

/// Build the comparison Duals tab: constraints ranked by `|Δ shadow price|`
/// and variables ranked by `|Δ reduced cost|`. Rows missing a dual value on
/// both sides are excluded; one-sided rows rank by the present magnitude.
fn build_diff_duals_tab(lines: &mut Vec<Line<'static>>, diff: &SolveDiffResult, name_w: usize) {
    let t = theme();
    let value_w = 14;

    // Constraints ranked by |Δ shadow price|.
    lines.push(Line::from(Span::styled(
        "  Constraints by |\u{0394} shadow price|",
        Style::default().fg(t.muted).add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(vec![
        Span::styled(format!("  {:<name_w$}", "Name"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>value_w$}", "Shadow 1"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>value_w$}", "Shadow 2"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>value_w$}", "\u{0394}"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
    ]));
    lines.push(Line::from(Span::styled(format!("  {}", rule_str(name_w + value_w * 3)), Style::default().fg(t.muted))));

    let ranked_constraints = rank_constraints_by_shadow_delta(&diff.constraint_diff);
    if ranked_constraints.is_empty() {
        lines.push(Line::from(Span::styled("  (no shadow prices on either side)", Style::default().fg(t.muted))));
    }
    for &i in ranked_constraints.iter().take(MAX_DUAL_ROWS) {
        let row = &diff.constraint_diff[i];
        let name = row.name(&diff.result1, &diff.result2);
        lines.push(format_dual_pair_line(name, row.shadow_price1, row.shadow_price2, name_w, value_w));
    }
    if ranked_constraints.len() > MAX_DUAL_ROWS {
        lines.push(Line::from(Span::styled(
            format!("  ... ({} more)", ranked_constraints.len() - MAX_DUAL_ROWS),
            Style::default().fg(t.modified),
        )));
    }

    lines.push(Line::from(""));

    // Variables ranked by |Δ reduced cost|.
    lines.push(Line::from(Span::styled(
        "  Variables by |\u{0394} reduced cost|",
        Style::default().fg(t.muted).add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(vec![
        Span::styled(format!("  {:<name_w$}", "Name"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>value_w$}", "RC 1"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>value_w$}", "RC 2"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>value_w$}", "\u{0394}"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
    ]));
    lines.push(Line::from(Span::styled(format!("  {}", rule_str(name_w + value_w * 3)), Style::default().fg(t.muted))));

    let ranked_variables = rank_variables_by_reduced_cost_delta(&diff.variable_diff);
    if ranked_variables.is_empty() {
        lines.push(Line::from(Span::styled("  (no reduced costs on either side)", Style::default().fg(t.muted))));
    }
    for &i in ranked_variables.iter().take(MAX_DUAL_ROWS) {
        let row = &diff.variable_diff[i];
        let name = row.name(&diff.result1, &diff.result2);
        lines.push(format_dual_pair_line(name, row.reduced_cost1, row.reduced_cost2, name_w, value_w));
    }
    if ranked_variables.len() > MAX_DUAL_ROWS {
        lines.push(Line::from(Span::styled(
            format!("  ... ({} more)", ranked_variables.len() - MAX_DUAL_ROWS),
            Style::default().fg(t.modified),
        )));
    }
}

/// Format one Duals comparison row: name, both values (em-dash when absent),
/// and a signed delta coloured added/removed by direction when both present.
fn format_dual_pair_line(name: &str, v1: Option<f64>, v2: Option<f64>, name_w: usize, value_w: usize) -> Line<'static> {
    let t = theme();
    let dash = "\u{2014}";

    let name_style = match (v1, v2) {
        (None, Some(_)) => Style::default().fg(t.added),
        (Some(_), None) => Style::default().fg(t.removed),
        _ => Style::default().fg(t.text),
    };
    let v1_str = v1.map_or_else(|| format!("{dash:>value_w$}"), |v| format!("{v:>value_w$.6}"));
    let v2_str = v2.map_or_else(|| format!("{dash:>value_w$}"), |v| format!("{v:>value_w$.6}"));

    let mut spans = vec![
        Span::styled(format!("  {:<name_w$}", truncate_with_ellipsis(name, name_w)), name_style),
        Span::styled(v1_str, name_style),
        Span::styled(v2_str, name_style),
    ];
    if let (Some(a), Some(b)) = (v1, v2) {
        let d = b - a;
        let sign = if d > 0.0 { "+" } else { "" };
        let colour = if d > 0.0 {
            t.added
        } else if d < 0.0 {
            t.removed
        } else {
            t.muted
        };
        spans.push(Span::styled(format!("{:>value_w$}", format!("{sign}{d:.6}")), Style::default().fg(colour)));
    } else {
        spans.push(Span::styled(format!("{dash:>value_w$}"), name_style));
    }
    Line::from(spans)
}

/// Append the infeasibility diagnosis block to the Summary tab lines.
///
/// Shown only for infeasible results: a discoverability hint when idle, an
/// elapsed-seconds line while the elastic relaxation runs in the background,
/// and the ranked violation table (or error) once it finishes.
fn append_diagnosis_block(lines: &mut Vec<Line<'static>>, diagnosis: &DiagnosisState) {
    let t = theme();
    lines.push(Line::from(""));
    match diagnosis {
        DiagnosisState::Idle => {
            lines.push(Line::from(Span::styled("  press e to diagnose infeasibility", Style::default().fg(t.muted))));
        }
        DiagnosisState::Running { file, started } => {
            let elapsed = started.elapsed();
            lines.push(Line::from(Span::styled(
                format!("  {} Infeasibility diagnosis: diagnosing {file}\u{2026} ({}s)", spinner_frame(elapsed), elapsed.as_secs()),
                Style::default().fg(t.modified),
            )));
        }
        DiagnosisState::Done { file, diagnosis } => {
            lines.push(crate::widgets::heading_line(&format!("Infeasibility diagnosis \u{2014} {file}")));
            lines.push(Line::from(vec![
                Span::styled("  Total violation: ", Style::default().fg(t.muted)),
                Span::styled(format!("{:.6}", diagnosis.total_violation), Style::default().fg(t.modified).add_modifier(Modifier::BOLD)),
                Span::styled(
                    format!("  (elastic solve: {})", crate::format::fmt_duration(diagnosis.solve_time)),
                    Style::default().fg(t.muted),
                ),
            ]));
            // This block answers "what is cheapest to relax". The IIS answers
            // "what is minimally in conflict" — a different question, and often
            // the more useful one when hunting a modelling mistake.
            lines.push(Line::from(Span::styled(
                "  This is the cheapest set to relax; press I for the minimal conflicting set.".to_owned(),
                Style::default().fg(t.muted),
            )));
            if !diagnosis.bound_conflicts.is_empty() {
                lines.push(Line::from(Span::styled(
                    format!(
                        "  Conflicting variable bounds ({} shown of {}):",
                        diagnosis.bound_conflicts.len().min(MAX_VIOLATION_ROWS),
                        diagnosis.bound_conflicts.len()
                    ),
                    Style::default().fg(t.muted),
                )));
                for (name, gap) in diagnosis.bound_conflicts.iter().take(MAX_VIOLATION_ROWS) {
                    lines.push(Line::from(vec![
                        Span::styled(format!("  {:<30}", truncate_with_ellipsis(name, 30)), Style::default().fg(t.text)),
                        Span::styled(format!("{gap:>14.6}"), Style::default().fg(t.modified)),
                        Span::styled("  (lower > upper)", Style::default().fg(t.muted)),
                    ]));
                }
                if diagnosis.bound_conflicts.len() > MAX_VIOLATION_ROWS {
                    lines.push(Line::from(Span::styled(
                        format!("  ... ({} more)", diagnosis.bound_conflicts.len() - MAX_VIOLATION_ROWS),
                        Style::default().fg(t.modified),
                    )));
                }
            }
            if diagnosis.violations.is_empty() {
                if diagnosis.bound_conflicts.is_empty() {
                    lines.push(Line::from(Span::styled(
                        "  No violated constraints found \u{2014} infeasibility may stem from variable bounds",
                        Style::default().fg(t.modified),
                    )));
                }
            } else {
                lines.push(Line::from(Span::styled(
                    format!(
                        "  Top violated constraints ({} shown of {}):",
                        diagnosis.violations.len().min(MAX_VIOLATION_ROWS),
                        diagnosis.violations.len()
                    ),
                    Style::default().fg(t.muted),
                )));
                for (name, amount) in diagnosis.violations.iter().take(MAX_VIOLATION_ROWS) {
                    lines.push(Line::from(vec![
                        Span::styled(format!("  {:<30}", truncate_with_ellipsis(name, 30)), Style::default().fg(t.text)),
                        Span::styled(format!("{amount:>14.6}"), Style::default().fg(t.modified)),
                    ]));
                }
                if diagnosis.violations.len() > MAX_VIOLATION_ROWS {
                    lines.push(Line::from(Span::styled(
                        format!("  ... ({} more)", diagnosis.violations.len() - MAX_VIOLATION_ROWS),
                        Style::default().fg(t.modified),
                    )));
                }
            }
        }
        DiagnosisState::Failed(error) => {
            lines.push(Line::from(Span::styled(format!("  Infeasibility diagnosis failed: {error}"), Style::default().fg(t.removed))));
        }
    }
}

/// Width of the side-label column in the running-both popup. A label is a file
/// path, a what-if edit, or a presolve summary; it is truncated to this so it
/// can never run into the status column beside it.
const LABEL_WIDTH: usize = 46;

/// Width of the running-both popup: the label column plus icon, gutter, status
/// and borders.
const LABEL_POPUP_WIDTH: u16 = 70;

fn draw_running_both(frame: &mut Frame, area: Rect, sides: [(&str, bool); 2], elapsed: std::time::Duration, confirm_quit: bool) {
    let t = theme();
    let [(file1, done1), (file2, done2)] = sides;
    let (file1, file2) = (short_label(file1), short_label(file2));
    // Wide enough for a what-if or presolve label, which describe an edit
    // rather than naming a file and so run much longer than a path.
    let popup = super::centred_rect(area, LABEL_POPUP_WIDTH, 8);
    let running_label = format!("solving\u{2026} ({}s)", elapsed.as_secs());
    let spinner = spinner_frame(elapsed);
    let icon1 = if done1 { crate::glyphs::tick() } else { spinner };
    let status1 = if done1 { "done" } else { running_label.as_str() };
    let icon2 = if done2 { crate::glyphs::tick() } else { spinner };
    let status2 = if done2 { "done" } else { running_label.as_str() };
    let style_done = Style::default().fg(t.added).add_modifier(Modifier::BOLD);
    let style_running = Style::default().fg(t.modified).add_modifier(Modifier::BOLD);

    let lines = vec![
        Line::from(""),
        Line::from(vec![
            Span::styled(format!("  {icon1} "), if done1 { style_done } else { style_running }),
            Span::styled(
                format!("{:<width$}", truncate_with_ellipsis(&file1, LABEL_WIDTH), width = LABEL_WIDTH + 2),
                Style::default().fg(t.text),
            ),
            Span::styled(status1, if done1 { style_done } else { style_running }),
        ]),
        Line::from(vec![
            Span::styled(format!("  {icon2} "), if done2 { style_done } else { style_running }),
            Span::styled(
                format!("{:<width$}", truncate_with_ellipsis(&file2, LABEL_WIDTH), width = LABEL_WIDTH + 2),
                Style::default().fg(t.text),
            ),
            Span::styled(status2, if done2 { style_done } else { style_running }),
        ]),
        Line::from(""),
        running_footer(confirm_quit),
    ];

    let block = panel_block(Style::default().fg(t.accent).add_modifier(Modifier::BOLD))
        .title(Span::styled(" Solver ", Style::default().fg(t.accent).add_modifier(Modifier::BOLD)));

    let paragraph = Paragraph::new(lines).block(block);
    frame.render_widget(Clear, popup);
    frame.render_widget(paragraph, popup);
}

/// Draw the comparison overlay, returning the scroll offset actually used:
/// the requested one, clamped so the last line can still reach the bottom.
fn draw_done_both(
    frame: &mut Frame,
    area: Rect,
    diff: &SolveDiffResult,
    view: &SolveViewState,
    cache: &SolveRenderCache,
    diagnosis: &DiagnosisState,
) -> usize {
    let t = theme();
    // Full screen bar the bottom row, so the status bar stays visible.
    let popup = Rect { height: area.height.saturating_sub(1), ..area };

    let mut scroll = view.scroll[view.tab.index()];
    let Some(mut lines) = done_both_lines(diff, view, cache, diagnosis, scroll, popup.height) else {
        return scroll;
    };
    // The line count does not depend on the offset (off-screen rows are
    // placeholders), so an over-scrolled view is rebuilt once at the clamp.
    let clamped = clamp_scroll(scroll, lines.len(), popup.height.saturating_sub(2));
    if clamped != scroll {
        scroll = clamped;
        let Some(rebuilt) = done_both_lines(diff, view, cache, diagnosis, scroll, popup.height) else {
            return scroll;
        };
        lines = rebuilt;
    }

    let block = panel_block(Style::default().fg(t.accent).add_modifier(Modifier::BOLD))
        .title(Span::styled(" Solve Comparison ", Style::default().fg(t.accent).add_modifier(Modifier::BOLD)));

    // Windowed by hand: `Paragraph::scroll` takes a `u16`, which strands rows past 65,535.
    let inner = block.inner(popup);
    frame.render_widget(Clear, popup);
    frame.render_widget(block, popup);
    let buf = frame.buffer_mut();
    for (i, line) in lines.iter().skip(scroll).take(usize::from(inner.height)).enumerate() {
        #[expect(clippy::cast_possible_truncation)] // i < inner.height (u16)
        buf.set_line(inner.x, inner.y + i as u16, line, inner.width);
    }
    scroll
}

/// Largest useful scroll offset for `line_count` lines in `visible` rows,
/// applied to `scroll`.
fn clamp_scroll(scroll: usize, line_count: usize, visible: u16) -> usize {
    scroll.min(line_count.saturating_sub(usize::from(visible)))
}

/// The comparison overlay's lines at `scroll`, or `None` if the render cache
/// is not a diff cache.
fn done_both_lines(
    diff: &SolveDiffResult,
    view: &SolveViewState,
    cache: &SolveRenderCache,
    diagnosis: &DiagnosisState,
    scroll: usize,
    height: u16,
) -> Option<Vec<Line<'static>>> {
    let active = view.tab;

    let tab_bar = build_tab_bar(active);
    let mut lines = vec![tab_bar, Line::from("")];

    // The cache is always populated before the state becomes `DoneBoth`, so
    // the cached tab lines are the only source of content.
    let SolveRenderCache::Diff { summary, log, duals, variable_rows, constraint_rows, variable_count_label, constraint_count_label } =
        cache
    else {
        debug_assert!(false, "render cache must be Diff when solve state is DoneBoth");
        return None;
    };

    match active {
        SolveTab::Summary => lines.extend(summary.iter().cloned()),
        SolveTab::Variables => build_diff_variables_tab_cached(&mut lines, variable_count_label, variable_rows, view, scroll, height),
        SolveTab::Constraints => {
            build_diff_constraints_tab_cached(&mut lines, constraint_count_label, constraint_rows, view, scroll, height);
        }
        SolveTab::Log => lines.extend(log.iter().cloned()),
        SolveTab::Duals => lines.extend(duals.iter().cloned()),
    }

    // Diagnosis block for infeasible sides (`e` diagnoses file 1 when both are infeasible).
    if active == SolveTab::Summary && (status_is_infeasible(&diff.result1.status) || status_is_infeasible(&diff.result2.status)) {
        append_diagnosis_block(&mut lines, diagnosis);
    }

    Some(lines)
}

/// Pre-format all 5 tab contents for a single solve result.
///
/// `inner_width` is the solve popup's inner width at solve completion; name
/// columns are sized from it (a later resize keeps these widths — acceptable,
/// since the cache exists to avoid per-frame rebuilding).
pub fn build_single_solve_cache(result: &SolveResult, inner_width: u16) -> [Vec<Line<'static>>; 5] {
    let table_name_w = name_column_width(inner_width, 2 + 12 + 14);
    let duals_name_w = name_column_width(inner_width, 2 + 14);
    let mut summary = Vec::new();
    build_summary_tab(&mut summary, result);
    let mut variables = Vec::new();
    build_variables_tab(&mut variables, result, table_name_w);
    let mut constraints = Vec::new();
    build_constraints_tab(&mut constraints, result, table_name_w);
    let mut log = Vec::new();
    build_log_tab(&mut log, result);
    let mut duals = Vec::new();
    build_duals_tab(&mut duals, result, duals_name_w);
    [summary, variables, constraints, log, duals]
}

/// Pre-format summary, log, duals, and per-row lines for a diff solve result.
pub fn build_diff_solve_cache(diff: &SolveDiffResult, inner_width: u16) -> SolveRenderCache {
    let mut summary = Vec::new();
    build_diff_summary_tab(&mut summary, diff);

    let mut log = Vec::new();
    build_diff_log_tab(&mut log, diff);

    let mut duals = Vec::new();
    build_diff_duals_tab(&mut duals, diff, name_column_width(inner_width, 2 + 14 * 3));

    // Variable/constraint diff rows keep fixed name widths: their headers are
    // rebuilt per frame by the cached-tab renderers and must stay aligned.
    let variable_rows: Vec<CachedDiffRow> = diff
        .variable_diff
        .iter()
        .filter_map(|row| {
            let name = row.name(&diff.result1, &diff.result2);
            let line = format_variable_diff_line(row, name, 24, 14)?;
            Some(CachedDiffRow { line, changed: row.changed })
        })
        .collect();

    let constraint_rows: Vec<CachedDiffRow> = diff
        .constraint_diff
        .iter()
        .filter_map(|row| {
            let name = row.name(&diff.result1, &diff.result2);
            let line = format_constraint_diff_line(row, name, 22, 13)?;
            Some(CachedDiffRow { line, changed: row.changed })
        })
        .collect();

    let variable_count_label = diff_counts_summary_label(&diff.variable_counts);
    let constraint_count_label = diff_counts_summary_label(&diff.constraint_counts);

    SolveRenderCache::Diff { summary, log, duals, variable_rows, constraint_rows, variable_count_label, constraint_count_label }
}

/// Format a single variable diff row as a `Line`. Returns `None` for `(None, None)` rows.
fn format_variable_diff_line(row: &VarDiffRow, name: &str, name_w: usize, value_w: usize) -> Option<Line<'static>> {
    let t = theme();
    let dash = "\u{2014}";

    let (name_style, value1_str, value2_str, delta_str, marker) = match (row.val1, row.val2) {
        (None, Some(v2)) => {
            (Style::default().fg(t.added), format!("{dash:>value_w$}"), format!("{v2:>value_w$.6}"), format!("{:>value_w$}", "(added)"), "")
        }
        (Some(v1), None) => (
            Style::default().fg(t.removed),
            format!("{v1:>value_w$.6}"),
            format!("{dash:>value_w$}"),
            format!("{:>value_w$}", "(removed)"),
            "",
        ),
        (Some(v1), Some(v2)) => {
            if row.changed {
                let d = v2 - v1;
                let sign = if d >= 0.0 { "+" } else { "" };
                (Style::default().fg(t.modified), format!("{v1:>value_w$.6}"), format!("{v2:>value_w$.6}"), format!("{sign}{d:>.6}"), " *")
            } else {
                let base = if v1.abs() < 1e-10 { Style::default().fg(t.muted) } else { Style::default().fg(t.text) };
                (base, format!("{v1:>value_w$.6}"), format!("{v2:>value_w$.6}"), String::new(), "")
            }
        }
        (None, None) => return None,
    };

    let mut spans = vec![
        Span::styled(format!("  {:<name_w$}", truncate_with_ellipsis(name, name_w)), name_style),
        Span::styled(value1_str, name_style),
        Span::styled(format!("  {value2_str}"), name_style),
    ];
    if !delta_str.is_empty() {
        spans.push(Span::styled(format!("  {delta_str}"), name_style));
    }
    if !marker.is_empty() {
        spans.push(Span::styled(marker.to_owned(), Style::default().fg(t.modified).add_modifier(Modifier::BOLD)));
    }
    Some(Line::from(spans))
}

/// Format a single constraint diff row as a `Line`. Returns `None` for `(None, None)` rows.
fn format_constraint_diff_line(row: &crate::solver::ConstraintDiffRow, name: &str, name_w: usize, val_w: usize) -> Option<Line<'static>> {
    let t = theme();
    let dash = "\u{2014}";

    let (name_style, a1, a2, s1, s2, marker) = match (row.activity1, row.activity2) {
        (None, Some(_)) => {
            let style = Style::default().fg(t.added);
            (
                style,
                format!("{dash:>val_w$}"),
                row.activity2.map_or_else(String::new, |v| format!("{v:>val_w$.4}")),
                format!("{dash:>val_w$}"),
                row.shadow_price2.map_or_else(String::new, |v| format!("{v:>val_w$.4}")),
                "",
            )
        }
        (Some(_), None) => {
            let style = Style::default().fg(t.removed);
            (
                style,
                row.activity1.map_or_else(String::new, |v| format!("{v:>val_w$.4}")),
                format!("{dash:>val_w$}"),
                row.shadow_price1.map_or_else(String::new, |v| format!("{v:>val_w$.4}")),
                format!("{dash:>val_w$}"),
                "",
            )
        }
        (Some(act1), Some(act2)) => {
            if row.changed {
                (
                    Style::default().fg(t.modified),
                    format!("{act1:>val_w$.4}"),
                    format!("{act2:>val_w$.4}"),
                    row.shadow_price1.map_or_else(String::new, |v| format!("{v:>val_w$.4}")),
                    row.shadow_price2.map_or_else(String::new, |v| format!("{v:>val_w$.4}")),
                    " *",
                )
            } else {
                let base = if act1.abs() < 1e-10 { Style::default().fg(t.muted) } else { Style::default().fg(t.text) };
                (
                    base,
                    format!("{act1:>val_w$.4}"),
                    format!("{act2:>val_w$.4}"),
                    row.shadow_price1.map_or_else(String::new, |v| format!("{v:>val_w$.4}")),
                    row.shadow_price2.map_or_else(String::new, |v| format!("{v:>val_w$.4}")),
                    "",
                )
            }
        }
        (None, None) => return None,
    };

    let mut spans = vec![
        Span::styled(format!("  {:<name_w$}", truncate_with_ellipsis(name, name_w)), name_style),
        Span::styled(a1, name_style),
        Span::styled(format!("  {a2}"), name_style),
        Span::styled(format!("  {s1}"), name_style),
        Span::styled(format!("  {s2}"), name_style),
    ];
    if !marker.is_empty() {
        spans.push(Span::styled(marker.to_owned(), Style::default().fg(t.modified).add_modifier(Modifier::BOLD)));
    }
    Some(Line::from(spans))
}

/// Visible data-row window `(first_index, count)` for a list whose header
/// occupies `header_count` lines, given the scroll offset and viewport height.
const fn window_range(header_count: usize, scroll: usize, visible_height: u16) -> (usize, usize) {
    (scroll.saturating_sub(header_count), (visible_height as usize).saturating_sub(header_count.saturating_sub(scroll)))
}

/// Append windowed cached row lines: visible rows get their cached `Line`,
/// off-screen rows a placeholder so scroll positions stay aligned.
fn push_cached_window(lines: &mut Vec<Line<'static>>, cached_rows: &[CachedDiffRow], diff_only: bool, scroll: usize, visible_height: u16) {
    let (first_visible_data, visible_data_count) = window_range(lines.len(), scroll, visible_height);
    let mut data_index: usize = 0;
    for cached in cached_rows {
        if diff_only && !cached.changed {
            continue;
        }
        if data_index >= first_visible_data && data_index < first_visible_data + visible_data_count {
            lines.push(cached.line.clone());
        } else {
            lines.push(Line::default());
        }
        data_index += 1;
    }
}

/// Render the variables diff tab using pre-formatted cached row lines.
fn build_diff_variables_tab_cached(
    lines: &mut Vec<Line<'static>>,
    count_label: &str,
    cached_rows: &[CachedDiffRow],
    view: &SolveViewState,
    scroll: usize,
    visible_height: u16,
) {
    let t = theme();
    let filter_label = diff_filter_label(view.diff_only, view.delta_threshold);
    let diff_only = view.diff_only;
    let total = cached_rows.len();

    lines.push(Line::from(Span::styled(
        format!("  Variables: {count_label} (of {total} total){filter_label}"),
        Style::default().fg(t.muted).add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(""));

    let name_w = 24;
    let value_w = 14;
    lines.push(Line::from(vec![
        Span::styled(format!("  {:<name_w$}", "Name"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>value_w$}", "File 1"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>value_w$}", "File 2"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>value_w$}", "\u{0394}"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
    ]));
    lines.push(Line::from(Span::styled(format!("  {}", rule_str(72)), Style::default().fg(t.muted))));

    push_cached_window(lines, cached_rows, diff_only, scroll, visible_height);
}

/// Render the constraints diff tab using pre-formatted cached row lines.
fn build_diff_constraints_tab_cached(
    lines: &mut Vec<Line<'static>>,
    count_label: &str,
    cached_rows: &[CachedDiffRow],
    view: &SolveViewState,
    scroll: usize,
    visible_height: u16,
) {
    let t = theme();
    let filter_label = diff_filter_label(view.diff_only, view.delta_threshold);
    let diff_only = view.diff_only;
    let total = cached_rows.len();

    lines.push(Line::from(Span::styled(
        format!("  Constraints: {count_label} (of {total} total){filter_label}"),
        Style::default().fg(t.muted).add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(""));

    let name_w = 22;
    let value_w = 13;
    lines.push(Line::from(vec![
        Span::styled(format!("  {:<name_w$}", "Name"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>value_w$}", "Activity 1"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>value_w$}", "Activity 2"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>value_w$}", "Shadow 1"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:>value_w$}", "Shadow 2"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
    ]));
    lines.push(Line::from(Span::styled(format!("  {}", rule_str(82)), Style::default().fg(t.muted))));

    push_cached_window(lines, cached_rows, diff_only, scroll, visible_height);
}

/// Format the cached diff counts as a human-readable summary string.
fn diff_counts_summary_label(counts: &DiffCounts) -> String {
    let mut parts = Vec::new();
    if counts.modified > 0 {
        parts.push(format!("{} changed", counts.modified));
    }
    if counts.added > 0 {
        parts.push(format!("{} added", counts.added));
    }
    if counts.removed > 0 {
        parts.push(format!("{} removed", counts.removed));
    }
    if parts.is_empty() { "no differences".to_owned() } else { parts.join(", ") }
}

/// Format cached diff counts as description parts for the summary tab:
/// `3 variables changed`, `1 constraint removed`.
fn diff_counts_description_parts(counts: &DiffCounts, singular: &str, plural: &str) -> Vec<String> {
    let mut parts = Vec::new();
    if counts.modified > 0 {
        parts.push(format!("{} changed", crate::format::plural(counts.modified, singular, plural)));
    }
    if counts.added > 0 {
        parts.push(format!("{} added", crate::format::plural(counts.added, singular, plural)));
    }
    if counts.removed > 0 {
        parts.push(format!("{} removed", crate::format::plural(counts.removed, singular, plural)));
    }
    parts
}

/// Format a count delta span for the diff summary comparison rows.
fn count_delta_span(count1: usize, count2: usize) -> Option<Span<'static>> {
    let t = theme();
    if count1 == count2 {
        return None;
    }
    #[expect(clippy::cast_possible_wrap)]
    let delta = count2 as i64 - count1 as i64;
    let sign = if delta > 0 { "+" } else { "" };
    let colour = if delta > 0 { t.added } else { t.removed };
    Some(Span::styled(format!("  \u{0394} {sign}{delta}"), Style::default().fg(colour)))
}

/// Format a delta string. Returns empty spans if no delta exceeds `threshold`.
fn delta_spans(v1: Option<f64>, v2: Option<f64>, threshold: f64) -> Vec<Span<'static>> {
    let t = theme();
    let (Some(a), Some(b)) = (v1, v2) else {
        return Vec::new();
    };
    let d = b - a;
    if d.abs() <= threshold {
        return Vec::new();
    }
    let sign = if d > 0.0 { "+" } else { "" };
    let colour = if d > 0.0 { t.added } else { t.removed };
    vec![Span::styled(format!("  \u{0394} {sign}{d:.6}"), Style::default().fg(colour))]
}

/// Render the comparison table header and metrics rows for the diff summary.
fn build_diff_summary_metrics(lines: &mut Vec<Line<'static>>, diff: &SolveDiffResult) {
    let t = theme();
    let r1 = &diff.result1;
    let r2 = &diff.result2;

    let label_w = 18;
    let col_w = 20;
    lines.push(Line::from(vec![
        Span::styled(format!("  {:<label_w$}", ""), Style::default()),
        Span::styled(format!("{:<col_w$}", "File 1"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{:<col_w$}", "File 2"), Style::default().fg(t.muted).add_modifier(Modifier::BOLD)),
    ]));
    lines.push(Line::from(Span::styled(format!("  {}", rule_str(62)), Style::default().fg(t.muted))));

    // Status.
    lines.push(Line::from(vec![
        Span::styled(format!("  {:<label_w$}", "Status:"), Style::default().fg(t.muted)),
        Span::styled(format!("{:<col_w$}", r1.status), status_style(&r1.status)),
        Span::styled(format!("{:<col_w$}", r2.status), status_style(&r2.status)),
    ]));

    // Objective.
    let obj1_str = r1.objective_value.map_or_else(|| "N/A".to_owned(), |v| format!("{v:.6}"));
    let obj2_str = r2.objective_value.map_or_else(|| "N/A".to_owned(), |v| format!("{v:.6}"));
    let mut objective_spans = vec![
        Span::styled(format!("  {:<label_w$}", "Objective:"), Style::default().fg(t.muted)),
        Span::styled(format!("{obj1_str:<col_w$}"), Style::default().fg(t.text).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{obj2_str:<col_w$}"), Style::default().fg(t.text).add_modifier(Modifier::BOLD)),
    ];
    objective_spans.extend(delta_spans(r1.objective_value, r2.objective_value, 0.0));
    lines.push(Line::from(objective_spans));

    // Variable counts.
    let variable_count1 = r1.variables.len();
    let variable_count2 = r2.variables.len();
    let mut variable_spans = vec![
        Span::styled(format!("  {:<label_w$}", "Variables:"), Style::default().fg(t.muted)),
        Span::styled(format!("{variable_count1:<col_w$}"), Style::default().fg(t.text)),
        Span::styled(format!("{variable_count2:<col_w$}"), Style::default().fg(t.text)),
    ];
    if let Some(delta) = count_delta_span(variable_count1, variable_count2) {
        variable_spans.push(delta);
    }
    lines.push(Line::from(variable_spans));

    // Constraint counts.
    let constraint_count1 = r1.shadow_prices.len();
    let constraint_count2 = r2.shadow_prices.len();
    let mut constraint_spans = vec![
        Span::styled(format!("  {:<label_w$}", "Constraints:"), Style::default().fg(t.muted)),
        Span::styled(format!("{constraint_count1:<col_w$}"), Style::default().fg(t.text)),
        Span::styled(format!("{constraint_count2:<col_w$}"), Style::default().fg(t.text)),
    ];
    if let Some(delta) = count_delta_span(constraint_count1, constraint_count2) {
        constraint_spans.push(delta);
    }
    lines.push(Line::from(constraint_spans));

    // Skipped SOS.
    if r1.skipped_sos > 0 || r2.skipped_sos > 0 {
        lines.push(Line::from(vec![
            Span::styled(format!("  {:<label_w$}", "Skipped SOS:"), Style::default().fg(t.muted)),
            Span::styled(format!("{:<col_w$}", r1.skipped_sos), Style::default().fg(t.text)),
            Span::styled(format!("{:<col_w$}", r2.skipped_sos), Style::default().fg(t.text)),
        ]));
    }

    // Timing breakdown.
    let total1 = r1.build_time + r1.solve_time + r1.extract_time;
    let total2 = r2.build_time + r2.solve_time + r2.extract_time;
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled("  Timings", Style::default().fg(t.muted).add_modifier(Modifier::BOLD))));
    lines.push(Line::from(Span::styled(format!("  {}", rule_str(62)), Style::default().fg(t.muted))));

    for (label, d1, d2) in
        [("Build:", r1.build_time, r2.build_time), ("Solve:", r1.solve_time, r2.solve_time), ("Extract:", r1.extract_time, r2.extract_time)]
    {
        lines.push(Line::from(vec![
            Span::styled(format!("  {label:<label_w$}"), Style::default().fg(t.muted)),
            Span::styled(format!("{:<col_w$}", crate::format::fmt_duration(d1)), Style::default().fg(t.accent)),
            Span::styled(format!("{:<col_w$}", crate::format::fmt_duration(d2)), Style::default().fg(t.accent)),
        ]));
    }

    lines.push(Line::from(vec![
        Span::styled(format!("  {:<label_w$}", "Total:"), Style::default().fg(t.muted)),
        Span::styled(
            format!("{:<col_w$}", format!("{:.3}s", total1.as_secs_f64())),
            Style::default().fg(t.text).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{:<col_w$}", format!("{:.3}s", total2.as_secs_f64())),
            Style::default().fg(t.text).add_modifier(Modifier::BOLD),
        ),
    ]));

    lines.push(Line::from(Span::styled(format!("  {}", rule_str(62)), Style::default().fg(t.muted))));
    lines.push(Line::from(vec![
        Span::styled(format!("  {:<label_w$}", "Diff:"), Style::default().fg(t.muted)),
        Span::styled(format!("{:.3}s", diff.diff_time.as_secs_f64()), Style::default().fg(t.accent)),
    ]));
}

fn build_diff_summary_tab(lines: &mut Vec<Line<'static>>, diff: &SolveDiffResult) {
    let t = theme();
    build_diff_summary_metrics(lines, diff);

    // Summary of differences.
    lines.push(Line::from(""));

    let mut parts = diff_counts_description_parts(&diff.variable_counts, "variable", "variables");
    parts.extend(diff_counts_description_parts(&diff.constraint_counts, "constraint", "constraints"));

    // One difference per line, so a long list is never clipped at the edge.
    let label_w = 18;
    if parts.is_empty() {
        parts.push("No differences".to_owned());
    }
    for (index, part) in parts.into_iter().enumerate() {
        let label = if index == 0 { "Differences:" } else { "" };
        lines.push(Line::from(vec![
            Span::styled(format!("  {label:<label_w$}"), Style::default().fg(t.muted)),
            Span::styled(part, Style::default().fg(t.modified)),
        ]));
    }
}

/// Render the diff-only toggle label with threshold for tabs with filtering.
fn diff_filter_label(diff_only: bool, threshold: f64) -> String {
    let toggle = if diff_only { "press d for all" } else { "press d for changed only" };
    if threshold == 0.0 { format!(" (threshold: exact, {toggle})") } else { format!(" (threshold: {threshold}, {toggle})") }
}

fn build_diff_log_tab(lines: &mut Vec<Line<'static>>, diff: &SolveDiffResult) {
    const MAX_LOG_LINES: usize = 100;

    let t = theme();

    // File 1 log — iterator skip/take to avoid per-frame Vec.
    lines.push(Line::from(Span::styled(
        format!("  \u{2500}\u{2500} File 1: {} \u{2500}{}", diff.file1_label, rule_str(38)),
        Style::default().fg(t.muted).add_modifier(Modifier::BOLD),
    )));
    append_truncated_log(lines, &diff.result1.solver_log, MAX_LOG_LINES, &t);

    lines.push(Line::from(""));

    // File 2 log — iterator skip/take to avoid per-frame Vec.
    lines.push(Line::from(Span::styled(
        format!("  \u{2500}\u{2500} File 2: {} \u{2500}{}", diff.file2_label, rule_str(38)),
        Style::default().fg(t.muted).add_modifier(Modifier::BOLD),
    )));
    append_truncated_log(lines, &diff.result2.solver_log, MAX_LOG_LINES, &t);
}

/// Append the last `max_lines` of a log string to the output, with a truncation notice if needed.
fn append_truncated_log(lines: &mut Vec<Line<'static>>, log: &str, max_lines: usize, t: &crate::theme::Theme) {
    let total = log.lines().count();
    let skip = total.saturating_sub(max_lines);

    if total > max_lines {
        lines.push(Line::from(Span::styled(format!("  ... ({} lines truncated)", total - max_lines), Style::default().fg(t.modified))));
    }

    for log_line in log.lines().skip(skip) {
        lines.push(Line::from(Span::styled(format!("  {log_line}"), Style::default().fg(t.muted))));
    }
}

fn draw_failed(frame: &mut Frame, area: Rect, err: &str) {
    let t = theme();
    let popup = super::centred_rect(area, 60, 8);
    let lines = vec![
        Line::from(""),
        Line::from(Span::styled("  Solve failed:", Style::default().fg(t.removed).add_modifier(Modifier::BOLD))),
        Line::from(""),
        Line::from(Span::styled(format!("  {err}"), Style::default().fg(t.removed))),
        Line::from(""),
        Line::from(Span::styled("  Press Esc to close", Style::default().fg(t.muted))),
    ];

    let block = panel_block(Style::default().fg(t.removed).add_modifier(Modifier::BOLD))
        .title(Span::styled(" Solver Error ", Style::default().fg(t.removed).add_modifier(Modifier::BOLD)));

    let paragraph = Paragraph::new(lines).block(block);
    frame.render_widget(Clear, popup);
    frame.render_widget(paragraph, popup);
}

/// Pick a style colour based on the status string.
fn status_style(status: &str) -> Style {
    let t = theme();
    if status.contains("Optimal") {
        Style::default().fg(t.added).add_modifier(Modifier::BOLD)
    } else if status.contains("Infeasible") || status.contains("Unbounded") {
        Style::default().fg(t.removed).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(t.modified).add_modifier(Modifier::BOLD)
    }
}
