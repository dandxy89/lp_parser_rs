//! MIP probe pane (`O`): where a MIP stands at its root.
//!
//! Two blocks, kept apart on purpose. *Measured* is read off the solver: the
//! LP relaxation's bound, the bound after the root's cuts, the incumbent, what
//! presolve removed, and which integer columns are fractional. *Heuristic
//! reading* is a rule of thumb over those figures and says so; a weak bound is
//! a reason to look at the big-M rows, not a finding about them.

use lp_highs::protocol::{ProbeOutcome, ProbeVerdict};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::format::{fmt_duration, fmt_num, plural};
use crate::theme::theme;

const MEASURED: &str = "Measured (read from HiGHS)";
const HEURISTIC: &str = "Heuristic reading (rules of thumb, not findings)";

fn number(value: Option<f64>) -> String {
    value.map_or_else(|| "\u{2014}".to_owned(), fmt_num)
}

fn percent(value: Option<f64>) -> String {
    value.map_or_else(|| "\u{2014}".to_owned(), |gap| format!("{:.1}%", gap * 100.0))
}

/// The measured rows as `(label, value)`.
fn measured_rows(outcome: &ProbeOutcome) -> Vec<(&'static str, String)> {
    let m = &outcome.measured;
    let mut rows = Vec::new();
    rows.push((
        "presolve",
        m.presolve.map_or_else(
            || "unavailable".to_owned(),
            |p| {
                if p.infeasible {
                    "proved the model infeasible".to_owned()
                } else {
                    format!(
                        "{} \u{2192} {} rows, {} \u{2192} {} columns, {} non-zeros left",
                        p.rows_before, p.rows_after, p.cols_before, p.cols_after, p.nnz_after
                    )
                }
            },
        ),
    ));
    rows.push(("LP relaxation", format!("{} \u{b7} root bound {}", m.relaxation_status, number(m.root_bound))));
    rows.push((
        "root MIP solve",
        format!("{} \u{b7} {}", m.root_status, plural(usize::try_from(m.root_nodes).unwrap_or(0), "node", "nodes")),
    ));
    rows.push(("bound after cuts", number(m.bound_after_cuts)));
    rows.push(("incumbent", number(m.incumbent)));
    rows.push(("gap after cuts", percent(m.gap_after_cuts)));
    rows.push((
        "fractional integers",
        format!("{} of {} at the LP relaxation", m.fractional_columns, plural(m.integer_columns, "integer column", "integer columns")),
    ));
    if let Some(search) = &m.search {
        rows.push((
            "search past the root",
            format!(
                "{} \u{b7} {} \u{b7} bound {} \u{b7} incumbent {}",
                search.status,
                plural(usize::try_from(search.nodes).unwrap_or(0), "node", "nodes"),
                number(search.dual_bound),
                number(search.incumbent)
            ),
        ));
    }
    let t = &outcome.timings;
    rows.push((
        "took",
        format!(
            "presolve {}, relaxation {}, root {}{}",
            fmt_duration(std::time::Duration::from_millis(t.presolve_ms)),
            fmt_duration(std::time::Duration::from_millis(t.relaxation_ms)),
            fmt_duration(std::time::Duration::from_millis(t.root_ms)),
            if m.search.is_some() {
                format!(", search {}", fmt_duration(std::time::Duration::from_millis(t.search_ms)))
            } else {
                String::new()
            }
        ),
    ));
    rows
}

/// `family  fractional/total` rows.
fn family_rows(outcome: &ProbeOutcome) -> Vec<String> {
    let m = &outcome.measured;
    let mut rows: Vec<String> =
        m.fractional_families.iter().map(|f| format!("{:<24} {:>6} of {}", f.family, f.fractional, f.total)).collect();
    if m.families_truncated {
        rows.push("(more families not shown)".to_owned());
    }
    rows
}

fn verdict_text(verdict: &ProbeVerdict) -> String {
    format!("{:?}: {}", verdict.code, verdict.message)
}

