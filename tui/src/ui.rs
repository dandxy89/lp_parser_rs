//! Top-level draw dispatcher.
//!
//! Renders a unified single-window layout:
//!
//! ```text
//!  Summary │ Variables │ Constraints │ Objectives │ Numerics
//! ╭──────────────────┬───────────────────────────────────╮
//! │ Name List        │                                   │
//! │ (filtered)       │         Detail Panel              │
//! │                  │                                   │
//! │                  │                                   │
//! ╰──────────────────┴───────────────────────────────────╯
//!   status bar
//! ```
//!
//! The two panels share the divider column rather than each drawing its own
//! border there.

use std::borrow::Cow;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, ScrollbarState};

use crate::app::{App, AppMode, Focus, Section};
use crate::state::{DetailView, PendingYank};
use crate::theme::theme;
use crate::widgets::{
    analysis, centred_rect, detail, diagnostics, focus_border_style, help, palette, panel_block, presolve, raw_diff, search_popup, sidebar,
    solve, status_bar, summary, what_if,
};

/// Minimum width for the sidebar panel in columns, before any `<` / `>`.
const SIDEBAR_MIN_WIDTH: u16 = 20;

/// The narrowest `<` can make the sidebar.
const SIDEBAR_FLOOR: u16 = 12;

/// Fraction of the main area the sidebar may grow to on its own, in percent.
const SIDEBAR_MAX_PERCENT: u16 = 35;

/// Columns the detail panel always keeps, however far `>` widens the sidebar.
const DETAIL_MIN_WIDTH: u16 = 30;

/// Width of the sidebar within a main area `main_width` columns wide.
///
/// It grows to fit the longest entry name — plus its borders, the selection
/// gutter, the diff badge, any delta column and the scrollbar — between
/// [`SIDEBAR_MIN_WIDTH`] and [`SIDEBAR_MAX_PERCENT`] of the width, then
/// `<` / `>` move it from there. The detail panel is never squeezed below
/// [`DETAIL_MIN_WIDTH`].
pub(crate) fn sidebar_width(app: &App, main_width: u16) -> u16 {
    // Borders, the selection cursor's gutter, and the scrollbar.
    let mut chrome = 2 + 2 + 1;
    if app.mode.shows_diff_badges() {
        chrome += 4; // "[~] "
        if app.sort_mode != crate::state::SortMode::Name {
            chrome += 9; // the delta column
        }
    }
    let wanted = u16::try_from(app.longest_name + chrome).unwrap_or(u16::MAX);
    let cap = (main_width * SIDEBAR_MAX_PERCENT / 100).max(SIDEBAR_MIN_WIDTH);
    let auto = wanted.clamp(SIDEBAR_MIN_WIDTH, cap);
    let adjusted = i32::from(auto) + i32::from(app.sidebar_adjust);
    let ceiling = main_width.saturating_sub(DETAIL_MIN_WIDTH).max(SIDEBAR_FLOOR);
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped into u16 range
    let width = adjusted.clamp(i32::from(SIDEBAR_FLOOR), i32::from(ceiling)) as u16;
    width.min(main_width)
}

/// Minimum terminal size below which the normal layout is unusable; a hint is
/// shown instead of a cramped, broken UI.
const MIN_WIDTH: u16 = 60;
const MIN_HEIGHT: u16 = 15;

/// Render the entire TUI for the current application state.
pub fn draw(frame: &mut Frame, app: &mut App) {
    draw_screen(frame, app);
    // `--ascii` promises no non-ASCII chrome: enforce it on the finished frame.
    if crate::glyphs::ascii() {
        crate::glyphs::asciify(frame.buffer_mut());
    }
}

