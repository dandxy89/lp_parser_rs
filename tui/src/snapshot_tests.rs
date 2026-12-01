//! UI snapshot tests: render the main layouts into a `TestBackend` and compare
//! against committed `insta` snapshots (`cargo insta review` to update).
//!
//! These catch accidental layout regressions — a shifted panel, a broken
//! border, a truncated status bar — from refactors or dependency bumps,
//! without needing a real terminal.

use std::path::PathBuf;
use std::sync::Arc;

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::app::App;
use crate::diff_model::{DiffInput, DiffOptions, build_diff_report};
use crate::parse::parse_text;
use crate::state::Section;
use crate::ui;

pub(crate) const BASE_LP: &str = "min\nobj: 2 x + 3 y\nst\nc1: x + y >= 2\nc2: x - y <= 8\nbounds\n0 <= x <= 10\n0 <= y <= 10\nend\n";

const CHANGED_LP: &str = "min\nobj: 2 x + 4 y\nst\nc1: x + y >= 3\nc3: 2 x + y <= 12\nbounds\n0 <= x <= 10\n0 <= y <= 10\nend\n";

/// A model the presolve rules actually bite on: `c2` is a singleton, `c3` can
/// never bind, and `z` appears in no row.
pub(crate) const REDUCIBLE_LP: &str =
    "min\nobj: 2 x + 3 y + z\nst\nc1: x + y >= 2\nc2: 3 x <= 12\nc3: x + y <= 900\nbounds\n0 <= x <= 10\n0 <= y <= 10\n0 <= z <= 5\nend\n";

/// Build an inspect-mode app from an in-memory LP model.
fn inspect_app() -> App {
    inspect_app_from(BASE_LP)
}

/// Build an inspect-mode app from the given LP source.
pub(crate) fn inspect_app_from(source: &str) -> App {
    let (problem, analysis, line_map, raw_text) = parse_text(source, false, "model.lp").expect("test LP must parse");
    let report = crate::inspect_model::build_inspect_report("model.lp", &problem, &line_map, analysis);
    App::new_inspect(report, PathBuf::from("model.lp"), Arc::new(problem), raw_text.into(), line_map)
}

/// Build a diff-mode app comparing two in-memory LP models.
fn diff_app() -> App {
    diff_app_from(BASE_LP, CHANGED_LP)
}

/// Build a diff-mode app comparing the two given LP sources.
pub(crate) fn diff_app_from(base: &str, changed: &str) -> App {
    diff_app_from_format(base, changed, false)
}

/// Build a diff-mode app comparing two in-memory models, both LP or both MPS.
fn diff_app_from_format(base: &str, changed: &str, is_mps: bool) -> App {
    let (problem1, analysis1, line_map1, raw_text1) = parse_text(base, is_mps, "a.lp").expect("base model must parse");
    let (problem2, analysis2, line_map2, raw_text2) = parse_text(changed, is_mps, "b.lp").expect("changed model must parse");
    let options = DiffOptions::default();
    let report = build_diff_report(&DiffInput {
        file1: "a.lp",
        file2: "b.lp",
        p1: &problem1,
        p2: &problem2,
        line_map1: &line_map1,
        line_map2: &line_map2,
        analysis1,
        analysis2,
        options: options.clone(),
    });
    App::new(
        report,
        PathBuf::from("a.lp"),
        PathBuf::from("b.lp"),
        Arc::new(problem1),
        Arc::new(problem2),
        raw_text1.into(),
        raw_text2.into(),
        options,
        line_map1,
        line_map2,
    )
}

/// Render one frame at the given size and return the terminal for snapshotting
/// (`terminal.backend()` displays the rendered cell grid).
///
/// Every scenario is drawn a second time with `--ascii` on, and each cell of
/// that frame must be ASCII: the flag's promise holds for every screen the
/// snapshots cover, and for any added later.
fn render(app: &mut App, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test terminal must build");
    terminal.draw(|frame| ui::draw(frame, app)).expect("draw must succeed");
    assert_ascii_frame(app, width, height);
    terminal
}

/// Draw `app` with ASCII on and assert that every cell is ASCII.
fn assert_ascii_frame(app: &mut App, width: u16, height: u16) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test terminal must build");
    crate::glyphs::set_ascii(true);
    app.invalidate_cache();
    terminal.draw(|frame| ui::draw(frame, app)).expect("draw must succeed");
    let offenders: Vec<String> = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .enumerate()
        .filter(|(_, cell)| !cell.symbol().is_ascii())
        .map(|(index, cell)| format!("{:?} at column {}, row {}", cell.symbol(), index % usize::from(width), index / usize::from(width)))
        .take(5)
        .collect();
    crate::glyphs::set_ascii(false);
    app.invalidate_cache();
    assert!(offenders.is_empty(), "--ascii drew non-ASCII cells: {offenders:?}\n{}", terminal.backend());
}

