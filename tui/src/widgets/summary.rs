//! Summary detail widget.
//!
//! Shows file paths, optional problem-name and sense changes, a table of
//! per-section change counts, and a comparative structural analysis derived
//! from `ProblemAnalysis`.

use std::fmt::Write as _;

use lp_parser_rs::analysis::{IssueSeverity, ProblemAnalysis};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::diff_model::{DiffCounts, DiffSummary, LpDiffReport};
use crate::theme::theme;
use crate::widgets::numerics::format_scientific;
use crate::widgets::{ARROW, muted, rule_str, severity_colour, short_filename};

/// Build pre-formatted summary lines. Called once at startup since report data never changes.
pub fn build_summary_lines(
    report: &LpDiffReport,
    summary: &DiffSummary,
    analysis1: &ProblemAnalysis,
    analysis2: &ProblemAnalysis,
) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(64);

    build_header(&mut lines, report);
    let totals = summary.aggregate_counts();
    // A table of zeros does not say the files match; say it.
    if summary.total_changes() == 0 && report.name_changed.is_none() && report.sense_changed.is_none() {
        lines.push(Line::from(Span::styled(
            format!("  No differences: {} compared", crate::format::plural(totals.total(), "entry", "entries")),
            Style::default().fg(theme().text),
        )));
    }
    lines.push(Line::from(""));
    let show_renamed = summary.aggregate_counts().renamed > 0;
    build_column_headings(&mut lines, show_renamed);
    build_section_rows(&mut lines, summary, show_renamed);
    build_separator(&mut lines, show_renamed);
    build_totals_row(&mut lines, summary, show_renamed);

    // Comparative Analysis
    lines.push(Line::from(""));
    section_heading(&mut lines, "Problem Dimensions");
    build_dimensions_table(&mut lines, analysis1, analysis2);

    lines.push(Line::from(""));
    section_heading(&mut lines, "Variable Types");
    build_variable_type_table(&mut lines, analysis1, analysis2);

    lines.push(Line::from(""));
    section_heading(&mut lines, "Constraint Types");
    build_constraint_type_table(&mut lines, analysis1, analysis2);

    lines.push(Line::from(""));
    section_heading(&mut lines, "Coefficient Scaling");
    build_coefficient_table(&mut lines, analysis1, analysis2);

    lines.push(Line::from(""));
    build_issues_section(&mut lines, report, analysis1, analysis2);

    lines
}

