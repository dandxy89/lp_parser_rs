//! Panes for the `HiGHS` C-API analyses ([`crate::highs_query`]).

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::highs_query::{Iis, RangeEntry, Ranging, UnboundedRay};
use crate::theme::theme;
use crate::widgets::truncate_with_ellipsis;

/// Width of the name column in the ray table.
const NAME_WIDTH: usize = 26;

/// Width of the numeric columns.
const NUMBER_WIDTH: usize = 14;

/// Section heading, in the shared style used by every pane.
fn heading(lines: &mut Vec<Line<'static>>, title: &str, note: &str) {
    crate::widgets::push_heading(lines, title, note);
}

/// Render a value for a pane, in the shared display format, with an explicit
/// `+` on a positive infinity so an unbounded side reads as a direction.
fn bound(value: f64) -> String {
    if value.is_infinite() && value > 0.0 { format!("+{}", crate::glyphs::infinity()) } else { crate::format::fmt_num(value) }
}

/// Render a value at `precision` decimal places, using the infinity sign rather
/// than Rust's `inf` so an unbounded quantity reads the same everywhere it
/// appears in these panes.
fn number(value: f64, precision: usize) -> String {
    if value.is_infinite() {
        if value.is_sign_negative() { format!("-{}", crate::glyphs::infinity()) } else { format!("+{}", crate::glyphs::infinity()) }
    } else {
        format!("{value:.precision$}")
    }
}

/// Build the display lines for the unbounded-ray pane.
pub fn ray_lines(report: &UnboundedRay) -> Vec<Line<'static>> {
    let t = theme();
    let mut lines = Vec::new();

    if !report.is_unbounded() {
        lines.push(Line::from(Span::styled(
            format!("  this model is not unbounded \u{2014} it solved as {}", report.status),
            Style::default().fg(t.added),
        )));
        footer(&mut lines, report);
        return lines;
    }

    lines.push(Line::from(Span::styled(
        format!("  the objective is unbounded ({})", report.status),
        Style::default().fg(t.removed).add_modifier(Modifier::BOLD),
    )));

    if report.directions.is_empty() {
        lines.push(Line::from(Span::styled(
            "  HiGHS returned no ray for this model, so the variables below are".to_owned(),
            Style::default().fg(t.muted),
        )));
        lines.push(Line::from(Span::styled(
            "  candidates found by inspection, not a certificate.".to_owned(),
            Style::default().fg(t.muted),
        )));
        suspect_table(&mut lines, report);
        footer(&mut lines, report);
        return lines;
    }

    lines.push(Line::from(Span::styled(
        format!("  objective improves by {} per unit along the ray", bound(report.objective_rate)),
        Style::default().fg(t.text),
    )));

    heading(&mut lines, "Variables that run to infinity", "give any one of these a finite bound in its ray direction to close the model");
    lines.push(Line::from(Span::styled(
        format!(
            "  {:<NAME_WIDTH$}{:>NUMBER_WIDTH$}{:>NUMBER_WIDTH$}{:>NUMBER_WIDTH$}{:>NUMBER_WIDTH$}",
            "variable", "ray", "cost", "lower", "upper"
        ),
        Style::default().fg(t.muted).add_modifier(Modifier::BOLD),
    )));

    for entry in &report.directions {
        lines.push(Line::from(vec![
            Span::styled(format!("  {:<NAME_WIDTH$}", truncate_with_ellipsis(&entry.name, NAME_WIDTH)), Style::default().fg(t.text)),
            Span::styled(format!("{:>NUMBER_WIDTH$}", bound(entry.ray)), Style::default().fg(t.removed)),
            Span::styled(format!("{:>NUMBER_WIDTH$}", bound(entry.cost)), Style::default().fg(t.accent)),
            Span::styled(format!("{:>NUMBER_WIDTH$}", bound(entry.lower)), Style::default().fg(t.muted)),
            Span::styled(format!("{:>NUMBER_WIDTH$}", bound(entry.upper)), Style::default().fg(t.muted)),
        ]));
    }

    footer(&mut lines, report);
    lines
}

/// The candidate list shown when no certificate was available.
fn suspect_table(lines: &mut Vec<Line<'static>>, report: &UnboundedRay) {
    let t = theme();
    if report.suspects.is_empty() {
        heading(lines, "Candidates", "");
        lines.push(Line::from(Span::styled(
            "  no variable escapes on its own \u{2014} the cause is a combination of rows".to_owned(),
            Style::default().fg(t.muted),
        )));
        return;
    }

    heading(lines, "Candidates", "improving the objective moves these towards a bound they do not have");
    lines.push(Line::from(Span::styled(
        format!("  {:<NAME_WIDTH$}{:>NUMBER_WIDTH$}   {}", "variable", "cost", "runs"),
        Style::default().fg(t.muted).add_modifier(Modifier::BOLD),
    )));
    for suspect in &report.suspects {
        lines.push(Line::from(vec![
            Span::styled(format!("  {:<NAME_WIDTH$}", truncate_with_ellipsis(&suspect.name, NAME_WIDTH)), Style::default().fg(t.text)),
            Span::styled(format!("{:>NUMBER_WIDTH$}", bound(suspect.cost)), Style::default().fg(t.accent)),
            Span::styled(format!("   {}", suspect.direction), Style::default().fg(t.removed)),
        ]));
    }
}