#[test]
fn snapshot_inspect_summary_80x24() {
    let mut app = inspect_app();
    insta::assert_snapshot!(render(&mut app, 80, 24).backend());
}

#[test]
fn snapshot_inspect_variables_80x24() {
    let mut app = inspect_app();
    app.set_section(Section::Variables);
    insta::assert_snapshot!(render(&mut app, 80, 24).backend());
}

#[test]
fn snapshot_diff_summary_80x24() {
    let mut app = diff_app();
    insta::assert_snapshot!(render(&mut app, 80, 24).backend());
}

#[test]
fn snapshot_diff_constraints_80x24() {
    let mut app = diff_app();
    app.set_section(Section::Constraints);
    insta::assert_snapshot!(render(&mut app, 80, 24).backend());
}

#[test]
fn snapshot_diff_constraints_delta_sort_80x24() {
    let mut app = diff_app();
    app.set_section(Section::Constraints);
    app.cycle_sort_mode();
    insta::assert_snapshot!(render(&mut app, 80, 24).backend());
}

#[test]
fn snapshot_diff_constraints_filtered_80x24() {
    let mut app = diff_app();
    app.set_section(Section::Constraints);
    app.set_filter(crate::state::DiffFilter::Modified);
    insta::assert_snapshot!(render(&mut app, 80, 24).backend());
}

#[test]
fn snapshot_diff_empty_detail_cheatsheet_80x24() {
    let mut app = diff_app();
    // Variables carry no changes in the test models, so the list is empty and
    // the detail panel shows the cheat sheet.
    app.set_section(Section::Variables);
    insta::assert_snapshot!(render(&mut app, 80, 24).backend());
}

#[test]
fn snapshot_help_overlay_80x24() {
    let mut app = inspect_app();
    app.show_help = true;
    insta::assert_snapshot!(render(&mut app, 80, 24).backend());
}

/// The scrim behind a modal: content outside the overlay keeps its symbols but
/// loses its colours, so the overlay is unmistakably the layer in front.
#[test]
fn help_overlay_dims_the_screen_behind_it() {
    let mut app = inspect_app();
    app.show_help = true;
    // Wide enough that the help pane floats rather than filling the frame.
    let terminal = render(&mut app, 140, 44);
    // The sidebar's left border, well outside the centred overlay.
    let cell = terminal.backend().buffer().cell((0, 3)).expect("cell inside the buffer");
    assert_eq!(cell.symbol(), "\u{2502}", "the border symbol survives the scrim");
    assert_eq!(cell.fg, crate::theme::theme().border, "the scrim flattens colour behind the overlay");
}

#[test]
fn snapshot_too_small_terminal_40x10() {
    let mut app = inspect_app();
    insta::assert_snapshot!(render(&mut app, 40, 10).backend());
}

#[test]
fn snapshot_presolve_picker_100x30() {
    let mut app = inspect_app();
    app.presolve_cursor = Some(0);
    insta::assert_snapshot!(render(&mut app, 100, 30).backend());
}

#[test]
fn snapshot_diagnostics_pane_120x40() {
    let mut app = inspect_app();
    // No solve: exercises the "no solve recorded yet" path and the structural
    // tables, which need no solver to populate.
    let diagnostics = crate::diagnostics::analyse(&app.problem1, None);
    let lines = crate::widgets::diagnostics::build_lines(&diagnostics);
    app.diagnostics = Some(crate::state::ScrollPane { lines, scroll: 0, export: None });
    insta::assert_snapshot!(render(&mut app, 120, 40).backend());
}

#[test]
fn snapshot_presolve_log_pane_120x40() {
    let mut app = inspect_app_from(REDUCIBLE_LP);
    let (_, mut stats) = crate::presolve::presolve(&app.problem1, crate::presolve::DEFAULT_RULES);
    // The headline carries the wall-clock time; a snapshot cannot.
    stats.duration = std::time::Duration::ZERO;
    let lines = crate::widgets::presolve::log_lines(&stats);
    app.presolve_log = Some(crate::state::ScrollPane { lines, scroll: 0, export: Some(("presolve_log.txt", stats.log_text())) });
    insta::assert_snapshot!(render(&mut app, 120, 40).backend());
}