/// Build pre-formatted Summary lines for inspect (single-file) mode.
///
/// Shows the file path, problem name and sense, per-section entry counts, and a
/// single-column structural analysis (dimensions, variable/constraint types,
/// coefficient scaling, issues) derived from the file's own `ProblemAnalysis`.
pub fn build_inspect_summary_lines(
    file: &str,
    problem: &lp_parser_rs::problem::LpProblem,
    summary: &DiffSummary,
    analysis: &ProblemAnalysis,
) -> Vec<Line<'static>> {
    let t = theme();
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(48);

    // Header: file, name, sense.
    lines.push(Line::from(vec![Span::raw("  "), Span::styled(file.to_owned(), Style::default().fg(t.text))]));
    let name = problem.name().unwrap_or("(unnamed)").to_owned();
    lines.push(Line::from(vec![Span::styled("  Name:   ", muted()), Span::styled(name, Style::default().fg(t.text))]));
    lines.push(Line::from(vec![
        Span::styled("  Sense:  ", muted()),
        Span::styled(problem.sense.to_string(), Style::default().fg(t.accent)),
    ]));
    lines.push(Line::from(""));

    // Per-section entry counts (all entries are present; none are "changed").
    section_heading(&mut lines, "Model Contents");
    inspect_count_row(&mut lines, "Variables", summary.variables.total());
    inspect_count_row(&mut lines, "Constraints", summary.constraints.total());
    inspect_count_row(&mut lines, "Objectives", summary.objectives.total());
    lines.push(Line::from(""));

    // Structural analysis (single column).
    section_heading(&mut lines, "Problem Dimensions");
    inspect_value_row(&mut lines, "Variables", &analysis.summary.variable_count.to_string());
    inspect_value_row(&mut lines, "Constraints", &analysis.summary.constraint_count.to_string());
    inspect_value_row(&mut lines, "Non-zeros", &analysis.summary.total_nonzeros.to_string());
    inspect_value_row(&mut lines, "Density", &density(analysis.summary.density));
    inspect_value_row(
        &mut lines,
        "Vars/constraint",
        &format!("{}\u{2013}{}", analysis.sparsity.min_vars_per_constraint, analysis.sparsity.max_vars_per_constraint),
    );
    lines.push(Line::from(""));

    section_heading(&mut lines, "Variable Types");
    let vt = &analysis.variables.type_distribution;
    inspect_value_row(&mut lines, "Binary", &vt.binary.to_string());
    inspect_value_row(&mut lines, "Integer", &vt.integer.to_string());
    inspect_value_row(&mut lines, "General", &vt.general.to_string());
    inspect_value_row(&mut lines, "Free", &vt.free.to_string());
    inspect_value_row(&mut lines, "No bounds declared", &vt.unspecified.to_string());
    inspect_value_row(&mut lines, "Lower-bounded", &vt.lower_bounded.to_string());
    inspect_value_row(&mut lines, "Upper-bounded", &vt.upper_bounded.to_string());
    inspect_value_row(&mut lines, "Double-bounded", &vt.double_bounded.to_string());
    inspect_value_row(&mut lines, "Semi-continuous", &vt.semi_continuous.to_string());
    lines.push(Line::from(""));

    section_heading(&mut lines, "Constraint Types");
    let ct = &analysis.constraints.type_distribution;
    inspect_value_row(&mut lines, "Equality (=)", &ct.equality.to_string());
    inspect_value_row(&mut lines, "<= constraints", &ct.less_than_equal.to_string());
    inspect_value_row(&mut lines, ">= constraints", &ct.greater_than_equal.to_string());
    inspect_value_row(&mut lines, "< constraints", &ct.less_than.to_string());
    inspect_value_row(&mut lines, "> constraints", &ct.greater_than.to_string());
    inspect_value_row(&mut lines, "SOS1", &ct.sos1.to_string());
    inspect_value_row(&mut lines, "SOS2", &ct.sos2.to_string());
    lines.push(Line::from(""));

    section_heading(&mut lines, "Coefficient Scaling");
    inspect_value_row(
        &mut lines,
        "Coeff range",
        &crate::widgets::numerics::format_range_prec(&analysis.coefficients.constraint_coeff_range, 1),
    );
    inspect_value_row(&mut lines, "Coeff ratio", &format_scientific(analysis.coefficients.coefficient_ratio));
    inspect_value_row(&mut lines, "RHS range", &crate::widgets::numerics::format_range_prec(&analysis.constraints.rhs_range, 1));
    lines.push(Line::from(""));

    // Issues.
    section_heading(&mut lines, "Issues");
    let (errors, warnings, infos) = count_issues(&analysis.issues);
    lines.push(Line::from(vec![
        Span::raw("  "),
        issue_count_span(errors, "error", t.removed),
        Span::styled(", ", muted()),
        issue_count_span(warnings, "warning", t.modified),
        Span::styled(", ", muted()),
        issue_count_span(infos, "info", t.info),
    ]));
    if analysis.issues.is_empty() {
        lines.push(Line::from(vec![Span::styled("  No issues detected", muted())]));
    } else {
        lines.push(Line::from(""));
        let label = short_filename(file);
        for issue in &analysis.issues {
            lines.push(format_issue_line(&label, issue));
        }
    }

    lines
}

/// Single-column count row for the inspect model-contents table.
fn inspect_count_row(lines: &mut Vec<Line<'static>>, label: &str, count: usize) {
    let t = theme();
    lines.push(Line::from(vec![
        Span::styled(format!("  {label:<16}"), Style::default().fg(t.text)),
        Span::styled(format!("{count:>10}"), Style::default().fg(t.text)),
    ]));
}

/// Single-column labelled value row for the inspect analysis tables.
fn inspect_value_row(lines: &mut Vec<Line<'static>>, label: &str, value: &str) {
    let t = theme();
    lines.push(Line::from(vec![
        Span::styled(format!("  {label:<16}"), Style::default().fg(t.text)),
        Span::styled(format!("{value:>16}"), Style::default().fg(t.text)),
    ]));
}