fn draw_screen(frame: &mut Frame, app: &mut App) {
    // Below the minimum size the layout cannot render legibly — show a hint
    // rather than a broken UI.
    let full = frame.area();
    app.layout.screen = full;
    if full.width < MIN_WIDTH || full.height < MIN_HEIGHT {
        draw_too_small(frame, full);
        return;
    }

    // The solve tables fix their column widths when built; refit them after a resize.
    app.refit_solve_cache(full.width);

    // Ensure the active section's filter cache is fresh before reading it.
    app.ensure_active_section_cache();

    let filter_count = app.name_list_len();
    let report_summary = app.cached_summary;
    let total_changes = report_summary.total_changes();

    let outer = Layout::vertical([
        Constraint::Length(1), // tab bar
        Constraint::Min(0),    // main area
        Constraint::Length(1), // status bar
    ])
    .split(frame.area());

    // Main area: horizontal split into sidebar + detail.
    let tab_bar_area = outer[0];
    let main_area = outer[1];

    let sidebar_width = sidebar_width(app, main_area.width);
    let h_chunks = Layout::horizontal([Constraint::Length(sidebar_width), Constraint::Min(0)]).split(main_area);

    let sidebar_area = h_chunks[0];
    // The two panels share one column: the detail panel starts on the sidebar's
    // right border rather than beside it. Two hairlines abutting (`││`) read as
    // a seam; one reads as a divider, and the panel gains back a column.
    let detail_area = if h_chunks[1].width > 0 {
        Rect { x: h_chunks[1].x.saturating_sub(1), width: h_chunks[1].width.saturating_add(1), ..h_chunks[1] }
    } else {
        h_chunks[1]
    };

    // Store layout rects and heights on app for mouse hit-testing and page scrolling.
    app.layout.section_selector = tab_bar_area;
    app.layout.name_list = sidebar_area;
    app.layout.detail = detail_area;
    app.layout.name_list_height = sidebar_area.height;
    app.layout.detail_height = detail_area.height;

    // Tab bar across the full width.
    sidebar::draw_tab_bar(frame, tab_bar_area, app);

    // The two panels share a border column, so whichever is drawn last owns
    // it. The focused panel goes last: its highlighted border then runs
    // unbroken down the divider instead of being overdrawn in the dim style.
    if app.focus == Focus::Detail {
        sidebar::draw_name_list(frame, sidebar_area, app);
        draw_detail_panel(frame, detail_area, app);
    } else {
        draw_detail_panel(frame, detail_area, app);
        sidebar::draw_name_list(frame, sidebar_area, app);
    }

    // Stitch the shared column's corners into T-junctions — each panel drew its
    // own corner there, and whichever landed last read as a broken box.
    // The divider is part of both panels' borders, so it is lit whenever
    // either of them has focus.
    let divider_style = if matches!(app.focus, Focus::NameList | Focus::Detail) {
        focus_border_style(app.focus, app.focus)
    } else {
        focus_border_style(Focus::NameList, Focus::Detail)
    };
    draw_divider_junctions(frame, main_area, detail_area.x, divider_style, app.focus);

    // Detail scrollbar — the sidebar has one; the detail panel deserves the
    // same position feedback without needing focus.
    let detail_inner_height = detail_area.height.saturating_sub(2) as usize;
    if app.layout.detail_content_lines > detail_inner_height {
        let mut scrollbar_state = ScrollbarState::new(app.layout.detail_content_lines).position(app.detail_scroll);
        crate::widgets::render_panel_scrollbar(frame, detail_area, &mut scrollbar_state);
    }

    // Status bar (drawn after detail so detail_content_lines is populated).
    draw_status(frame, outer[2], app, &report_summary, total_changes, filter_count);

    // Modal overlays sit over a dimmed screen, so the layer that takes the keys
    // is unmistakably the one in front. The status bar stays lit: it carries
    // the overlay's key hints.
    if app.has_overlay() {
        let full = frame.area();
        crate::widgets::draw_scrim(frame, Rect { height: full.height.saturating_sub(1), ..full });
    }

    // Search pop-up overlay — rendered on top of main content.
    if app.search_popup.visible {
        search_popup::draw_search_popup(frame, frame.area(), app);
    }

    // Command palette overlay.
    if app.palette.visible {
        palette::draw_palette(frame, frame.area(), app);
    }

    // Solve overlay — rendered on top of main content.
    if !matches!(app.solver.state, crate::state::SolveState::Idle) {
        solve::draw_solve_overlay(frame, frame.area(), app);
    }

    // What-if prompt overlay (edit constraint RHS & re-solve).
    if let Some(prompt) = &app.what_if {
        what_if::draw_what_if(frame, frame.area(), prompt);
    }

    // Presolve rule picker overlay (rewrite & compare).
    if app.presolve_cursor.is_some() {
        presolve::draw_presolve(frame, frame.area(), app);
    }

    // Presolve log pane (what the rewrite actually removed).
    if app.presolve_log.is_some() {
        presolve::draw_presolve_log(frame, frame.area(), app);
    }

    // Diagnostics pane (why is the solve slow, and which rows/vars are to blame).
    if app.diagnostics.is_some() {
        diagnostics::draw_diagnostics(frame, frame.area(), app);
    }

    // Analysis pane (solve profile, unbounded ray, ranging).
    if app.analysis.is_open() {
        analysis::draw_analysis(frame, frame.area(), app);
    }

    // Help overlay — rendered last so it draws on top of everything.
    if app.show_help {
        help::draw_help(frame, frame.area(), app);
    }

    // The source editor owns the whole screen when open.
    #[cfg(feature = "editor")]
    if app.editor.is_some() {
        crate::widgets::source::draw_source(frame, frame.area(), app);
    }
}