#[test]
fn snapshot_highs_presolve_pane_120x40() {
    let mut app = inspect_app_from(REDUCIBLE_LP);
    let mut report = crate::highs_presolve::highs_presolve(&app.problem1).expect("a plain LP presolves");
    // The headline carries the wall-clock time; a snapshot cannot.
    report.duration = std::time::Duration::ZERO;
    let lines = crate::widgets::presolve::highs_log_lines(&report);
    app.presolve_log =
        Some(crate::state::ScrollPane { lines, scroll: 0, export: Some(("highs_presolve.txt", crate::highs_presolve::log_text(&report))) });
    insta::assert_snapshot!(render(&mut app, 120, 40).backend());
}

/// The solve-profile pane, built from a fixed table rather than a real sweep:
/// wall-clock times cannot be snapshotted, and the point here is the layout.
#[test]
fn snapshot_solve_profile_pane_120x40() {
    use std::time::Duration;

    use crate::profile::{Measurement, Profile, Run};

    let measurement = |status: &str, total_ms: u64, solve_ms: u64, iterations, objective, differs| Measurement {
        status: status.to_owned(),
        objective,
        solve_time: Duration::from_millis(solve_ms),
        total_time: Duration::from_millis(total_ms),
        iterations,
        differs,
    };

    let mut app = inspect_app_from(REDUCIBLE_LP);
    let (_, mut rewrite) = crate::presolve::presolve(&app.problem1, crate::presolve::DEFAULT_RULES);
    rewrite.duration = Duration::ZERO;

    let profile = Profile {
        runs: vec![
            Run { label: "default", outcome: Ok(measurement("Optimal", 41, 38, Some(312), Some(190.0), false)) },
            Run { label: "presolve off", outcome: Ok(measurement("Optimal", 118, 115, Some(904), Some(190.0), false)) },
            Run { label: "simplex dual", outcome: Ok(measurement("Optimal", 38, 35, Some(298), Some(190.0), false)) },
            // A row that stopped early, and a row that disagreed: both must be
            // visibly excluded from the "fastest" verdict.
            Run { label: "simplex primal", outcome: Ok(measurement("ReachedTimeLimit", 12, 10, None, None, true)) },
            Run { label: "ipm", outcome: Err("HiGHS rejected `solver = ipm`".to_owned()) },
            Run { label: "local presolve", outcome: Ok(measurement("Optimal", 29, 21, Some(201), Some(190.0), false)) },
        ],
        baseline: Some(190.0),
        fastest: Some(5),
        rewrite: Some(rewrite),
        budget: Duration::from_secs(10),
        duration: Duration::from_millis(238),
    };

    app.analysis = crate::state::AnalysisState::Done {
        label: "Solve profile",
        pane: crate::state::ScrollPane {
            lines: crate::widgets::profile::build_lines(&profile),
            scroll: 0,
            export: Some(("solve_profile.txt", crate::widgets::profile::export_text(&profile))),
        },
    };
    insta::assert_snapshot!(render(&mut app, 120, 40).backend());
}

/// An LP with nothing stopping `x` from growing: the pane must name it.
const UNBOUNDED_LP: &str = "max\nobj: 3 x + 2 y\nst\nc1: y <= 4\nend\n";

#[test]
fn snapshot_unbounded_ray_pane_120x40() {
    let mut app = inspect_app_from(UNBOUNDED_LP);
    let mut report = crate::highs_query::unbounded_ray(&app.problem1).expect("an unbounded LP must diagnose");
    // The footer carries the wall-clock time; a snapshot cannot.
    report.duration = std::time::Duration::ZERO;
    app.analysis = crate::state::AnalysisState::Done {
        label: "Unbounded ray",
        pane: crate::state::ScrollPane {
            lines: crate::widgets::highs_query::ray_lines(&report),
            scroll: 0,
            export: Some(("unbounded_ray.txt", crate::widgets::highs_query::ray_export(&report))),
        },
    };
    insta::assert_snapshot!(render(&mut app, 120, 40).backend());
}

/// Two rows that cannot both hold, with a third that can: the IIS must name
/// the first two and leave the third out.
pub(crate) const INFEASIBLE_LP: &str = "min\nobj: x + y\nst\nc1: x >= 5\nc2: x <= 3\nc3: y >= 1\nend\n";