/// Draw the summary content into `area` using pre-built lines (no border — caller provides the border).
///
/// Uses O(visible) windowed rendering instead of cloning all lines into a `Paragraph`.
/// Returns the total content line count.
pub fn draw_summary(frame: &mut Frame, area: Rect, cached_lines: &[Line<'static>], scroll: usize) -> usize {
    // A zero-sized area is an environmental condition (shrunken terminal), not a
    // programming error: drawing into it is a no-op.
    if area.width == 0 || area.height == 0 {
        return 0;
    }
    let line_count = cached_lines.len();
    let skip = scroll;
    let visible = area.height as usize;
    let buf: &mut Buffer = frame.buffer_mut();

    for (i, line) in cached_lines.iter().skip(skip).take(visible).enumerate() {
        #[expect(clippy::cast_possible_truncation)] // i < visible <= area.height (u16)
        let y = area.y + i as u16;
        debug_assert!(y < area.y + area.height, "summary line y={y} exceeds area bounds");
        buf.set_line(area.x, y, line, area.width);
    }

    line_count
}

fn build_header(lines: &mut Vec<Line<'static>>, report: &LpDiffReport) {
    let t = theme();
    lines.push(Line::from(vec![
        Span::styled("  ", Style::default()),
        Span::styled(report.file1.clone(), Style::default()),
        Span::styled(ARROW, muted()),
        Span::styled(report.file2.clone(), Style::default()),
    ]));

    if let Some((ref old, ref new)) = report.name_changed {
        let old_name = old.as_deref().unwrap_or("(unnamed)");
        let new_name = new.as_deref().unwrap_or("(unnamed)");
        lines.push(Line::from(vec![
            Span::styled("  Name:   ", Style::default().fg(t.muted)),
            Span::styled(format!("\"{old_name}\""), Style::default().fg(t.removed)),
            Span::styled(ARROW, muted()),
            Span::styled(format!("\"{new_name}\""), Style::default().fg(t.added)),
        ]));
    }

    if let Some((ref old_sense, ref new_sense)) = report.sense_changed {
        lines.push(Line::from(vec![
            Span::styled("  Sense:  ", Style::default().fg(t.muted)),
            Span::styled(format!("{old_sense}"), Style::default().fg(t.removed)),
            Span::styled(ARROW, muted()),
            Span::styled(format!("{new_sense}"), Style::default().fg(t.added)),
        ]));
    }

    // Compare options — only render when something non-default is active.
    if !report.options_summary.is_default() {
        lines.push(Line::from(vec![
            Span::styled("  Compare: ", Style::default().fg(t.muted)),
            Span::styled(report.options_summary.to_string(), Style::default().fg(t.accent)),
        ]));
    }
}

/// Column widths of the change-count table: `Section` then one column per
/// kind and the entry count. Sized to fit an 80-column terminal's detail
/// pane, which leaves 59 columns inside its borders.
const COUNT_LABEL_WIDTH: usize = 13;
const COUNT_COLUMNS: [(&str, usize); 5] = [("Added", 7), ("Removed", 8), ("Modified", 9), ("Renamed", 8), ("Entries", 8)];

/// Which count columns to show: `Renamed` only when some rename was detected,
/// since it is zero unless `--rename` rules or rename detection matched.
fn count_columns(show_renamed: bool) -> impl Iterator<Item = (usize, &'static str, usize)> {
    COUNT_COLUMNS
        .into_iter()
        .enumerate()
        .filter(move |(index, _)| show_renamed || *index != 3)
        .map(|(index, (label, width))| (index, label, width))
}

/// Width of the rule under the count table heading.
fn count_rule_width(show_renamed: bool) -> usize {
    COUNT_LABEL_WIDTH + count_columns(show_renamed).map(|(_, _, width)| width).sum::<usize>()
}

fn build_column_headings(lines: &mut Vec<Line<'static>>, show_renamed: bool) {
    let t = theme();
    let mut heading = format!("  {:<COUNT_LABEL_WIDTH$}", "Section");
    for (_, label, width) in count_columns(show_renamed) {
        write!(heading, "{label:>width$}").expect("writing to a String is infallible");
    }
    lines.push(Line::from(vec![Span::styled(heading, Style::default().fg(t.muted).add_modifier(Modifier::BOLD))]));
    lines.push(Line::from(vec![Span::styled(format!("  {}", rule_str(count_rule_width(show_renamed))), Style::default().fg(t.muted))]));
}

fn build_section_rows(lines: &mut Vec<Line<'static>>, summary: &DiffSummary, show_renamed: bool) {
    for (label, counts) in [("Variables", summary.variables), ("Constraints", summary.constraints), ("Objectives", summary.objectives)] {
        lines.push(format_count_row(label, &counts, false, show_renamed));
    }
}

fn build_separator(lines: &mut Vec<Line<'static>>, show_renamed: bool) {
    let t = theme();
    lines.push(Line::from(vec![Span::styled(format!("  {}", rule_str(count_rule_width(show_renamed))), Style::default().fg(t.muted))]));
}

fn build_totals_row(lines: &mut Vec<Line<'static>>, summary: &DiffSummary, show_renamed: bool) {
    let totals = summary.aggregate_counts();
    lines.push(format_count_row("TOTAL", &totals, true, show_renamed));
}

/// One row of the change-count table. The last column counts every entry in
/// the section, changed or not — the status bar's "N changes" is the sum of
/// the kind columns instead, which is why it is headed `Entries`, not `Total`.
fn format_count_row(label: &str, counts: &DiffCounts, is_total: bool, show_renamed: bool) -> Line<'static> {
    let t = theme();
    let label_style = if is_total { Style::default().fg(t.text).add_modifier(Modifier::BOLD) } else { Style::default().fg(t.text) };
    let entries_style = if is_total { Style::default().fg(t.text).add_modifier(Modifier::BOLD) } else { Style::default().fg(t.text) };

    let mut spans = vec![Span::styled(format!("  {label:<COUNT_LABEL_WIDTH$}"), label_style)];
    for (index, _, width) in count_columns(show_renamed) {
        let (value, style) = match index {
            0 => (counts.added, Style::default().fg(t.added)),
            1 => (counts.removed, Style::default().fg(t.removed)),
            2 => (counts.modified, Style::default().fg(t.modified)),
            3 => (counts.renamed, Style::default().fg(t.renamed)),
            _ => (counts.total(), entries_style),
        };
        // A zero is the absence of a change, so it must not wear that change's colour.
        let style = if value == 0 && index < 4 { Style::default().fg(t.muted) } else { style };
        spans.push(Span::styled(format!("{value:>width$}"), style));
    }
    Line::from(spans)
}

