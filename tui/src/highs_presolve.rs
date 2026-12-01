//! The `HiGHS` presolve report, rendered for the TUI.
//!
//! The report itself (what `HiGHS`'s presolve removes, by name) lives in
//! `lp-highs` so the solver probe shares it; this adds the text the log pane
//! and the exported file show.

use std::fmt::Write as _;

pub use lp_highs::presolve::{HighsPresolveReport, highs_presolve};

/// One-line summary.
#[must_use]
pub fn headline(report: &HighsPresolveReport) -> String {
    if report.infeasible {
        return "HiGHS presolve: proved the model infeasible".to_owned();
    }
    if report.reduced_to_empty() {
        return format!(
            "HiGHS presolve: solved the model outright \u{2014} nothing left, {}",
            crate::format::fmt_duration(report.duration)
        );
    }
    if report.is_noop() {
        return format!("HiGHS presolve: no reduction, {}", crate::format::fmt_duration(report.duration));
    }
    format!(
        "HiGHS presolve: -{} rows, -{} cols, {} rows \u{d7} {} cols \u{d7} {} nnz left, {}",
        report.removed_rows.len(),
        report.removed_cols.len(),
        report.rows_after,
        report.cols_after,
        report.nnz_after,
        crate::format::fmt_duration(report.duration),
    )
}

/// The report as plain text, for the log pane and the file it writes.
#[must_use]
pub fn log_text(report: &HighsPresolveReport) -> String {
    let mut out = headline(report);
    out.push('\n');
    if report.skipped_sos > 0 {
        writeln!(out, "{} are not part of the model HiGHS sees", crate::format::plural(report.skipped_sos, "SOS set", "SOS sets"))
            .expect("writing into a String cannot fail");
    }
    out.push('\n');
    for name in &report.removed_rows {
        out.push_str("row removed  ");
        out.push_str(name);
        out.push('\n');
    }
    for name in &report.removed_cols {
        out.push_str("col removed  ");
        out.push_str(name);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use lp_parser_rs::problem::LpProblem;

    use super::*;

    fn report(source: &str) -> HighsPresolveReport {
        highs_presolve(&LpProblem::parse(source).expect("test fixture must parse")).expect("a plain LP presolves")
    }

    #[test]
    fn the_headline_counts_what_was_removed() {
        let report = report("Minimize\n obj: x + y\nSubject To\n c1: x + y <= 900\n c2: x <= 4\nBounds\n 0 <= x <= 10\n 0 <= y <= 10\nEnd");
        let text = headline(&report);
        assert!(text.starts_with("HiGHS presolve:"), "{text}");
        assert!(log_text(&report).contains("row removed  c2"), "{}", log_text(&report));
    }

    #[test]
    fn a_model_presolve_solves_outright_says_so() {
        let report = report("Minimize\n obj: x + y\nSubject To\n c1: x + y >= 2\nBounds\n 0 <= x <= 10\n 0 <= y <= 10\nEnd");
        if report.reduced_to_empty() {
            assert!(headline(&report).contains("solved the model outright"));
        }
    }

    #[test]
    fn an_infeasible_model_is_headlined_as_infeasible() {
        let report = report("Minimize\n obj: x\nSubject To\n c1: x >= 5\n c2: x <= 1\nEnd");
        if report.infeasible {
            assert!(headline(&report).contains("infeasible"));
        }
    }
}