#[test]
fn snapshot_iis_pane_120x40() {
    let mut app = inspect_app_from(INFEASIBLE_LP);
    let mut report = crate::highs_query::iis(&app.problem1).expect("an infeasible LP must yield an IIS");
    // The footer carries the wall-clock time; a snapshot cannot.
    report.duration = std::time::Duration::ZERO;
    app.analysis = crate::state::AnalysisState::Done {
        label: "Irreducible infeasible subsystem",
        pane: crate::state::ScrollPane {
            lines: crate::widgets::highs_query::iis_lines(&report),
            scroll: 0,
            export: Some(("iis.txt", crate::widgets::highs_query::iis_export(&report))),
        },
    };
    insta::assert_snapshot!(render(&mut app, 120, 40).backend());
}

#[test]
fn snapshot_ranging_pane_120x40() {
    let mut app = inspect_app_from(BASE_LP);
    let mut report = crate::highs_query::ranging(&app.problem1).expect("an optimal LP must range");
    // The footer carries the wall-clock time; a snapshot cannot.
    report.duration = std::time::Duration::ZERO;
    // Pin the selected-entry block too, which is the half that depends on the
    // sidebar rather than on the solver.
    let lines = crate::widgets::highs_query::ranging_lines(&report, Some("c1"));
    app.analysis = crate::state::AnalysisState::Done {
        label: "Ranging",
        pane: crate::state::ScrollPane {
            lines,
            scroll: 0,
            export: Some(("ranging.txt", crate::widgets::highs_query::ranging_export(&report))),
        },
    };
    insta::assert_snapshot!(render(&mut app, 120, 40).backend());
}

/// The clipboard yank is derived from the same lines the widgets draw, by
/// stripping their styles. Snapshot the plain text so a change to either the
/// panel layout or the flattening shows up here.
#[test]
fn snapshot_yank_constraint_detail_plain() {
    let mut app = diff_app();
    app.set_section(Section::Constraints);
    let text = crate::detail_text::render_detail_plain(&app).expect("a constraint is selected");
    insta::assert_snapshot!(text);
}

/// Summary yanks the pre-built summary panel lines rather than a parallel
/// text renderer; this pins that they still carry the counts table.
#[test]
fn snapshot_yank_summary_plain() {
    let mut app = diff_app();
    app.set_section(Section::Summary);
    let text = crate::detail_text::render_detail_plain(&app).expect("summary always yields text");
    insta::assert_snapshot!(text);
}

/// Whether the rendered frame contains `needle`.
fn frame_contains(terminal: &Terminal<TestBackend>, needle: &str) -> bool {
    let text: String = terminal.backend().buffer().content().iter().map(ratatui::buffer::Cell::symbol).collect();
    text.contains(needle)
}

/// Regression: the shared divider was drawn in the sidebar's unfocused style
/// over the focused detail border, and the sidebar's scrollbar sat on it.
#[test]
fn the_divider_takes_the_focused_style_and_the_scrollbar_stays_inside() {
    let rows: Vec<String> = (0..60).map(|i| format!("c{i}: x + y >= {i}")).collect();
    let rows = rows.join("\n") + "\n";
    let mut app = inspect_app_from(&format!("min\nobj: x + y\nst\n{rows}end\n"));
    app.set_section(Section::Constraints);
    app.focus = crate::state::Focus::Detail;
    let terminal = render(&mut app, 80, 24);
    let divider_x = app.layout.detail.x;
    let buffer = terminal.backend().buffer();
    let focused = crate::widgets::focus_border_style(crate::state::Focus::Detail, crate::state::Focus::Detail).fg;
    for y in 2..22 {
        let cell = &buffer[(divider_x, y)];
        assert_eq!(cell.symbol(), "\u{2502}", "the divider is unbroken at row {y}");
        assert_eq!(Some(cell.fg), focused, "the divider carries the focused style at row {y}");
    }
    let thumb = (2..22).any(|y| buffer[(divider_x - 1, y)].symbol() == "\u{2503}");
    assert!(thumb, "the sidebar scrollbar runs inside its border");
}

/// A report pane taller than the screen shows where in it the reader is.
#[test]
fn a_long_report_pane_has_a_scrollbar() {
    let mut app = inspect_app();
    let lines = (0..200).map(|i| ratatui::text::Line::from(format!("line {i}"))).collect();
    app.diagnostics = Some(crate::state::ScrollPane { lines, scroll: 50, export: None });
    let terminal = render(&mut app, 80, 24);
    let buffer = terminal.backend().buffer();
    let thumb = (0..24).any(|y| buffer[(79, y)].symbol() == "\u{2503}");
    assert!(thumb, "the pane's right edge carries the scrollbar thumb");
    assert!(frame_contains(&terminal, "line 50"), "the pane draws from its offset");
}