/// Render a section heading in the shared style used by every pane.
fn section_heading(lines: &mut Vec<Line<'static>>, title: &str) {
    lines.push(crate::widgets::heading_line(title));
}

/// Render a three-column comparison header row with a separator rule.
fn comparison_header(lines: &mut Vec<Line<'static>>, label_width: usize) {
    let t = theme();
    lines.push(Line::from(vec![Span::styled(
        format!("  {:<label_width$}{:>12}{:>12}{:>12}", "", "File 1", "File 2", "Delta"),
        Style::default().fg(t.muted).add_modifier(Modifier::BOLD),
    )]));
    lines.push(Line::from(vec![Span::styled(format!("  {}", rule_str(label_width + 36)), Style::default().fg(t.muted))]));
}

/// Render a comparison row with usize values and a delta.
#[expect(clippy::cast_possible_wrap)] // values are LP problem dimensions, never close to i64::MAX
fn comparison_row_usize(lines: &mut Vec<Line<'static>>, label: &str, label_width: usize, a: usize, b: usize) {
    let t = theme();
    let delta = b as i64 - a as i64;
    let delta_str = format_delta_i64(delta);
    let delta_colour = delta_colour_i64(delta);

    lines.push(Line::from(vec![
        Span::styled(format!("  {label:<label_width$}"), Style::default().fg(t.text)),
        Span::styled(format!("{a:>12}"), Style::default().fg(t.text)),
        Span::styled(format!("{b:>12}"), Style::default().fg(t.text)),
        Span::styled(format!("{delta_str:>12}"), Style::default().fg(delta_colour)),
    ]));
}

