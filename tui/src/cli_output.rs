//! Non-interactive summary output for `--summary` mode.
//!
//! Prints a structured text report to stdout and exits without launching the TUI.

use std::sync::OnceLock;

use lp_parser_rs::analysis::{IssueSeverity, ProblemAnalysis};
use lp_parser_rs::config::DiagnosticsSettings;
use lp_parser_rs::problem::LpProblem;

use crate::diff_model::LpDiffReport;

/// Maximum number of analysis issues listed in the inspect `--summary` output.
const MAX_SUMMARY_ISSUES: usize = 20;

/// The `[diagnostics]` settings from the configuration files, set once at start-up.
static DIAGNOSTICS: OnceLock<DiagnosticsSettings> = OnceLock::new();

/// Use `settings` for the diagnostics counts in the summary. Later calls are ignored.
pub fn set_diagnostics(settings: DiagnosticsSettings) {
    // A second call would only repeat the same start-up configuration.
    if DIAGNOSTICS.set(settings).is_err() {
        debug_assert!(false, "set_diagnostics called twice");
    }
}

/// One line counting a model's coded diagnostics by severity, or why there is none.
/// Honours the configured thresholds, `min_severity`, `disabled` codes and `heuristics`.
fn diagnostics_line(problem: &LpProblem) -> String {
    let settings = DIAGNOSTICS.get().cloned().unwrap_or_else(|| lp_parser_rs::config::Config::default().diagnostics());
    let all = match problem.diagnostics_with_config(&settings.config) {
        Ok(all) => all,
        Err(error) => return format!("unavailable ({error})"),
    };
    let filter = settings.filter();
    let count = |severity| all.diagnostics.iter().filter(|d| d.severity == severity && filter.keeps(d)).count();
    format!("{} errors, {} warnings, {} info", count(IssueSeverity::Error), count(IssueSeverity::Warning), count(IssueSeverity::Info))
}

/// Print a structured summary of the diff report to stdout.
pub fn print_summary(report: &LpDiffReport, problem1: &LpProblem, problem2: &LpProblem) {
    let summary = report.summary();

    println!("LP Diff: {} vs {}", report.file1, report.file2);
    if !report.options_summary.is_default() {
        println!("Options: {}", report.options_summary);
    }
    println!();

    let var = &summary.variables;
    let con = &summary.constraints;
    let obj = &summary.objectives;

    println!("Variables:    +{:<3} -{:<3} ~{:<3} >{:<3} ({} unchanged)", var.added, var.removed, var.modified, var.renamed, var.unchanged);
    println!("Constraints:  +{:<3} -{:<3} ~{:<3} >{:<3} ({} unchanged)", con.added, con.removed, con.modified, con.renamed, con.unchanged);
    println!("Objectives:   +{:<3} -{:<3} ~{:<3} >{:<3} ({} unchanged)", obj.added, obj.removed, obj.modified, obj.renamed, obj.unchanged);
    println!();
    println!("Renamed: {} (counted once, excluded from added/removed)", summary.aggregate_counts().renamed);
    println!("Total: {} changes", summary.total_changes());
    println!();
    println!("Diagnostics:");
    println!("  {}: {}", report.file1, diagnostics_line(problem1));
    println!("  {}: {}", report.file2, diagnostics_line(problem2));
}

/// Print a structured single-file inspect summary to stdout: model counts and
/// the top structural-analysis issues.
pub fn print_inspect_summary(file: &str, problem: &LpProblem, analysis: &ProblemAnalysis) {
    println!("LP Inspect: {file}");
    if let Some(name) = problem.name() {
        println!("Name:  {name}");
    }
    println!("Sense: {}", problem.sense);
    println!();

    println!("Variables:    {}", problem.variable_count());
    println!("Constraints:  {}", problem.constraint_count());
    println!("Objectives:   {}", problem.objective_count());
    println!("Non-zeros:    {}", analysis.summary.total_nonzeros);
    println!("Density:      {:.4}%", analysis.summary.density * 100.0);
    println!("Diagnostics:  {}", diagnostics_line(problem));
    println!();

    if analysis.issues.is_empty() {
        println!("Issues: none");
        return;
    }
    println!("Issues: {}", analysis.issues.len());
    for issue in analysis.issues.iter().take(MAX_SUMMARY_ISSUES) {
        println!("  [{}] {}", issue.severity, issue.message);
    }
    if analysis.issues.len() > MAX_SUMMARY_ISSUES {
        println!("  ... ({} more)", analysis.issues.len() - MAX_SUMMARY_ISSUES);
    }
}