/// The narrowest supported width: the tab bar compacts rather than pushing
/// the active tab off the end.
#[test]
fn snapshot_diff_objectives_64x20() {
    let mut app = diff_app();
    app.set_section(Section::Objectives);
    let terminal = render(&mut app, 64, 20);
    let tab_bar: String = (0..64).map(|x| terminal.backend().buffer()[(x, 0)].symbol().to_owned()).collect();
    assert!(tab_bar.contains("Objs"), "the active tab must be visible: {tab_bar:?}");
    insta::assert_snapshot!(terminal.backend());
}

/// Regression: at narrow widths the side-by-side coefficient values were
/// clipped (`41.19926` drawn as `41.19`) and the change badge fell off the end.
#[test]
fn narrow_side_by_side_values_are_rounded_and_keep_their_badge() {
    let mut app = diff_app_from(
        "min\nobj: x\nst\nc1: 41.19926 long_variable_name_x + y >= 2\nend\n",
        "min\nobj: x\nst\nc1: 41.29926 long_variable_name_x + y >= 2\nend\n",
    );
    app.set_section(Section::Constraints);
    let terminal = render(&mut app, 64, 20);
    assert!(!frame_contains(&terminal, "41.19 "), "a value must never be clipped mid-digit");
    assert!(frame_contains(&terminal, "[~]"), "the change badge must stay in view");
}

/// Regression: the side-by-side view kept its header chunk at full height after
/// the header had scrolled away, so the last coefficient rows — as many as the
/// header had lines — could never be scrolled into view.
#[test]
fn side_by_side_last_coefficient_is_reachable_at_full_scroll() {
    let terms = |scale: f64| (0..60).map(|i| format!("{} v{i:02}", f64::from(i) * scale + 1.0)).collect::<Vec<_>>().join(" + ");
    let mut app = diff_app_from(
        &format!("min\nobj: v00\nst\nc1: {} >= 2\nend\n", terms(1.0)),
        &format!("min\nobj: v00\nst\nc1: {} >= 2\nend\n", terms(2.0)),
    );
    app.set_section(Section::Constraints);
    render(&mut app, 100, 30);
    app.detail_scroll = app.max_detail_scroll();
    let terminal = render(&mut app, 100, 30);
    assert!(frame_contains(&terminal, "v59"), "the last coefficient must be visible at maximum scroll");
}

/// Regression: the detail scroll offset was a `u16`, so nothing past line
/// 65,535 of a panel could ever be shown.
#[test]
fn detail_rows_past_line_65535_are_reachable() {
    const TERMS: u32 = 70_000;
    let terms = |scale: u32| (0..TERMS).map(|i| format!("{} v{i:05}", i % 7 * scale + 1)).collect::<Vec<_>>().join(" + ");
    let last = format!("v{:05}", TERMS - 1);

    let mut app = inspect_app_from(&format!("min\nobj: {}\nst\nc1: v00000 >= 1\nend\n", terms(1)));
    app.set_section(Section::Objectives);
    render(&mut app, 100, 30);
    assert!(app.max_detail_scroll() > usize::from(u16::MAX), "fixture: the panel is taller than a u16 can scroll");
    app.detail_scroll = app.max_detail_scroll();
    assert!(frame_contains(&render(&mut app, 100, 30), &last), "the last inspect row must be visible at maximum scroll");

    // The side-by-side view of a modified constraint.
    let mut app = diff_app_from(
        &format!("min\nobj: v00000\nst\nc1: {} >= 2\nend\n", terms(1)),
        &format!("min\nobj: v00000\nst\nc1: {} >= 2\nend\n", terms(2)),
    );
    app.set_section(Section::Constraints);
    render(&mut app, 100, 30);
    app.detail_scroll = app.max_detail_scroll();
    assert!(frame_contains(&render(&mut app, 100, 30), &last), "the last side-by-side row must be visible at maximum scroll");
}

/// The solve tables size their columns when built, so a resize must rebuild them.
#[test]
fn a_resize_refits_the_solve_tables() {
    let mut app = diff_app();
    let result = crate::solver::solve_problem(&app.problem1).expect("base solves");
    app.solver.render_cache = crate::app::SolveRenderCache::Single(crate::widgets::solve::build_single_solve_cache(&result, 20));
    app.solver.state = crate::state::SolveState::Done(Box::new(result));
    render(&mut app, 80, 24);
    assert_eq!(app.solver.cache_width, crate::app::App::solve_inner_width_for(80));
    render(&mut app, 120, 40);
    assert_eq!(app.solver.cache_width, crate::app::App::solve_inner_width_for(120), "a wider terminal rebuilds the cache");
}

