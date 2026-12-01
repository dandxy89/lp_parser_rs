//! Render-path benchmarks: one frame of the detail pane and friends against a
//! `TestBackend`, on models large enough that per-frame work proportional to
//! the model (rather than to the viewport) shows up.
//!
//! `lp_diff` is a binary crate, so there is no library to link against: the
//! crate's modules are compiled into this benchmark directly, with the one
//! crate-root item they use (`disconnected`) restated below.

#![expect(dead_code, unused_imports)]

#[path = "../src/app.rs"]
mod app;
#[path = "../src/cli_output.rs"]
mod cli_output;
#[path = "../src/clipboard.rs"]
mod clipboard;
#[path = "../src/detail_model.rs"]
mod detail_model;
#[path = "../src/detail_text.rs"]
mod detail_text;
#[path = "../src/diagnostics.rs"]
mod diagnostics;
#[path = "../src/diff_model.rs"]
mod diff_model;
#[cfg(feature = "editor")]
#[path = "../src/editor.rs"]
mod editor;
#[cfg(feature = "editor")]
#[path = "../src/editor_mps.rs"]
mod editor_mps;
#[path = "../src/event.rs"]
mod event;
#[path = "../src/export.rs"]
mod export;
#[path = "../src/format.rs"]
mod format;
#[path = "../src/glyphs.rs"]
mod glyphs;
#[path = "../src/highs_presolve.rs"]
mod highs_presolve;
#[path = "../src/highs_query.rs"]
mod highs_query;
#[path = "../src/input.rs"]
mod input;
#[path = "../src/inspect_model.rs"]
mod inspect_model;
#[path = "../src/parse.rs"]
mod parse;
#[path = "../src/presolve.rs"]
mod presolve;
#[path = "../src/profile.rs"]
mod profile;
#[path = "../src/search.rs"]
mod search;
// `clippy --all-targets` checks this target with `cfg(test)`, where the
// modules' own tests need their shared fixtures.
#[cfg(test)]
#[path = "../src/snapshot_tests.rs"]
mod snapshot_tests;
#[path = "../src/solver.rs"]
mod solver;
#[path = "../src/state.rs"]
mod state;
#[path = "../src/theme.rs"]
mod theme;
#[path = "../src/ui.rs"]
mod ui;
#[path = "../src/watch.rs"]
mod watch;
#[path = "../src/widgets/mod.rs"]
mod widgets;

use std::fmt::Write as _;
use std::hint::black_box;
use std::path::PathBuf;
use std::sync::Arc;

use criterion::{Criterion, criterion_group, criterion_main};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::style::Style;

use crate::app::App;
use crate::diff_model::{DiffInput, DiffOptions, build_diff_report};
use crate::state::Section;

/// The crate root's `disconnected`, which the modules above call. The worker
/// panic hook lives in `main`, so there is never a recorded panic to name.
pub(crate) fn disconnected(what: &str) -> String {
    format!("{what} thread disconnected")
}

/// Terms in the large objective and constraint.
const TERMS: u32 = 200_000;
const WIDTH: u16 = 120;
const HEIGHT: u16 = 40;

/// An LP whose objective and single constraint each carry `TERMS` terms, with
/// every coefficient scaled by `scale` so two models differ everywhere.
fn big_lp(objective: &str, scale: f64) -> String {
    let mut text = format!("Minimize\n {objective}: ");
    for i in 0..TERMS {
        let sep = if i == 0 { "" } else { " + " };
        write!(text, "{sep}{} x{i:06}", f64::from(i % 97) * scale + 1.0).expect("writing to a String cannot fail");
    }
    text.push_str("\nSubject To\n c1: ");
    for i in 0..TERMS {
        let sep = if i == 0 { "" } else { " + " };
        write!(text, "{sep}{} x{i:06}", f64::from(i % 89) * scale + 1.0).expect("writing to a String cannot fail");
    }
    text.push_str(" >= 1\nEnd\n");
    text
}

fn inspect_app(source: &str) -> App {
    let (problem, analysis, line_map, raw_text) = parse::parse_text(source, false, "big.lp").expect("bench LP must parse");
    let report = inspect_model::build_inspect_report("big.lp", &problem, &line_map, analysis);
    let problem = Arc::new(problem);
    App::new_inspect(report, PathBuf::from("big.lp"), Arc::clone(&problem), raw_text.into(), line_map)
}