/// Key hints for the topmost open overlay, in `handle_key`'s priority order —
/// the layer that takes the keys is the one whose keys are advertised. The
/// last pair of each is the way out, which the status bar always keeps.
fn overlay_hints(app: &App) -> Option<&'static str> {
    use crate::app::Overlay;
    use crate::state::SolveState;
    Some(match app.top_overlay()? {
        #[cfg(feature = "editor")]
        Overlay::Editor => "gd gr K ]d [d  :w :q",
        Overlay::Search => "\u{2193}/\u{2191}:move  Tab:complete  Enter:jump  Esc:cancel",
        Overlay::Palette => "\u{2193}/\u{2191}:move  Enter:run  Esc:close",
        Overlay::WhatIf => "Enter:solve  Esc:cancel",
        Overlay::PresolveLog => "j/k:scroll  w:write .txt  Esc:close",
        // The full key list sits on the picker's own border, where it fits.
        Overlay::PresolveCursor => "space:toggle  Enter:solve  Esc:close",
        Overlay::Diagnostics => "j/k:scroll  PgDn/PgUp:page  Esc:close",
        Overlay::Analysis => {
            if app.analysis.pane().is_some() {
                "j/k:scroll  w:write .txt  Esc:close"
            } else {
                "Esc:cancel"
            }
        }
        Overlay::Solve => match app.solver.state {
            SolveState::Picking => "1:file 1  2:file 2  3:both  Esc:cancel",
            SolveState::Running { .. } | SolveState::RunningBoth { .. } => {
                if app.solver.confirm_quit {
                    "y:quit  n:keep solving"
                } else {
                    "q:quit  Esc:cancel"
                }
            }
            SolveState::Done(_) => "1-5:tabs  j/k:scroll  e:diagnose  I:IIS  w:csv  y:yank  Esc:close",
            SolveState::DoneBoth(_) => "1-5:tabs  j/k:scroll  d:diff only  t/T:threshold  w:csv  y:yank  Esc:close",
            SolveState::Failed(_) | SolveState::Idle => "Esc:close",
        },
        Overlay::Help => "j/k:scroll  Esc:close",
    })
}

/// Pick the context-sensitive key hints for the status bar's right segment:
/// the handful of most useful actions for whatever takes the keys — the
/// topmost overlay, else the focused panel in the current mode and section —
/// so the app's power features are advertised where they apply instead of
/// only in `?`. A kind filter adds the key that clears it.
fn context_hints(app: &App) -> Cow<'static, str> {
    if let Some(hints) = overlay_hints(app) {
        return Cow::Borrowed(hints);
    }
    // Which-key hint for the pending `y` chord — the chord family is invisible
    // otherwise unless memorised.
    if matches!(app.pending_yank, PendingYank::WaitingForTarget) {
        return Cow::Borrowed(match app.mode {
            AppMode::Diff => "y \u{2192}  y:name  o:old (file 1)  n:new (file 2)",
            AppMode::Inspect => "y \u{2192}  y:name",
        });
    }
    let hints = focus_hints(app);
    if app.filter == crate::state::DiffFilter::All { Cow::Borrowed(hints) } else { Cow::Owned(format!("a:clear filter  {hints}")) }
}