/// Regression: `j` grew the solve overlay's scroll offset without bound, so
/// over-scrolling left a blank pane that `k` had to climb back out of.
#[test]
fn solve_overlay_scroll_is_clamped_to_its_content() {
    let mut app = diff_app();
    let result1 = crate::solver::solve_problem(&app.problem1).expect("base solves");
    let result2 = crate::solver::solve_problem(&app.problem2).expect("changed solves");

    let cache = crate::widgets::solve::build_single_solve_cache(&result1, 78);
    // The tab bar and a blank line, then the summary tab's lines.
    let summary_lines = 2 + cache[0].len();
    app.solver.render_cache = crate::app::SolveRenderCache::Single(cache);
    app.solver.state = crate::state::SolveState::Done(Box::new(result1.clone()));
    app.solver.view.scroll = [usize::MAX; 5];
    let terminal = render(&mut app, 80, 24);
    // 24 rows, less the status bar and the overlay's two borders.
    let visible = 24 - 1 - 2;
    assert_eq!(app.solver.view.scroll[0], summary_lines.saturating_sub(visible), "the clamp lands the last line on the bottom row");
    assert!(frame_contains(&terminal, "Esc:close"), "the overlay's keys are in the status bar");

    let diff = crate::solver::diff_results("a.lp".to_owned(), "b.lp".to_owned(), result1, result2, 0.0);
    app.solver.render_cache = crate::widgets::solve::build_diff_solve_cache(&diff, 78);
    app.solver.state = crate::state::SolveState::DoneBoth(Box::new(diff));
    app.solver.view.tab = crate::state::SolveTab::Variables;
    let variables = app.solver.view.tab.index();
    app.solver.view.scroll[variables] = usize::MAX;
    let terminal = render(&mut app, 80, 24);
    assert!(app.solver.view.scroll[variables] < usize::MAX, "the comparison offset must be written back clamped");
    assert!(frame_contains(&terminal, "Esc:close"), "the comparison's way out is in the status bar");
}

#[cfg(feature = "editor")]
#[test]
fn snapshot_source_view_80x24() {
    let mut app = inspect_app();
    app.handle_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char('3')));
    app.handle_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char('v')));
    insta::assert_snapshot!(render(&mut app, 80, 24).backend());
}

fn press(app: &mut App, keys: &str) {
    for c in keys.chars() {
        app.handle_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char(c)));
    }
}

#[test]
fn snapshot_identical_files_summary_100x30() {
    let mut app = diff_app_from(BASE_LP, BASE_LP);
    let terminal = render(&mut app, 100, 30);
    assert!(frame_contains(&terminal, "No differences: 5 entries compared"), "the summary says the files match");
    insta::assert_snapshot!(terminal.backend());
}

#[test]
fn snapshot_identical_files_constraints_100x30() {
    let mut app = diff_app_from(BASE_LP, BASE_LP);
    app.set_section(Section::Constraints);
    let terminal = render(&mut app, 100, 30);
    insta::assert_snapshot!(terminal.backend());
    assert!(frame_contains(&terminal, "No changes (2"), "an empty list of an unchanged section says nothing changed");
    assert!(!frame_contains(&terminal, "Filtered out"));
}

#[test]
fn a_filter_that_hides_changes_still_says_filtered_out() {
    let mut app = diff_app();
    app.set_section(Section::Constraints);
    app.set_filter(crate::state::DiffFilter::Renamed);
    let terminal = render(&mut app, 100, 30);
    assert!(frame_contains(&terminal, "Filtered out"));
}

#[test]
fn snapshot_search_without_results_in_diff_mode_100x30() {
    let mut app = diff_app_from(BASE_LP, BASE_LP);
    press(&mut app, "/c1");
    let terminal = render(&mut app, 100, 30);
    insta::assert_snapshot!(terminal.backend());
    assert!(frame_contains(&terminal, "No changed entry matches"));
}

const BASE_MPS: &str = "NAME T\nROWS\n N OBJ\n G C1\nCOLUMNS\n    X  OBJ  2  C1  1\n    Y  OBJ  3  C1  1\nRHS\n    RHS  C1  2\nBOUNDS\n UP BND X 10\n UP BND Y 10\nENDATA\n";