/// Caveats that apply to the whole report.
fn footer(lines: &mut Vec<Line<'static>>, report: &UnboundedRay) {
    let t = theme();
    lines.push(Line::from(""));
    if report.relaxed_integrality > 0 {
        lines.push(Line::from(Span::styled(
            format!(
                "  {} relaxed: a ray is an LP concept",
                crate::format::plural(report.relaxed_integrality, "integer column", "integer columns")
            ),
            Style::default().fg(t.modified),
        )));
    }
    if report.skipped_sos > 0 {
        lines.push(Line::from(Span::styled(
            format!("  {} not modelled", crate::format::plural(report.skipped_sos, "SOS constraint", "SOS constraints")),
            Style::default().fg(t.modified),
        )));
    }
    lines.push(Line::from(Span::styled(format!("  took {}", crate::format::fmt_duration(report.duration)), Style::default().fg(t.muted))));
}

/// Plain-text form of the ray report, for `w`.
pub fn ray_export(report: &UnboundedRay) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity(report.directions.len() * 80 + 256);
    let _ = writeln!(out, "Unbounded ray\n\nstatus: {}", report.status);

    if report.is_unbounded() {
        let _ = writeln!(out, "objective improves by {:.6} per unit along the ray\n", report.objective_rate);
        if report.directions.is_empty() {
            out.push_str("HiGHS returned no ray; the following are candidates found by inspection.\n\n");
            let _ = writeln!(out, "{:<30}{:>16}   runs", "variable", "cost");
            for suspect in &report.suspects {
                let _ = writeln!(out, "{:<30}{:>16.4}   {}", suspect.name, suspect.cost, suspect.direction);
            }
        } else {
            let _ = writeln!(out, "{:<30}{:>16}{:>16}{:>16}{:>16}", "variable", "ray", "cost", "lower", "upper");
            for entry in &report.directions {
                let _ = writeln!(
                    out,
                    "{:<30}{:>16.6}{:>16.6}{:>16}{:>16}",
                    entry.name,
                    entry.ray,
                    entry.cost,
                    bound(entry.lower),
                    bound(entry.upper)
                );
            }
        }
    } else {
        out.push_str("this model is not unbounded\n");
    }

    if report.relaxed_integrality > 0 {
        let _ = writeln!(out, "\n{} relaxed", crate::format::plural(report.relaxed_integrality, "integer column", "integer columns"));
    }
    if report.skipped_sos > 0 {
        let _ = writeln!(out, "{} not modelled", crate::format::plural(report.skipped_sos, "SOS constraint", "SOS constraints"));
    }
    let _ = writeln!(out, "took {}", crate::format::fmt_duration(report.duration));
    out
}

/// Build the display lines for the irreducible-infeasible-subsystem pane.
pub fn iis_lines(report: &Iis) -> Vec<Line<'static>> {
    let t = theme();
    let mut lines = Vec::new();

    if report.is_empty() {
        let message = if crate::solver::status_is_infeasible(&report.status) {
            "  HiGHS could not isolate a subsystem for this model"
        } else {
            "  this model is not infeasible \u{2014} there is no conflict to isolate"
        };
        lines.push(Line::from(Span::styled(message.to_owned(), Style::default().fg(t.muted))));
        lines.push(Line::from(Span::styled(format!("  it solved as {}", report.status), Style::default().fg(t.muted))));
        iis_footer(&mut lines, report);
        return lines;
    }

    lines.push(Line::from(Span::styled(
        format!(
            "  {} and {} that cannot hold together",
            crate::format::plural(report.rows.len(), "row", "rows"),
            crate::format::plural(report.cols.len(), "bound", "bounds")
        ),
        Style::default().fg(t.removed).add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(Span::styled(
        "  no proper subset of these is infeasible: relaxing any one of them removes this conflict".to_owned(),
        Style::default().fg(t.muted),
    )));
    lines.push(Line::from(Span::styled(
        "  (the elastic diagnosis on a solve, `e`, answers the different question of which is cheapest to relax)".to_owned(),
        Style::default().fg(t.muted),
    )));

    entry_table(&mut lines, "Constraints", &report.rows);
    entry_table(&mut lines, "Variable bounds", &report.cols);
    iis_footer(&mut lines, report);
    lines
}

/// One named section of the subsystem.
fn entry_table(lines: &mut Vec<Line<'static>>, title: &str, entries: &[(String, &'static str)]) {
    let t = theme();
    if entries.is_empty() {
        return;
    }
    heading(lines, title, "");
    lines.push(Line::from(Span::styled(
        format!("  {:<NAME_WIDTH$}   {}", "name", "bound"),
        Style::default().fg(t.muted).add_modifier(Modifier::BOLD),
    )));
    for (name, bound_status) in entries {
        lines.push(Line::from(vec![
            Span::styled(format!("  {:<NAME_WIDTH$}", truncate_with_ellipsis(name, NAME_WIDTH)), Style::default().fg(t.text)),
            Span::styled(format!("   {bound_status}"), Style::default().fg(t.removed)),
        ]));
    }
}