/// Hints for the main view, by focus, mode and section.
const fn focus_hints(app: &App) -> &'static str {
    if matches!(app.focus, Focus::Detail) {
        let raw = matches!(app.mode, AppMode::Diff) && matches!(app.active_section, Section::Constraints | Section::Objectives);
        return if raw { "j/k:scroll  r:raw  Y:yank detail  h:back  ?:help" } else { "j/k:scroll  Y:yank detail  h:back  ?:help" };
    }
    if matches!(app.focus, Focus::SectionSelector) {
        return "\u{2190}/\u{2192}:section  j:open  S:solve  /:search  ?:help";
    }
    match (app.mode, app.active_section) {
        (_, Section::Summary | Section::Numerics) => "1-5:section  S:solve  w:csv  /:search  ^p:palette  ?:help",
        (AppMode::Diff, Section::Constraints) => "E:what-if  r:raw  +/-/m:filter  s:sort  y:yank  ?:help",
        (AppMode::Diff, Section::Objectives) => "r:raw  +/-/m:filter  s:sort  y:yank  /:search  ?:help",
        (AppMode::Diff, Section::Variables) => "+/-/m:filter  s:sort  t/T:tol  y:yank  /:search  ?:help",
        (AppMode::Inspect, Section::Constraints) => "E:what-if  y:yank  S:solve  /:search  ^p:palette  ?:help",
        (AppMode::Inspect, Section::Variables | Section::Objectives) => "y:yank  w:csv  S:solve  /:search  ^p:palette  ?:help",
    }
}

/// Draw the bottom status bar, choosing the diff or inspect left segment.
fn draw_status(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    report_summary: &crate::diff_model::DiffSummary,
    total_changes: usize,
    filter_count: usize,
) {
    // Behind an overlay the detail is not what the keys scroll.
    let detail_pos = if app.focus == Focus::Detail && app.layout.detail_content_lines > 0 && !app.has_overlay() {
        Some(status_bar::DetailPosition { scroll: app.detail_scroll, content_lines: app.layout.detail_content_lines })
    } else {
        None
    };
    // A pending `y` chord shows its which-key hint in the right segment; the
    // hint must win over a lingering yank flash or the chord keys stay hidden.
    let pending_chord = app.pending_yank == PendingYank::WaitingForTarget;
    let yank_flash = if app.yank.flash.is_some() && !pending_chord {
        Some(status_bar::YankFlash { message: &app.yank.message, level: app.yank.level })
    } else {
        None
    };
    // Tolerance indicator — only shown when at least one tolerance is active.
    let tolerance_label = {
        let options = &app.diff_options;
        if options.abs_tol > 0.0 || options.rel_tol > 0.0 {
            let mut label = String::with_capacity(24);
            if options.abs_tol > 0.0 {
                label.push_str("abs:");
                label.push_str(&crate::app::format_tolerance(options.abs_tol));
            }
            if options.rel_tol > 0.0 {
                if !label.is_empty() {
                    label.push(' ');
                }
                label.push_str("rel:");
                label.push_str(&crate::app::format_tolerance(options.rel_tol));
            }
            Some(label)
        } else {
            None
        }
    };
    // Compute section-specific diff counts for the status bar using the
    // already-derived report_summary to avoid re-accessing report fields.
    let section_counts = match app.active_section {
        Section::Summary | Section::Numerics => report_summary.aggregate_counts(),
        Section::Variables => report_summary.variables,
        Section::Constraints => report_summary.constraints,
        Section::Objectives => report_summary.objectives,
    };
    // Watch-mode indicator, shown alongside the sort/tolerance indicators.
    let watch_reloading = if app.watch.enabled { Some(app.watch.is_reloading()) } else { None };
    // Inspect mode shows the filename and section entry count in place of the
    // diff change/filter segment. The filename String is only built (and the
    // segment only shown) in inspect mode; it lives here so InspectInfo can
    // borrow it across the draw call below.
    let inspect_file = (app.mode == AppMode::Inspect).then(|| crate::widgets::short_filename(&app.report.file1));
    let hints = context_hints(app);
    let inspect = inspect_file.as_deref().map(|file| {
        // The label is the plural-correct noun for the count, so the status bar
        // prints it as-is: "2 variables", not "2 variables entries".
        let (singular, plural, count) = match app.active_section {
            Section::Variables => ("variable", "variables", app.report.variables.entries.len()),
            Section::Constraints => ("constraint", "constraints", app.report.constraints.entries.len()),
            Section::Objectives => ("objective", "objectives", app.report.objectives.entries.len()),
            Section::Summary | Section::Numerics => (
                "entry",
                "entries",
                app.report.variables.entries.len() + app.report.constraints.entries.len() + app.report.objectives.entries.len(),
            ),
        };
        let label = if count == 1 { singular } else { plural };
        status_bar::InspectInfo { file, section_label: label, entry_count: count }
    });
    status_bar::draw_status_bar(
        frame,
        area,
        &status_bar::StatusBarParams {
            total_changes,
            section_counts: &section_counts,
            filter_label: app.filter.label(),
            filter_count,
            show_filter: matches!(app.active_section, Section::Variables | Section::Constraints | Section::Objectives)
                && !app.has_overlay(),
            detail_position: detail_pos.as_ref(),
            yank_flash: yank_flash.as_ref(),
            ignore_order: app.ignore_order,
            sort_label: app.sort_mode.label(),
            tolerance_label: tolerance_label.as_deref(),
            watch_reloading,
            inspect,
            hints: &hints,
        },
    );
}