/// Render a comparison row with fractional values shown as percentages, and
/// their difference in percentage points: 2.17% → 5.36% is `+3.19 pp`, not
/// the raw difference of the fractions.
fn comparison_row_pct(lines: &mut Vec<Line<'static>>, label: &str, label_width: usize, a: f64, b: f64) {
    let t = theme();
    let delta = percentage_point_delta(a, b);
    let delta_str = if delta.abs() < 1e-8 { "\u{2014}".to_string() } else { format!("{delta:+.2} pp") };
    let delta_colour = delta_colour(if delta.abs() < 1e-8 { std::cmp::Ordering::Equal } else { delta.total_cmp(&0.0) });

    lines.push(Line::from(vec![
        Span::styled(format!("  {label:<label_width$}"), Style::default().fg(t.text)),
        Span::styled(format!("{:>12}", density(a)), Style::default().fg(t.text)),
        Span::styled(format!("{:>12}", density(b)), Style::default().fg(t.text)),
        Span::styled(format!("{delta_str:>12}"), Style::default().fg(delta_colour)),
    ]));
}

/// Render a two-column row (no delta) with string values.
fn comparison_row_str(lines: &mut Vec<Line<'static>>, label: &str, label_width: usize, a: &str, b: &str) {
    let t = theme();
    lines.push(Line::from(vec![
        Span::styled(format!("  {label:<label_width$}"), Style::default().fg(t.text)),
        Span::styled(format!("{a:>12}"), Style::default().fg(t.text)),
        Span::styled(format!("{b:>12}"), Style::default().fg(t.text)),
    ]));
}

/// A density (a fraction) as a percentage, in the shared percentage format —
/// the same in the inspect and diff summaries and the other panes.
fn density(fraction: f64) -> String {
    crate::format::fmt_percent(fraction * 100.0)
}

/// Difference between two fractions in percentage points.
fn percentage_point_delta(a: f64, b: f64) -> f64 {
    (b - a) * 100.0
}

fn format_delta_i64(delta: i64) -> String {
    match delta.cmp(&0) {
        std::cmp::Ordering::Equal => "\u{2014}".to_string(),
        std::cmp::Ordering::Greater => format!("+{delta}"),
        std::cmp::Ordering::Less => format!("{delta}"),
    }
}

fn delta_colour_i64(delta: i64) -> Color {
    delta_colour(delta.cmp(&0))
}

/// Colour of a dimension delta by its sign alone. More variables or a denser
/// matrix is neither good nor bad, so the add/remove green and red — which
/// read as a verdict — are kept for diff kinds; a rise takes the accent, a
/// fall the secondary accent, and no change recedes.
fn delta_colour(sign: std::cmp::Ordering) -> Color {
    let t = theme();
    match sign {
        std::cmp::Ordering::Equal => t.muted,
        std::cmp::Ordering::Greater => t.info,
        std::cmp::Ordering::Less => t.secondary_accent,
    }
}

fn build_dimensions_table(lines: &mut Vec<Line<'static>>, a: &ProblemAnalysis, b: &ProblemAnalysis) {
    const W: usize = 18;
    comparison_header(lines, W);
    comparison_row_usize(lines, "Variables", W, a.summary.variable_count, b.summary.variable_count);
    comparison_row_usize(lines, "Constraints", W, a.summary.constraint_count, b.summary.constraint_count);
    comparison_row_usize(lines, "Non-zeros", W, a.summary.total_nonzeros, b.summary.total_nonzeros);
    comparison_row_pct(lines, "Density", W, a.summary.density, b.summary.density);

    // Sparsity range (no delta, just two-column)
    let sparsity_a = format!("{}\u{2013}{}", a.sparsity.min_vars_per_constraint, a.sparsity.max_vars_per_constraint);
    let sparsity_b = format!("{}\u{2013}{}", b.sparsity.min_vars_per_constraint, b.sparsity.max_vars_per_constraint);
    comparison_row_str(lines, "Vars/constraint", W, &sparsity_a, &sparsity_b);
}

fn build_variable_type_table(lines: &mut Vec<Line<'static>>, a: &ProblemAnalysis, b: &ProblemAnalysis) {
    const W: usize = 18;
    comparison_header(lines, W);
    let va = &a.variables.type_distribution;
    let vb = &b.variables.type_distribution;

    comparison_row_usize(lines, "Binary", W, va.binary, vb.binary);
    comparison_row_usize(lines, "Integer", W, va.integer, vb.integer);
    comparison_row_usize(lines, "General", W, va.general, vb.general);
    comparison_row_usize(lines, "Free", W, va.free, vb.free);
    comparison_row_usize(lines, "No bounds declared", W, va.unspecified, vb.unspecified);
    comparison_row_usize(lines, "Lower-bounded", W, va.lower_bounded, vb.lower_bounded);
    comparison_row_usize(lines, "Upper-bounded", W, va.upper_bounded, vb.upper_bounded);
    comparison_row_usize(lines, "Double-bounded", W, va.double_bounded, vb.double_bounded);
    comparison_row_usize(lines, "Semi-continuous", W, va.semi_continuous, vb.semi_continuous);
}