/// The pane's lines.
pub fn build_lines(outcome: &ProbeOutcome) -> Vec<Line<'static>> {
    let t = theme();
    let heading = |text: &str| Line::from(Span::styled(format!("  {text}"), Style::default().fg(t.accent).add_modifier(Modifier::BOLD)));
    let mut lines = vec![heading(MEASURED), Line::from("")];
    for (label, value) in measured_rows(outcome) {
        lines.push(Line::from(vec![
            Span::styled(format!("  {label:<22}"), Style::default().fg(t.muted)),
            Span::styled(value, Style::default().fg(t.text)),
        ]));
    }
    let families = family_rows(outcome);
    if !families.is_empty() {
        lines.push(Line::from(""));
        lines.push(heading("Fractional integer columns by name family"));
        lines.extend(families.into_iter().map(|row| Line::from(Span::styled(format!("  {row}"), Style::default().fg(t.text)))));
    }
    lines.push(Line::from(""));
    lines.push(heading(HEURISTIC));
    lines.push(Line::from(""));
    if outcome.verdicts.is_empty() {
        lines.push(crate::widgets::note_line("nothing stands out at the root"));
    }
    for verdict in &outcome.verdicts {
        lines.push(Line::from(Span::styled(format!("  {}", verdict_text(verdict)), Style::default().fg(t.modified))));
    }
    for note in &outcome.notes {
        lines.push(Line::from(""));
        lines.push(crate::widgets::note_line(note));
    }
    lines
}

/// Plain-text form of the pane, for `w`.
pub fn export_text(outcome: &ProbeOutcome) -> String {
    use std::fmt::Write as _;

    let mut out = format!("MIP probe\n\n{MEASURED}\n");
    for (label, value) in measured_rows(outcome) {
        writeln!(out, "{label:<22}{value}").expect("writing into a String cannot fail");
    }
    let families = family_rows(outcome);
    if !families.is_empty() {
        out.push_str("\nFractional integer columns by name family\n");
        for row in families {
            writeln!(out, "{row}").expect("writing into a String cannot fail");
        }
    }
    writeln!(out, "\n{HEURISTIC}").expect("writing into a String cannot fail");
    if outcome.verdicts.is_empty() {
        out.push_str("nothing stands out at the root\n");
    }
    for verdict in &outcome.verdicts {
        writeln!(out, "{}", verdict_text(verdict)).expect("writing into a String cannot fail");
    }
    for note in &outcome.notes {
        writeln!(out, "\n{note}").expect("writing into a String cannot fail");
    }
    out
}

#[cfg(test)]
mod tests {
    use lp_parser_rs::problem::LpProblem;

    use super::*;

    fn outcome(source: &str) -> ProbeOutcome {
        let problem = LpProblem::parse(source).expect("fixture parses");
        let solver = lp_highs::protocol::SolverId { name: "HiGHS".to_owned(), version: "test".to_owned(), helper: "test".to_owned() };
        lp_highs::probe::probe_problem(
            &problem,
            &lp_highs::probe::ProbeParams::default(),
            solver,
            &std::sync::atomic::AtomicBool::new(false),
            &mut |_| {},
        )
        .expect("probes")
    }

    const BIG_M: &str = "Minimize\n obj: 100 y1 + 100 y2 + x1 + x2\nSubject To\n demand: x1 + x2 >= 50\n link1: x1 - 1000 y1 <= 0\n link2: x2 - 1000 y2 <= 0\nBinary\n y1 y2\nEnd";

    #[test]
    fn the_export_separates_what_was_measured_from_what_is_guessed() {
        let text = export_text(&outcome(BIG_M));
        let measured = text.find(MEASURED).expect("a measured block");
        let heuristic = text.find(HEURISTIC).expect("a heuristic block");
        assert!(measured < heuristic, "{text}");
        assert!(text[measured..heuristic].contains("root bound 55"), "{text}");
        assert!(text[measured..heuristic].contains("y "), "the fractional family is named: {text}");
    }

    #[test]
    fn the_pane_has_a_line_per_measurement() {
        let lines = build_lines(&outcome(BIG_M));
        let text: Vec<String> = lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>()).collect();
        assert!(text.iter().any(|l| l.contains("bound after cuts")), "{text:?}");
        assert!(text.iter().any(|l| l.contains(HEURISTIC)), "{text:?}");
    }
}