#[test]
fn snapshot_raw_view_of_an_mps_entry_80x24() {
    let mut app = diff_app_from_format(BASE_MPS, &BASE_MPS.replace("C1  2", "C1  3"), true);
    app.set_section(Section::Constraints);
    press(&mut app, "r");
    let terminal = render(&mut app, 80, 24);
    insta::assert_snapshot!(terminal.backend());
    assert!(frame_contains(&terminal, "LP files only"), "an MPS side is not reported as absent");
    assert!(!frame_contains(&terminal, "Not present"));
}

// The help text lists the source editor's keys only when it is built in, so
// its snapshots are taken without the feature.
#[cfg(not(feature = "editor"))]
#[test]
fn snapshot_diff_help_100x50() {
    let mut app = diff_app();
    app.show_help = true;
    insta::assert_snapshot!(render(&mut app, 100, 50).backend());
}

#[cfg(not(feature = "editor"))]
#[test]
fn snapshot_diff_help_scrolled_to_view_and_analyses_80x24() {
    let mut app = diff_app();
    app.show_help = true;
    app.help_scroll = 19;
    insta::assert_snapshot!(render(&mut app, 80, 24).backend());
}

#[cfg(not(feature = "editor"))]
#[test]
fn snapshot_inspect_help_narrow_62x40() {
    let mut app = inspect_app();
    app.show_help = true;
    insta::assert_snapshot!(render(&mut app, 62, 40).backend());
}

#[test]
fn snapshot_minimum_terminal_60x15() {
    let mut app = diff_app();
    app.set_section(Section::Constraints);
    insta::assert_snapshot!(render(&mut app, 60, 15).backend());
}

/// The MIP probe's heuristic reading, with a verdict far longer than a line:
/// it must wrap with a hanging indent instead of running off the pane.
fn probe_app(verdict: &str) -> App {
    let mut app = inspect_app_from(
        "Minimize\n obj: 100 y1 + 100 y2 + x1 + x2\nSubject To\n demand: x1 + x2 >= 50\n link1: x1 - 1000 y1 <= 0\n link2: x2 - 1000 y2 <= 0\nBinary\n y1 y2\nEnd\n",
    );
    let solver = lp_highs::protocol::SolverId { name: "HiGHS".to_owned(), version: "test".to_owned(), helper: "test".to_owned() };
    let mut outcome = lp_highs::probe::probe_problem(
        &app.problem1,
        &lp_highs::probe::ProbeParams::default(),
        solver,
        &std::sync::atomic::AtomicBool::new(false),
        &mut |_| {},
    )
    .expect("the fixture probes");
    // Wall-clock times and the version cannot be snapshotted.
    outcome.timings = lp_highs::protocol::ProbeTimings::default();
    outcome.verdicts = vec![lp_highs::protocol::ProbeVerdict {
        code: lp_highs::protocol::VerdictCode::WeakBound,
        certainty: lp_highs::protocol::Certainty::Heuristic,
        message: verdict.to_owned(),
    }];
    app.analysis = crate::state::AnalysisState::Done {
        label: "MIP probe",
        pane: crate::state::ScrollPane { lines: crate::widgets::probe::build_lines(&outcome), scroll: 0, export: None },
    };
    app
}

const LONG_VERDICT: &str = "check each M against the largest value its variable can really take: the relaxation bound is far below the incumbent, which is what a loose big-M link between an indicator and a continuous variable looks like";

#[test]
fn snapshot_probe_long_verdict_wraps_narrow_80x30() {
    let mut app = probe_app(LONG_VERDICT);
    insta::assert_snapshot!(render(&mut app, 80, 30).backend());
}

#[test]
fn snapshot_probe_long_verdict_wraps_wide_160x30() {
    let mut app = probe_app(LONG_VERDICT);
    insta::assert_snapshot!(render(&mut app, 160, 30).backend());
}

/// A solve result over variables `x`, `y`, `z` and rows `r1`, `r2` (one
/// dropped from the second result), with the given values and reduced costs.
fn solve_result(values: [f64; 3], reduced_costs: [f64; 3], rows: &[&str]) -> crate::solver::SolveResult {
    let named = |data: [f64; 3]| ["x", "y", "z"].iter().zip(data).map(|(name, value)| ((*name).to_owned(), value)).collect::<Vec<_>>();
    crate::solver::SolveResult {
        status: "Optimal".to_owned(),
        objective_value: Some(values.iter().sum()),
        variables: named(values),
        reduced_costs: named(reduced_costs),
        shadow_prices: rows.iter().map(|name| ((*name).to_owned(), 1.0)).collect(),
        row_values: rows.iter().map(|name| ((*name).to_owned(), 2.0)).collect(),
        build_time: std::time::Duration::ZERO,
        solve_time: std::time::Duration::ZERO,
        extract_time: std::time::Duration::ZERO,
        solver_log: String::new(),
        skipped_sos: 0,
    }
}