/// Replace the corners where the sidebar and detail panels meet with `┬` / `┴`,
/// so the shared border column reads as one divider running between them.
///
/// `x` is the shared column; `area` spans both panels. The junctions take
/// `style`, the divider's own, so they match whichever border owns it.
fn draw_divider_junctions(frame: &mut Frame, area: Rect, x: u16, style: Style, focus: Focus) {
    if area.height < 2 || x <= area.x || x >= area.right() {
        return;
    }
    let colour = style.fg.unwrap_or(theme().border);
    let (top, bottom) = divider_junctions(theme().focus_thick, focus);
    crate::widgets::draw_junction(frame, (x, area.y), top, colour);
    crate::widgets::draw_junction(frame, (x, area.bottom().saturating_sub(1)), bottom, colour);
}

/// The `(top, bottom)` junction glyphs for the shared divider. Where the
/// focused panel's border is heavy (`focus_thick`), the divider is heavy, and
/// so is the focused panel's own top and bottom edge, while the other panel's
/// stays light: the glyphs must carry those weights or the corner shows a seam.
const fn divider_junctions(focus_thick: bool, focus: Focus) -> (&'static str, &'static str) {
    match (focus_thick, focus) {
        // The list is focused: heavy to the left of the divider.
        (true, Focus::NameList) => ("\u{2531}", "\u{2539}"),
        // The detail is focused: heavy to the right.
        (true, Focus::Detail) => ("\u{2532}", "\u{253a}"),
        _ => ("\u{252c}", "\u{2534}"),
    }
}

/// Render a centred "terminal too small" hint for sub-minimum window sizes.
fn draw_too_small(frame: &mut Frame, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let t = theme();
    let lines = vec![
        Line::from(Span::styled("Terminal too small", Style::default().fg(t.removed).add_modifier(Modifier::BOLD))),
        Line::from(Span::styled(format!("Need at least {MIN_WIDTH}×{MIN_HEIGHT}"), Style::default().fg(t.muted))),
        Line::from(Span::styled(format!("Now {}×{}", area.width, area.height), Style::default().fg(t.muted))),
    ];
    #[expect(clippy::cast_possible_truncation)] // tiny fixed message
    let popup = centred_rect(area, 24.min(area.width), (lines.len() as u16).min(area.height));
    frame.render_widget(Paragraph::new(lines).centered(), popup);
}