fn diff_app(base: &str, changed: &str) -> App {
    let (problem1, analysis1, line_map1, raw_text1) = parse::parse_text(base, false, "a.lp").expect("base LP must parse");
    let (problem2, analysis2, line_map2, raw_text2) = parse::parse_text(changed, false, "b.lp").expect("changed LP must parse");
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

/// Draw one full frame of `app`.
fn draw(terminal: &mut Terminal<TestBackend>, app: &mut App) {
    terminal.draw(|frame| ui::draw(frame, app)).expect("draw must succeed");
}

fn bench_detail(c: &mut Criterion) {
    let mut group = c.benchmark_group("detail");
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("test terminal must build");

    // Inspect mode: every entry is a single-model view.
    let mut app = inspect_app(&big_lp("obj", 1.0));
    for (section, label) in [(Section::Objectives, "inspect_objective_200k"), (Section::Constraints, "inspect_constraint_200k")] {
        app.set_section(section);
        draw(&mut terminal, &mut app);
        group.bench_function(label, |b| b.iter(|| draw(black_box(&mut terminal), black_box(&mut app))));
        app.detail_scroll = 30_000;
        group.bench_function(format!("{label}_scrolled"), |b| b.iter(|| draw(black_box(&mut terminal), black_box(&mut app))));
    }

    // Diff mode, objective only on one side: an added and a removed entry.
    let mut app = diff_app(&big_lp("old_obj", 1.0), &big_lp("new_obj", 1.0));
    app.set_section(Section::Objectives);
    draw(&mut terminal, &mut app);
    group.bench_function("diff_objective_removed_200k", |b| b.iter(|| draw(black_box(&mut terminal), black_box(&mut app))));

    // Diff mode, modified everywhere: the windowed unified and side-by-side views.
    let mut app = diff_app(&big_lp("obj", 1.0), &big_lp("obj", 2.0));
    for (section, label) in [(Section::Objectives, "diff_objective_modified_200k"), (Section::Constraints, "diff_constraint_modified_200k")]
    {
        app.set_section(section);
        draw(&mut terminal, &mut app);
        group.bench_function(label, |b| b.iter(|| draw(black_box(&mut terminal), black_box(&mut app))));
    }
    group.finish();
}

/// Searching, and opening a list, on a model of about a million entries
/// (700,000 variables and 300,000 constraints).
fn bench_search(c: &mut Criterion) {
    use std::time::{Duration, Instant};

    let mut app = inspect_app(&big_model(700_000, 300_000));
    eprintln!("search bench haystack: {} entries", app.search_haystack.len());
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("test terminal must build");

    // The first time a section is shown: its list is built.
    let mut group = c.benchmark_group("section");
    group.sample_size(10);
    group.bench_function("first_visit_1m", |b| {
        b.iter_custom(|iterations| {
            let mut total = Duration::ZERO;
            for _ in 0..iterations {
                app.set_section(Section::Summary);
                app.invalidate_cache();
                let start = Instant::now();
                app.set_section(Section::Variables);
                draw(&mut terminal, &mut app);
                total += start.elapsed();
            }
            total
        });
    });
    group.finish();

    let mut group = c.benchmark_group("search");
    group.sample_size(10);
    app.search_popup.visible = true;
    let set = |app: &mut App, query: &str| {
        app.search_popup.query = tui_input::Input::new(query.to_owned());
        app.recompute_search_popup();
    };
    // One more character on a query the previous keystroke already answered.
    group.bench_function("fuzzy_keystroke_1m", |b| {
        b.iter_custom(|iterations| {
            let mut total = Duration::ZERO;
            for _ in 0..iterations {
                set(&mut app, "plant00");
                let start = Instant::now();
                set(&mut app, "plant000");
                total += start.elapsed();
            }
            total
        });
    });
    // A broad query: "plan" matches every constraint name, so there are 300,000 results.
    group.bench_function("fuzzy_keystroke_broad_1m", |b| {
        b.iter_custom(|iterations| {
            let mut total = Duration::ZERO;
            for _ in 0..iterations {
                set(&mut app, "pla");
                let start = Instant::now();
                set(&mut app, "plan");
                total += start.elapsed();
            }
            total
        });
    });
    // The first `c:` query builds the content buffer for every entry.
    group.bench_function("content_first_build_1m", |b| {
        b.iter_custom(|iterations| {
            let mut total = Duration::ZERO;
            for _ in 0..iterations {
                app.search_content_buffer = Vec::new();
                let start = Instant::now();
                set(&mut app, "c:zzz");
                total += start.elapsed();
            }
            total
        });
    });
    group.finish();
}

/// The raw view of a modified constraint whose text has `RAW_LINES` lines.
fn bench_raw_view(c: &mut Criterion) {
    const RAW_LINES: u32 = 25_000;
    let model = |scale: u32| {
        let mut text = String::from("Minimize\n obj: x0\nSubject To\n big:");
        for i in 0..RAW_LINES {
            write!(text, "\n  + {} x{i:06}", i % 97 * scale + 1).expect("writing to a String cannot fail");
        }
        text.push_str("\n  >= 1\nEnd\n");
        text
    };
    let mut app = diff_app(&model(1), &model(2));
    app.set_section(Section::Constraints);
    app.detail_view = state::DetailView::Raw;
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("test terminal must build");
    draw(&mut terminal, &mut app);
    let mut group = c.benchmark_group("raw_view");
    group.bench_function("modified_25k_lines", |b| b.iter(|| draw(black_box(&mut terminal), black_box(&mut app))));
    app.detail_scroll = 12_000;
    group.bench_function("modified_25k_lines_scrolled", |b| b.iter(|| draw(black_box(&mut terminal), black_box(&mut app))));
    group.finish();
}

/// A report pane of `TERMS` one-line rows.
fn big_pane() -> state::ScrollPane {
    let lines = (0..TERMS).map(|i| ratatui::text::Line::from(format!("  row {i:06}  value {}", f64::from(i) * 0.5))).collect();
    state::ScrollPane { lines, scroll: 0, export: None }
}

fn bench_overlays(c: &mut Criterion) {
    let mut group = c.benchmark_group("overlay");
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("test terminal must build");
    let mut app = inspect_app(&big_lp("obj", 1.0));

    // The search pop-up with an empty query lists every entry.
    app.search_popup.visible = true;
    app.recompute_search_popup();
    assert!(app.search_popup.results.len() > usize::try_from(TERMS).expect("fits"), "every variable is a result");
    draw(&mut terminal, &mut app);
    group.bench_function("search_popup_200k_results", |b| b.iter(|| draw(black_box(&mut terminal), black_box(&mut app))));
    app.search_popup.selected = 100_000;
    group.bench_function("search_popup_200k_results_mid", |b| b.iter(|| draw(black_box(&mut terminal), black_box(&mut app))));
    app.search_popup.visible = false;

    // A finished analysis report and the presolve log: both scroll panes.
    app.analysis = state::AnalysisState::Done { label: "Ranging", pane: big_pane() };
    draw(&mut terminal, &mut app);
    group.bench_function("analysis_pane_200k_lines", |b| b.iter(|| draw(black_box(&mut terminal), black_box(&mut app))));
    app.analysis = state::AnalysisState::Idle;

    app.presolve_log = Some(big_pane());
    draw(&mut terminal, &mut app);
    group.bench_function("presolve_log_200k_lines", |b| b.iter(|| draw(black_box(&mut terminal), black_box(&mut app))));
    group.finish();
}

/// Two LPs with `ROWS` constraints of `WIDTH_TERMS` terms each, every
/// coefficient changed between them, so every constraint is modified.
fn many_modified_rows() -> (String, String) {
    const ROWS: u32 = 50_000;
    const WIDTH_TERMS: u32 = 20;
    let model = |scale: u32| {
        let mut text = String::from("Minimize\n obj: x0\nSubject To\n");
        for row in 0..ROWS {
            write!(text, " r{row:05}: ").expect("writing to a String cannot fail");
            for term in 0..WIDTH_TERMS {
                let sep = if term == 0 { "" } else { " + " };
                let coefficient = (row * 7 + term * scale) % 101 + 1;
                write!(text, "{sep}{coefficient} x{}", (row + term) % 1_000).expect("writing to a String cannot fail");
            }
            text.push_str(" >= 1\n");
        }
        text.push_str("End\n");
        text
    };
    (model(1), model(3))
}

fn bench_sort(c: &mut Criterion) {
    let (base, changed) = many_modified_rows();
    let app = diff_app(&base, &changed);
    let entries = &app.report.constraints.entries;
    let all: Vec<usize> = (0..entries.len()).collect();
    let mut group = c.benchmark_group("sort");
    for (label, relative) in [("constraints_50k_abs_delta", false), ("constraints_50k_rel_delta", true)] {
        group.bench_function(label, |b| {
            b.iter_batched_ref(
                || all.clone(),
                |indices| diff_model::sort_indices_by_delta(black_box(entries), indices, relative),
                criterion::BatchSize::LargeInput,
            );
        });
    }
    group.finish();
}

/// A model of about `vars` variables and `cons` constraints (200,000 and
/// 100,000 make a file of about 20 MB), in the shape of a generated planning model.
fn big_model(vars: u32, cons: u32) -> String {
    let mut text = String::from("Minimize\n obj: ");
    let stride = (vars / 2_000).max(1);
    for i in (0..vars).step_by(stride as usize) {
        let sep = if i == 0 { "" } else { " + " };
        write!(text, "{sep}{} x_{i:07}", i % 13 + 1).expect("writing to a String cannot fail");
    }
    text.push_str("\nSubject To\n");
    for c in 0..cons {
        write!(text, " cap_region{:02}_plant{c:07}: ", c % 50).expect("writing to a String cannot fail");
        for term in 0..8_u32 {
            let sep = if term == 0 { "" } else { " + " };
            let var = c.wrapping_mul(2_654_435_761).wrapping_add(term * 7_919) % vars;
            write!(text, "{sep}{} x_{var:07}", (c + term) % 99 + 1).expect("writing to a String cannot fail");
        }
        writeln!(text, " <= {}", c % 1000 + 1).expect("writing to a String cannot fail");
    }
    text.push_str("Bounds\n");
    for i in 0..vars {
        writeln!(text, " 0 <= x_{i:07} <= {}", 100 + i % 7).expect("writing to a String cannot fail");
    }
    text.push_str("End\n");
    text
}

/// Reloading a 20 MB model in inspect mode: the worker's share (parse, and any
/// report it builds) against the share that blocks the UI thread.
fn bench_reload(c: &mut Criterion) {
    let text = big_model(200_000, 100_000);
    let dir = std::env::temp_dir().join(format!("lp_diff_bench_reload_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir must be creatable");
    let path = dir.join("model.lp");
    std::fs::write(&path, &text).expect("bench model must be writable");

    let mut group = c.benchmark_group("reload");
    group.sample_size(10);
    group.measurement_time(std::time::Duration::from_secs(15));
    group.bench_function("inspect_20mb_worker", |b| {
        b.iter(|| {
            watch::reload_files(black_box(&path), black_box(&path), state::AppMode::Inspect, &DiffOptions::default())
                .expect("the model reloads")
        });
    });
    group.bench_function("inspect_20mb_ui_thread", |b| {
        b.iter_batched(
            || {
                (
                    inspect_app(&text),
                    *watch::reload_files(&path, &path, state::AppMode::Inspect, &DiffOptions::default()).expect("the model reloads"),
                )
            },
            |(mut app, reloaded)| app.install_reload(reloaded),
            criterion::BatchSize::PerIteration,
        );
    });
    group.finish();
    std::fs::remove_dir_all(&dir).expect("temp dir must be removable");
}

/// The source editor on a model over the plain-text limit: opening it, one
/// keystroke, and a keystroke followed by waiting for the semantic pass to settle.
#[cfg(feature = "editor")]
fn bench_editor(c: &mut Criterion) {
    use crossterm::event::{KeyCode, KeyEvent};

    // Under the semantic pass's 20 MiB limit (so the pass runs where it is allowed to)
    // and over the plain-text limit (so the guard applies).
    let text = big_model(150_000, 75_000);
    eprintln!("editor bench model: {} bytes", text.len());
    let path = std::path::Path::new("/nonexistent/big.lp");
    let mut group = c.benchmark_group("editor");
    group.sample_size(10);
    group.measurement_time(std::time::Duration::from_secs(15));
    group.bench_function("open_15mb", |b| b.iter_with_large_drop(|| editor::Editor::open(black_box(path), black_box(&text), true)));
    let mut open = editor::Editor::open(path, &text, true);
    // Typing one character: `i`, the character, `Esc`.
    group.bench_function("keystroke_15mb", |b| {
        b.iter(|| {
            for code in [KeyCode::Char('i'), KeyCode::Char('x'), KeyCode::Esc] {
                open.handle_key(KeyEvent::from(code), 40);
            }
        });
    });
    drop(open);
    group.bench_function("keystroke_then_settle_15mb", |b| {
        b.iter_batched_ref(
            || editor::Editor::open(path, &text, true),
            |editor| {
                for code in [KeyCode::Char('i'), KeyCode::Char('x'), KeyCode::Esc] {
                    editor.handle_key(KeyEvent::from(code), 40);
                }
                while editor.is_busy() {
                    editor.tick();
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            },
            criterion::BatchSize::PerIteration,
        );
    });
    group.finish();
}

#[cfg(feature = "editor")]
criterion_group!(benches, bench_detail, bench_raw_view, bench_search, bench_overlays, bench_sort, bench_reload, bench_editor);
#[cfg(not(feature = "editor"))]
criterion_group!(benches, bench_detail, bench_raw_view, bench_search, bench_overlays, bench_sort, bench_reload);
criterion_main!(benches);