/// Caveats that apply to the whole subsystem report.
fn iis_footer(lines: &mut Vec<Line<'static>>, report: &Iis) {
    let t = theme();
    lines.push(Line::from(""));
    if report.relaxed_integrality > 0 {
        lines.push(Line::from(Span::styled(
            format!(
                "  {} relaxed: an IIS is an LP concept",
                crate::format::plural(report.relaxed_integrality, "integer column", "integer columns")
            ),
            Style::default().fg(t.modified),
        )));
    }
    if report.skipped_sos > 0 {
        lines.push(Line::from(Span::styled(
            format!("  {} not modelled", crate::format::plural(report.skipped_sos, "SOS constraint", "SOS constraints")),
            Style::default().fg(t.modified),
        )));
    }
    lines.push(Line::from(Span::styled(format!("  took {}", crate::format::fmt_duration(report.duration)), Style::default().fg(t.muted))));
}

/// Plain-text form of the subsystem report, for `w`.
pub fn iis_export(report: &Iis) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity((report.rows.len() + report.cols.len()) * 48 + 256);
    let _ = writeln!(out, "Irreducible infeasible subsystem\n\nstatus: {}", report.status);

    if report.is_empty() {
        out.push_str("no subsystem isolated\n");
    } else {
        let _ = writeln!(
            out,
            "{} and {} that cannot hold together\n",
            crate::format::plural(report.rows.len(), "row", "rows"),
            crate::format::plural(report.cols.len(), "bound", "bounds")
        );
        for (title, entries) in [("constraints", &report.rows), ("variable bounds", &report.cols)] {
            if entries.is_empty() {
                continue;
            }
            let _ = writeln!(out, "{title}:");
            for (name, bound_status) in entries {
                let _ = writeln!(out, "  {name:<30} {bound_status}");
            }
            out.push('\n');
        }
    }

    if report.relaxed_integrality > 0 {
        let _ = writeln!(out, "{} relaxed", crate::format::plural(report.relaxed_integrality, "integer column", "integer columns"));
    }
    if report.skipped_sos > 0 {
        let _ = writeln!(out, "{} not modelled", crate::format::plural(report.skipped_sos, "SOS constraint", "SOS constraints"));
    }
    let _ = writeln!(out, "took {}", crate::format::fmt_duration(report.duration));
    out
}

/// Most rows of each ranging table to render.
///
/// ponytail: fixed cap with a truncation notice; the export carries everything,
/// and a full table for a large model is thousands of lines nobody scrolls.
const MAX_RANGE_ROWS: usize = 200;