/// Render the neutral single-model detail for the selected inspect entry.
/// Returns the total content line count.
fn draw_inspect_detail(frame: &mut Frame, area: Rect, app: &App, entry_index: usize, border_style: Style) -> usize {
    let scroll = app.detail_scroll;
    let interner = &app.report.interner;
    match app.active_section {
        Section::Variables => {
            debug_assert!(entry_index < app.report.variables.entries.len(), "variable entry_index {entry_index} out of bounds");
            let entry = &app.report.variables.entries[entry_index];
            let usage = app.variable_usage.as_ref().map(|usage| usage.of(&app.report, &entry.name));
            detail::render_inspect_variable(frame, area, entry, usage.as_ref(), border_style, scroll)
        }
        Section::Constraints => {
            debug_assert!(entry_index < app.report.constraints.entries.len(), "constraint entry_index {entry_index} out of bounds");
            detail::render_inspect_constraint(frame, area, &app.report.constraints.entries[entry_index], border_style, scroll, interner)
        }
        Section::Objectives => {
            debug_assert!(entry_index < app.report.objectives.entries.len(), "objective entry_index {entry_index} out of bounds");
            detail::render_inspect_objective(frame, area, &app.report.objectives.entries[entry_index], border_style, scroll, interner)
        }
        Section::Summary | Section::Numerics => unreachable!("static sections are handled by draw_detail_panel"),
    }
}