/// An app showing a solve comparison on `tab`: `x` moves in value, `y` only in
/// reduced cost (so the Variables tab must not flag it), and row `r2` is gone.
pub(crate) fn solve_comparison_app(tab: crate::state::SolveTab) -> App {
    let mut app = inspect_app();
    let r1 = solve_result([1.0, 2.0, 3.0], [0.0, 0.0, 0.0], &["r1", "r2"]);
    let r2 = solve_result([4.0, 2.0, 3.0], [0.0, 5.0, 0.0], &["r1"]);
    let diff = crate::solver::diff_results("a.lp".to_owned(), "b.lp".to_owned(), r1, r2, 1e-4);
    app.solver.state = crate::state::SolveState::DoneBoth(Box::new(diff));
    app.solver.view.tab = tab;
    app.rebuild_solve_cache();
    app
}

#[test]
fn snapshot_solve_comparison_summary_100x30() {
    let mut app = solve_comparison_app(crate::state::SolveTab::Summary);
    insta::assert_snapshot!(render(&mut app, 100, 30).backend());
}

#[test]
fn snapshot_solve_comparison_variables_ignores_a_reduced_cost_only_change_100x30() {
    let mut app = solve_comparison_app(crate::state::SolveTab::Variables);
    insta::assert_snapshot!(render(&mut app, 100, 30).backend());
}

#[test]
fn the_search_preview_does_not_advertise_the_raw_view_key() {
    let count = |terminal: &Terminal<TestBackend>| {
        let text: String = terminal.backend().buffer().content().iter().map(ratatui::buffer::Cell::symbol).collect();
        text.matches("r:raw").count()
    };
    let mut app = diff_app();
    app.set_section(Section::Constraints);
    assert_eq!(count(&render(&mut app, 100, 30)), 2, "the main panel's title and the status bar advertise it");

    press(&mut app, "/c1");
    let terminal = render(&mut app, 100, 30);
    // The main panel's title still shows around the pop-up; the preview's must not add a second.
    assert_eq!(count(&terminal), 1, "in the pop-up `r` types into the query");
    assert!(!frame_contains(&terminal, "(0)"), "the raw fuzzy score is not shown");
}

#[test]
fn the_raw_view_colours_the_words_that_changed() {
    let mut app = diff_app();
    app.set_section(Section::Constraints);
    press(&mut app, "r");
    let terminal = render(&mut app, 100, 24);
    let buffer = terminal.backend().buffer();
    let theme = crate::theme::theme();
    // c1: `x + y >= 2` becomes `x + y >= 3`. The first row of the raw text is the
    // one holding both versions (`c1:` twice, once per column).
    let row = (0..buffer.area.height)
        .find(|&y| (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect::<String>().matches("c1:").count() == 2)
        .expect("both columns show c1");
    let cells: Vec<_> = (0..buffer.area.width).map(|x| &buffer[(x, row)]).collect();
    let digit_after_operator = |from: usize, to: usize| {
        let at = (from..to).find(|&x| cells[x].symbol() == ">" && cells[x + 1].symbol() == "=").expect("the operator is drawn") + 3;
        cells[at]
    };
    // The last two verticals on the row are the columns' divider and the panel's right border.
    let verticals: Vec<usize> = (0..cells.len()).filter(|&x| cells[x].symbol() == "\u{2502}").collect();
    let split = verticals[verticals.len() - 2];
    let old = digit_after_operator(0, split);
    assert_eq!((old.symbol(), old.fg), ("2", theme.removed), "the old value is in the removal colour");
    let new = digit_after_operator(split, cells.len() - 2);
    assert_eq!((new.symbol(), new.fg), ("3", theme.added), "the new value is in the addition colour");
    // The first `c` right of the sidebar is the left column's `c1:`.
    let name = cells[verticals[1]..].iter().find(|cell| cell.symbol() == "c").expect("the entry name is drawn");
    assert_eq!(name.fg, theme.text, "unchanged words stay plain");
}