fn build_constraint_type_table(lines: &mut Vec<Line<'static>>, a: &ProblemAnalysis, b: &ProblemAnalysis) {
    const W: usize = 18;
    comparison_header(lines, W);
    let ca = &a.constraints.type_distribution;
    let cb = &b.constraints.type_distribution;

    comparison_row_usize(lines, "Equality (=)", W, ca.equality, cb.equality);
    comparison_row_usize(lines, "<= constraints", W, ca.less_than_equal, cb.less_than_equal);
    comparison_row_usize(lines, ">= constraints", W, ca.greater_than_equal, cb.greater_than_equal);
    comparison_row_usize(lines, "< constraints", W, ca.less_than, cb.less_than);
    comparison_row_usize(lines, "> constraints", W, ca.greater_than, cb.greater_than);
    comparison_row_usize(lines, "SOS1", W, ca.sos1, cb.sos1);
    comparison_row_usize(lines, "SOS2", W, ca.sos2, cb.sos2);
}

fn build_coefficient_table(lines: &mut Vec<Line<'static>>, a: &ProblemAnalysis, b: &ProblemAnalysis) {
    const W: usize = 18;

    let t = theme();
    // Two-column header (ranges don't have a meaningful delta)
    lines.push(Line::from(vec![Span::styled(
        format!("  {:<W$}{:>16}{:>16}", "", "File 1", "File 2"),
        Style::default().fg(t.muted).add_modifier(Modifier::BOLD),
    )]));
    lines.push(Line::from(vec![Span::styled(format!("  {}", rule_str(W + 32)), Style::default().fg(t.muted))]));

    // Coefficient range
    let coeff_a = crate::widgets::numerics::format_range_prec(&a.coefficients.constraint_coeff_range, 1);
    let coeff_b = crate::widgets::numerics::format_range_prec(&b.coefficients.constraint_coeff_range, 1);
    lines.push(Line::from(vec![
        Span::styled(format!("  {:<W$}", "Coeff range"), Style::default().fg(t.text)),
        Span::styled(format!("{coeff_a:>16}"), Style::default().fg(t.text)),
        Span::styled(format!("{coeff_b:>16}"), Style::default().fg(t.text)),
    ]));

    // Coefficient ratio
    let ratio_a = format_scientific(a.coefficients.coefficient_ratio);
    let ratio_b = format_scientific(b.coefficients.coefficient_ratio);
    lines.push(Line::from(vec![
        Span::styled(format!("  {:<W$}", "Coeff ratio"), Style::default().fg(t.text)),
        Span::styled(format!("{ratio_a:>16}"), Style::default().fg(t.text)),
        Span::styled(format!("{ratio_b:>16}"), Style::default().fg(t.text)),
    ]));

    // RHS range
    let rhs_a = crate::widgets::numerics::format_range_prec(&a.constraints.rhs_range, 1);
    let rhs_b = crate::widgets::numerics::format_range_prec(&b.constraints.rhs_range, 1);
    lines.push(Line::from(vec![
        Span::styled(format!("  {:<W$}", "RHS range"), Style::default().fg(t.text)),
        Span::styled(format!("{rhs_a:>16}"), Style::default().fg(t.text)),
        Span::styled(format!("{rhs_b:>16}"), Style::default().fg(t.text)),
    ]));
}