/// Draw the detail panel on the right side.
fn draw_detail_panel(frame: &mut Frame, area: ratatui::layout::Rect, app: &mut App) {
    let border_style = focus_border_style(app.focus, Focus::Detail);

    let content_lines = if app.active_section == Section::Summary {
        let block = panel_block(border_style).title(" Summary ");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        summary::draw_summary(frame, inner, &app.summary_lines, app.detail_scroll)
    } else if app.active_section == Section::Numerics {
        // Numerics renders exactly like Summary: pre-built cached lines, windowed.
        let block = panel_block(border_style).title(" Numerics ");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        summary::draw_summary(frame, inner, &app.numerics_lines, app.detail_scroll)
    } else if let Some(entry_index) = app.selected_entry_index() {
        // Inspect mode renders each entry as a neutral single-model view.
        if app.mode == AppMode::Inspect {
            // A variable's detail lists the constraints it appears in, which needs the index built once.
            if app.active_section == Section::Variables && app.variable_usage.is_none() {
                app.variable_usage = Some(crate::inspect_model::VariableUsage::build(&app.report));
            }
            draw_inspect_detail(frame, area, app, entry_index, border_style)
        } else {
            // Check for raw view mode on supported sections (Constraints, Objectives).
            let use_raw = app.detail_view == DetailView::Raw && matches!(app.active_section, Section::Constraints | Section::Objectives);

            if use_raw {
                let (old_text, new_text) = app.extract_raw_texts();
                // Variables show a message; Constraints/Objectives show the raw text.
                raw_diff::draw_raw_diff(frame, area, old_text, new_text, app.detail_scroll, border_style)
            } else {
                app.ensure_coeff_row_cache();
                let scroll = app.detail_scroll;
                let cached_rows = app.cached_coeff_rows();
                match app.active_section {
                    Section::Variables => {
                        debug_assert!(entry_index < app.report.variables.entries.len(), "variable entry_index {entry_index} out of bounds");
                        detail::render_variable_detail(frame, area, &app.report.variables.entries[entry_index], border_style, scroll)
                    }
                    Section::Constraints => {
                        debug_assert!(
                            entry_index < app.report.constraints.entries.len(),
                            "constraint entry_index {entry_index} out of bounds"
                        );
                        detail::render_constraint_detail(
                            frame,
                            area,
                            &app.report.constraints.entries[entry_index],
                            border_style,
                            scroll,
                            cached_rows,
                            &app.report.interner,
                        )
                    }
                    Section::Objectives => {
                        debug_assert!(
                            entry_index < app.report.objectives.entries.len(),
                            "objective entry_index {entry_index} out of bounds"
                        );
                        detail::render_objective_detail(
                            frame,
                            area,
                            &app.report.objectives.entries[entry_index],
                            border_style,
                            scroll,
                            cached_rows,
                            &app.report.interner,
                        )
                    }
                    Section::Summary | Section::Numerics => unreachable!("handled above"),
                }
            }
        }
    } else {
        let label = match app.active_section {
            Section::Variables => "Select a variable from the list",
            Section::Constraints => "Select a constraint from the list",
            Section::Objectives => "Select an objective from the list",
            Section::Summary | Section::Numerics => unreachable!("handled above"),
        };
        sidebar::draw_empty_detail_cheatsheet(frame, area, label, border_style, app.mode == AppMode::Diff);
        0
    };

    app.layout.detail_content_lines = content_lines;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_divider_junctions_carry_the_weight_of_the_focused_border() {
        assert_eq!(divider_junctions(false, Focus::Detail), ("\u{252c}", "\u{2534}"), "a light theme keeps the light tees");
        assert_eq!(divider_junctions(true, Focus::SectionSelector), ("\u{252c}", "\u{2534}"), "nothing heavy while the tab bar has focus");
        let (list_top, list_bottom) = divider_junctions(true, Focus::NameList);
        let (detail_top, detail_bottom) = divider_junctions(true, Focus::Detail);
        assert_ne!(list_top, detail_top, "heavy to the left or to the right of the divider");
        for glyph in [list_top, list_bottom, detail_top, detail_bottom] {
            let mut chars = glyph.chars();
            let single = chars.next().expect("one glyph");
            assert!(chars.next().is_none());
            assert!(crate::glyphs::ascii_equivalent(single).is_some(), "{glyph} has an ASCII stand-in");
        }
    }

    #[test]
    fn hints_follow_the_layer_that_takes_the_keys() {
        let mut app = crate::snapshot_tests::diff_app_from(crate::snapshot_tests::BASE_LP, crate::snapshot_tests::INFEASIBLE_LP);
        app.set_section(Section::Constraints);
        assert!(context_hints(&app).starts_with("E:what-if"), "the sidebar's section hints");

        app.focus = Focus::Detail;
        assert!(context_hints(&app).starts_with("j/k:scroll  r:raw"), "the detail panel's own keys when it has focus");

        app.set_filter(crate::state::DiffFilter::Modified);
        assert!(context_hints(&app).starts_with("a:clear filter"), "an active filter advertises how to clear it");

        app.solver.state = crate::state::SolveState::Picking;
        assert!(context_hints(&app).ends_with("Esc:cancel"), "the topmost overlay's keys win");
        app.show_help = true;
        assert!(context_hints(&app).ends_with("Esc:cancel"), "help sits below the solve overlay");
        app.solver.state = crate::state::SolveState::Idle;
        assert_eq!(context_hints(&app), "j/k:scroll  Esc:close");
    }

    #[test]
    fn the_sidebar_grows_to_fit_long_names_within_bounds() {
        let short = crate::snapshot_tests::inspect_app_from(crate::snapshot_tests::BASE_LP);
        assert_eq!(sidebar_width(&short, 80), SIDEBAR_MIN_WIDTH, "short names keep the minimum");

        let mut long = crate::snapshot_tests::inspect_app_from("min\nobj: x\nst\nSteel_Flow_Conservation_in_Node_Chicago: x >= 1\nend\n");
        assert_eq!(sidebar_width(&long, 80), 28, "long names grow it to 35% of the width");
        assert_eq!(sidebar_width(&long, 200), 44, "with room, it fits the name: 39 + borders, gutter, scrollbar");

        long.resize_sidebar(false);
        assert_eq!(sidebar_width(&long, 80), 24, "< narrows it by a step");
        for _ in 0..40 {
            long.resize_sidebar(true);
        }
        assert_eq!(sidebar_width(&long, 80), 80 - DETAIL_MIN_WIDTH, "> never squeezes the detail panel");
        for _ in 0..80 {
            long.resize_sidebar(false);
        }
        assert_eq!(sidebar_width(&long, 80), SIDEBAR_FLOOR);
    }
}