/// Build the display lines for the ranging pane.
///
/// `selected` is the entry highlighted in the sidebar, if any: it is shown in
/// full at the top, because the question "how far can *this* move" is usually
/// asked about the thing already under the cursor.
pub fn ranging_lines(report: &Ranging, selected: Option<&str>) -> Vec<Line<'static>> {
    let t = theme();
    let mut lines = Vec::new();

    lines.push(crate::widgets::note_line("how far each quantity moves before the optimal basis changes"));
    if let Some(objective) = report.objective_value {
        lines.push(Line::from(Span::styled(format!("  objective {objective:.6}"), Style::default().fg(t.text))));
    }

    if let Some(name) = selected
        && let Some(entry) = report.costs.iter().chain(&report.rows).find(|entry| entry.name == name)
    {
        let kind = if report.costs.iter().any(|e| e.name == name) { "objective coefficient" } else { "row activity" };
        heading(&mut lines, "Selected", "");
        lines.push(Line::from(Span::styled(
            format!("  {} \u{2014} {kind}", entry.name),
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::from(Span::styled(format!("  currently   {}", bound(entry.current)), Style::default().fg(t.text))));
        lines.push(Line::from(Span::styled(
            format!("  holds over  [{}, {}]", bound(entry.down), bound(entry.up)),
            Style::default().fg(t.text),
        )));
        lines.push(Line::from(Span::styled(
            format!("  objective   {} at the low end, {} at the high end", number(entry.down_objective, 6), number(entry.up_objective, 6)),
            Style::default().fg(t.muted),
        )));
        if !entry.contains_current() {
            lines.push(Line::from(Span::styled(
                "  the range does not bracket the current value: the basis is degenerate here".to_owned(),
                Style::default().fg(t.modified),
            )));
        }
    }

    range_table(&mut lines, "Objective coefficients", &report.costs);
    range_table(&mut lines, "Row activities", &report.rows);

    lines.push(Line::from(""));
    if report.relaxed_integrality > 0 {
        lines.push(Line::from(Span::styled(
            format!(
                "  {} relaxed: ranging reads an LP basis",
                crate::format::plural(report.relaxed_integrality, "integer column", "integer columns")
            ),
            Style::default().fg(t.modified),
        )));
    }
    if report.skipped_sos > 0 {
        lines.push(Line::from(Span::styled(
            format!("  {} not modelled", crate::format::plural(report.skipped_sos, "SOS constraint", "SOS constraints")),
            Style::default().fg(t.modified),
        )));
    }
    lines.push(Line::from(Span::styled(format!("  took {}", crate::format::fmt_duration(report.duration)), Style::default().fg(t.muted))));
    lines
}

/// One ranging table, capped with a notice.
fn range_table(lines: &mut Vec<Line<'static>>, title: &str, entries: &[RangeEntry]) {
    let t = theme();
    if entries.is_empty() {
        return;
    }
    heading(lines, title, "");
    lines.push(Line::from(Span::styled(
        format!("  {:<NAME_WIDTH$}{:>NUMBER_WIDTH$}{:>NUMBER_WIDTH$}{:>NUMBER_WIDTH$}", "name", "current", "down to", "up to"),
        Style::default().fg(t.muted).add_modifier(Modifier::BOLD),
    )));

    for entry in entries.iter().take(MAX_RANGE_ROWS) {
        lines.push(Line::from(vec![
            Span::styled(format!("  {:<NAME_WIDTH$}", truncate_with_ellipsis(&entry.name, NAME_WIDTH)), Style::default().fg(t.text)),
            Span::styled(format!("{:>NUMBER_WIDTH$}", bound(entry.current)), Style::default().fg(t.accent)),
            Span::styled(format!("{:>NUMBER_WIDTH$}", bound(entry.down)), Style::default().fg(t.muted)),
            Span::styled(format!("{:>NUMBER_WIDTH$}", bound(entry.up)), Style::default().fg(t.muted)),
        ]));
    }
    if entries.len() > MAX_RANGE_ROWS {
        lines.push(Line::from(Span::styled(
            format!("  \u{2026} {} more (w writes the full table)", entries.len() - MAX_RANGE_ROWS),
            Style::default().fg(t.muted),
        )));
    }
}

/// Plain-text form of the ranging report, for `w`. Uncapped, unlike the pane.
pub fn ranging_export(report: &Ranging) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity((report.costs.len() + report.rows.len()) * 72 + 256);
    out.push_str("Ranging\n\n");
    if let Some(objective) = report.objective_value {
        let _ = writeln!(out, "objective {objective:.6}\n");
    }

    for (title, entries) in [("objective coefficients", &report.costs), ("row activities", &report.rows)] {
        if entries.is_empty() {
            continue;
        }
        let _ = writeln!(out, "{title}:");
        let _ = writeln!(out, "{:<30}{:>16}{:>16}{:>16}{:>18}{:>18}", "name", "current", "down to", "up to", "obj at down", "obj at up");
        for entry in entries {
            let _ = writeln!(
                out,
                "{:<30}{:>16}{:>16}{:>16}{:>18}{:>18}",
                entry.name,
                number(entry.current, 6),
                bound(entry.down),
                bound(entry.up),
                number(entry.down_objective, 6),
                number(entry.up_objective, 6)
            );
        }
        out.push('\n');
    }

    if report.relaxed_integrality > 0 {
        let _ = writeln!(out, "{} relaxed", crate::format::plural(report.relaxed_integrality, "integer column", "integer columns"));
    }
    if report.skipped_sos > 0 {
        let _ = writeln!(out, "{} not modelled", crate::format::plural(report.skipped_sos, "SOS constraint", "SOS constraints"));
    }
    let _ = writeln!(out, "took {}", crate::format::fmt_duration(report.duration));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_infinite_value_reads_as_the_infinity_sign_not_rusts_inf() {
        // Ranges and the objectives at their endpoints must agree on how an
        // unbounded quantity looks, wherever it appears in these panes.
        assert_eq!(bound(f64::INFINITY), "+\u{221e}");
        assert_eq!(bound(f64::NEG_INFINITY), "-\u{221e}");
        assert_eq!(number(f64::INFINITY, 6), "+\u{221e}");
        assert_eq!(number(2.5, 2), "2.50");
    }
}