fn build_issues_section(lines: &mut Vec<Line<'static>>, report: &LpDiffReport, analysis1: &ProblemAnalysis, analysis2: &ProblemAnalysis) {
    let t = theme();
    let (err1, warn1, info1) = count_issues(&analysis1.issues);
    let (err2, warn2, info2) = count_issues(&analysis2.issues);

    section_heading(lines, "Issues");

    // Summary counts line
    lines.push(Line::from(vec![
        Span::styled("  File 1: ", Style::default().fg(t.muted)),
        issue_count_span(err1, "error", t.removed),
        Span::styled(", ", Style::default().fg(t.muted)),
        issue_count_span(warn1, "warning", t.modified),
        Span::styled(", ", Style::default().fg(t.muted)),
        issue_count_span(info1, "info", t.info),
        Span::styled("  \u{2502}  ", Style::default().fg(t.muted)),
        Span::styled("File 2: ", Style::default().fg(t.muted)),
        issue_count_span(err2, "error", t.removed),
        Span::styled(", ", Style::default().fg(t.muted)),
        issue_count_span(warn2, "warning", t.modified),
        Span::styled(", ", Style::default().fg(t.muted)),
        issue_count_span(info2, "info", t.info),
    ]));

    if analysis1.issues.is_empty() && analysis2.issues.is_empty() {
        lines.push(Line::from(vec![Span::styled("  No issues detected", Style::default().fg(t.muted))]));
        return;
    }

    lines.push(Line::from(""));

    // File 1 issues
    let label_a = short_filename(&report.file1);
    for issue in &analysis1.issues {
        lines.push(format_issue_line(&label_a, issue));
    }

    // File 2 issues
    let label_b = short_filename(&report.file2);
    for issue in &analysis2.issues {
        lines.push(format_issue_line(&label_b, issue));
    }
}

fn count_issues(issues: &[lp_parser_rs::analysis::AnalysisIssue]) -> (usize, usize, usize) {
    let mut errors = 0;
    let mut warnings = 0;
    let mut infos = 0;
    for issue in issues {
        match issue.severity {
            IssueSeverity::Error => errors += 1,
            IssueSeverity::Warning => warnings += 1,
            IssueSeverity::Info => infos += 1,
        }
    }
    (errors, warnings, infos)
}

fn issue_count_span(count: usize, label: &str, colour: Color) -> Span<'static> {
    let t = theme();
    let plural = if count == 1 { "" } else { "s" };
    let style = if count > 0 { Style::default().fg(colour) } else { Style::default().fg(t.muted) };
    Span::styled(format!("{count} {label}{plural}"), style)
}

fn format_issue_line(file_label: &str, issue: &lp_parser_rs::analysis::AnalysisIssue) -> Line<'static> {
    let t = theme();
    let colour = severity_colour(issue.severity);
    let severity_tag = format!("{}", issue.severity);
    Line::from(vec![
        Span::styled(format!("  [{severity_tag:<7}] "), Style::default().fg(colour).add_modifier(Modifier::BOLD)),
        Span::styled(format!("{file_label}: "), Style::default().fg(t.muted)),
        Span::styled(issue.message.clone(), Style::default().fg(t.text)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dimension_deltas_are_coloured_neutrally() {
        let t = theme();
        assert_eq!(delta_colour_i64(3), t.info);
        assert_eq!(delta_colour_i64(-3), t.secondary_accent);
        assert_eq!(delta_colour_i64(0), t.muted);
        assert_ne!(delta_colour_i64(3), t.added, "a rise is not a verdict");
    }

    #[test]
    fn a_zero_count_is_muted_and_a_real_one_keeps_its_kind_colour() {
        let t = theme();
        let counts = DiffCounts { added: 0, removed: 2, modified: 0, renamed: 0, ..DiffCounts::default() };
        let line = format_count_row("Variables", &counts, false, true);
        let colour_of = |text: &str| line.spans.iter().find(|span| span.content.trim() == text).and_then(|span| span.style.fg);
        // Columns are Added, Removed, Modified, Renamed, Entries: the zeros come first.
        let colours: Vec<_> = line.spans.iter().skip(1).map(|span| span.style.fg).collect();
        assert_eq!(colours[0], Some(t.muted), "zero added is muted");
        assert_eq!(colours[1], Some(t.removed), "two removed keeps the removal colour");
        assert_eq!(colours[2], Some(t.muted), "zero modified is muted");
        assert_eq!(colour_of("2"), Some(t.removed));
    }

    #[test]
    fn density_delta_is_in_percentage_points() {
        let delta = percentage_point_delta(0.0217, 0.0536);
        assert!((delta - 3.19).abs() < 1e-9, "2.17% to 5.36% is +3.19 pp, got {delta}");
        let line = {
            let mut lines = Vec::new();
            comparison_row_pct(&mut lines, "Density", 18, 0.0217, 0.0536);
            crate::widgets::plain(&lines)
        };
        assert!(line.contains("+3.19 pp"), "the row must show the percentage-point delta: {line:?}");
    }
}
