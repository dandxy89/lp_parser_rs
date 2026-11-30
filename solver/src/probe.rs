//! Root triage of a MIP: where does the solver stand before it branches?
//!
//! A long MIP solve is usually slow for one of a few reasons, and the root
//! says which: a weak relaxation (big-M), no feasible solution (a primal
//! problem), or a bound that will not move (symmetry). The probe reads the
//! root off the solver without paying for the search:
//!
//! 1. `HiGHS`'s presolve, summarised ([`crate::presolve`]).
//! 2. The LP relaxation: its objective is the root bound before any cut, and
//!    its solution says which integer columns the relaxation leaves
//!    fractional, grouped by name family.
//! 3. The MIP stopped after its root node ([`ROOT_NODE_LIMIT`]): the dual bound once the root's cuts
//!    are in, and the incumbent the root heuristics found, if any.
//! 4. Only when the caller allows nodes, a second MIP solve with that limit,
//!    to see whether the bound moves.
//!
//! Every figure in [`ProbeMeasured`] is read from the solver. The verdicts are
//! rules of thumb over those figures ([`verdicts`]) and are labelled
//! [`Certainty::Heuristic`]; a weak bound is a reason to look at the big-M
//! rows, not a finding about them.

use std::collections::BTreeMap;
use std::ffi::CStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use lp_parser_rs::analysis::{DiagnosticsConfig, name_family};
use lp_parser_rs::model::VariableKind;
use lp_parser_rs::problem::LpProblem;

use crate::presolve::{HighsPresolveReport, PresolveLimits, presolve_built};
use crate::protocol::{
    Certainty, FractionalFamily, PresolveSummary, ProbeMeasured, ProbeOutcome, ProbeSearch, ProbeTimings, ProbeVerdict, SolverId,
    VerdictCode,
};
use crate::solve::{BuiltModel, build_highs_model, pass_model, primary_objective_constant, register_cancel, sorted_variable_ids};

/// Wall-clock limit per solve when the caller names none.
pub const DEFAULT_TIME_LIMIT: f64 = 30.0;

/// Most families a report lists.
const MAX_FAMILIES: usize = 20;

/// Gap after cuts above which the relaxation is called weak.
const WEAK_GAP: f64 = 0.10;

/// Nodes after which a stalled bound is called suspicious.
const MANY_NODES: i64 = 1000;

/// Share of the root bound-to-incumbent distance the search must close to be
/// called moving.
const STALLED_PROGRESS: f64 = 0.01;

/// Node limit of the root solve. `mip_max_nodes = 0` is *not* a root-only
/// solve: `HiGHS` stops before processing the root (status
/// `ReachedSolutionLimit`, no dual bound, no incumbent, zero nodes), so the
/// limit that stops straight after the root node is 1.
const ROOT_NODE_LIMIT: u32 = 1;

/// `HiGHS`'s `kHighsSolutionStatusFeasible`.
const SOLUTION_FEASIBLE: i64 = 2;

/// What the caller may set.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProbeParams<'a> {
    /// Wall-clock limit per solve, in seconds ([`DEFAULT_TIME_LIMIT`] when `None`).
    pub time_limit: Option<f64>,
    pub threads: Option<u32>,
    /// `HiGHS`'s `presolve` option.
    pub presolve: Option<&'a str>,
    /// Nodes to allow after the root; 0 probes the root alone.
    pub max_nodes: u32,
}

/// Why a probe produced no outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeError {
    /// The model is not one the probe can read (no integer columns, semi
    /// columns, a quadratic objective).
    Unsupported(String),
    /// `HiGHS` failed, or the probe was cancelled.
    Failed(String),
}

impl std::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported(message) | Self::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ProbeError {}

/// What one `HiGHS` solve left behind.
struct Solved {
    status: String,
    /// The objective, constant included, when a solution exists.
    objective: Option<f64>,
    dual_bound: Option<f64>,
    nodes: i64,
    columns: Vec<f64>,
    duration: Duration,
}

/// Probe `problem`.
///
/// `cancel` interrupts a running solve; the probe then fails with
/// [`ProbeError::Failed`]. `observer` is told as the relaxation and the root
/// solve begin.
///
/// # Errors
///
/// [`ProbeError::Unsupported`] when the model has no integer columns, has
/// semi-continuous columns or a quadratic objective, and [`ProbeError::Failed`]
/// when `HiGHS` rejects the model or fails, or the probe is cancelled.
pub fn probe_problem(
    problem: &LpProblem,
    params: &ProbeParams<'_>,
    solver: SolverId,
    cancel: &AtomicBool,
    observer: &mut dyn FnMut(ProbeStage),
) -> Result<ProbeOutcome, ProbeError> {
    debug_assert!(!problem.variables.is_empty(), "cannot probe a model with no variables");
    let integer_columns = integer_column_flags(problem)?;
    let constant = primary_objective_constant(problem);
    let limit = params.time_limit.unwrap_or(DEFAULT_TIME_LIMIT);
    debug_assert!(limit.is_finite() && limit >= 0.0, "the time limit was validated at the protocol boundary");

    let mut notes = Vec::new();
    let mut timings = ProbeTimings::default();

    // Built once: the presolve and every solve below start from a copy of it.
    let build_started = Instant::now();
    let built = build_highs_model(problem).map_err(ProbeError::Unsupported)?;
    if built.skipped_sos > 0 {
        notes.push(format!("{} SOS set(s) are not part of the model HiGHS sees, as in a solve", built.skipped_sos));
    }
    debug_assert_eq!(built.variable_names.len(), integer_columns.len(), "one flag per column");
    timings.build_ms = millis(build_started.elapsed());

    observer(ProbeStage::Presolve);
    let presolve = match presolve_built(&built, &PresolveLimits { time_limit: Some(limit), cancel: Some(cancel) }) {
        Ok(report) => {
            timings.presolve_ms = millis(report.duration);
            Some(PresolveSummary::from(&report))
        }
        Err(reason) => {
            notes.push(format!("presolve report unavailable: {reason}"));
            None
        }
    };
    check_cancelled(cancel)?;

    observer(ProbeStage::Relaxation);
    let relaxation = solve_relaxation(&built, params, limit, cancel, constant)?;
    timings.relaxation_ms = millis(relaxation.duration);
    let relaxation_optimal = relaxation.status == "Optimal";
    if !relaxation_optimal {
        notes.push(format!("the LP relaxation ended {}; no root bound or fractional columns are reported", relaxation.status));
    }

    observer(ProbeStage::Root);
    let root = solve_mip(&built, params, limit, ROOT_NODE_LIMIT, cancel, constant)?;
    timings.root_ms = millis(root.duration);
    if root.status == "Optimal" {
        notes.push(
            "the root solve proved optimality: presolve, cuts and heuristics closed the gap, so there is nothing to triage".to_owned(),
        );
    }

    let search = if params.max_nodes > 0 {
        observer(ProbeStage::Search);
        let searched = solve_mip(&built, params, limit, params.max_nodes, cancel, constant)?;
        timings.search_ms = millis(searched.duration);
        Some(ProbeSearch {
            max_nodes: params.max_nodes,
            status: searched.status,
            nodes: searched.nodes,
            dual_bound: searched.dual_bound,
            incumbent: searched.objective,
        })
    } else {
        None
    };

    let (fractional_columns, families) = if relaxation_optimal {
        fractional_families(&built.variable_names, &integer_columns, &relaxation.columns)
    } else {
        (0, Vec::new())
    };
    let integer_total = integer_columns.iter().filter(|flag| **flag).count();
    let families_truncated = families.len() > MAX_FAMILIES;

    let measured = ProbeMeasured {
        presolve,
        relaxation_status: relaxation.status,
        root_bound: relaxation_optimal.then_some(relaxation.objective).flatten(),
        root_status: root.status,
        bound_after_cuts: root.dual_bound,
        incumbent: root.objective,
        gap_after_cuts: relative_gap(root.objective, root.dual_bound),
        root_nodes: root.nodes,
        integer_columns: integer_total,
        fractional_columns,
        fractional_families: families.into_iter().take(MAX_FAMILIES).collect(),
        families_truncated,
        search,
    };
    let verdicts = verdicts(&measured);
    Ok(ProbeOutcome { solver, measured, verdicts, timings, notes })
}

/// A stage of a probe, reported as it begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeStage {
    Presolve,
    Relaxation,
    Root,
    Search,
}

fn check_cancelled(cancel: &AtomicBool) -> Result<(), ProbeError> {
    if cancel.load(Ordering::Relaxed) { Err(ProbeError::Failed("the probe was cancelled".to_owned())) } else { Ok(()) }
}

/// Which columns (in solver order) are integer, refusing models the probe
/// cannot read.
fn integer_column_flags(problem: &LpProblem) -> Result<Vec<bool>, ProbeError> {
    let kinds: Vec<VariableKind> = sorted_variable_ids(problem)
        .iter()
        .map(|id| problem.variables.get(id).map_or(VariableKind::Continuous, |variable| variable.kind))
        .collect();
    if let Some(index) = kinds.iter().position(|kind| matches!(kind, VariableKind::SemiContinuous | VariableKind::SemiInteger)) {
        let name = sorted_variable_ids(problem).get(index).map_or("?", |id| problem.resolve(*id));
        return Err(ProbeError::Unsupported(format!("semi-continuous column '{name}': the LP relaxation of a semi column is not defined")));
    }
    let flags: Vec<bool> = kinds.iter().map(|kind| kind.is_integer()).collect();
    if !flags.contains(&true) {
        return Err(ProbeError::Unsupported("the model has no integer or binary columns: there is no root to probe".to_owned()));
    }
    Ok(flags)
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn finite(value: f64) -> Option<f64> {
    value.is_finite().then_some(value)
}

/// Quiet `model`, then set the limits every probe solve shares.
fn configure(model: &mut highs::Model, params: &ProbeParams<'_>, limit: f64, cancel: &AtomicBool) -> Result<(), ProbeError> {
    model.make_quiet();
    set_option(model, "time_limit", limit)?;
    if let Some(threads) = params.threads {
        let threads = i32::try_from(threads).map_err(|_| ProbeError::Failed(format!("threads {threads} is out of range")))?;
        set_option(model, "threads", threads)?;
    }
    if let Some(presolve) = params.presolve {
        set_option(model, "presolve", presolve)?;
    }
    register_cancel(model, cancel).map_err(ProbeError::Failed)
}

impl From<&HighsPresolveReport> for PresolveSummary {
    fn from(report: &HighsPresolveReport) -> Self {
        Self {
            rows_before: report.rows_before,
            rows_after: report.rows_after,
            cols_before: report.cols_before,
            cols_after: report.cols_after,
            nnz_after: report.nnz_after,
            infeasible: report.infeasible,
        }
    }
}

fn set_option<V: highs::HighsOptionValue>(model: &mut highs::Model, key: &str, value: V) -> Result<(), ProbeError> {
    model.try_set_option(key, value).map_err(|status| ProbeError::Failed(format!("HiGHS rejected option {key} ({status:?})")))
}

fn run(model: highs::Model, constant: f64, cancel: &AtomicBool) -> Result<Solved, ProbeError> {
    let started = Instant::now();
    let mut solved = model.try_solve().map_err(|status| ProbeError::Failed(format!("HiGHS failed to solve the model ({status:?})")))?;
    let duration = started.elapsed();
    check_cancelled(cancel)?;

    let feasible = solved
        .int_info_value(c"primal_solution_status")
        .map_err(|status| ProbeError::Failed(format!("cannot read primal_solution_status ({status:?})")))?
        == SOLUTION_FEASIBLE;
    let dual_bound = solved
        .double_info_value(c"mip_dual_bound")
        .map_err(|status| ProbeError::Failed(format!("cannot read mip_dual_bound ({status:?})")))
        .map(finite)?;
    let nodes = int64_info(&mut solved, c"mip_node_count")?;
    Ok(Solved {
        status: format!("{:?}", solved.status()),
        objective: feasible.then(|| solved.objective_value() + constant).and_then(finite),
        dual_bound: dual_bound.map(|bound| bound + constant),
        nodes,
        columns: if feasible { solved.get_solution().columns().to_vec() } else { Vec::new() },
        duration,
    })
}

/// A 64-bit info value, which the `highs` crate's reader does not cover.
fn int64_info(solved: &mut highs::SolvedModel, name: &CStr) -> Result<i64, ProbeError> {
    let mut value: i64 = -1;
    // SAFETY: `solved` owns a live `HiGHS` instance for the whole call; `name`
    // is NUL-terminated and outlives it; `value` is a valid, writable `i64`,
    // which is what `Highs_getInt64InfoValue` stores through its last argument.
    let status = unsafe { highs_sys::Highs_getInt64InfoValue(solved.as_ptr(), name.as_ptr(), std::ptr::from_mut(&mut value).cast()) };
    if status == highs_sys::kHighsStatusError {
        return Err(ProbeError::Failed(format!("cannot read info value {name:?}")));
    }
    Ok(value)
}

fn solve_relaxation(
    built: &BuiltModel,
    params: &ProbeParams<'_>,
    limit: f64,
    cancel: &AtomicBool,
    constant: f64,
) -> Result<Solved, ProbeError> {
    let mut model = pass_model(built.row_problem.clone(), built.sense).map_err(ProbeError::Failed)?;
    relax_integrality(&mut model, built.variable_names.len())?;
    configure(&mut model, params, limit, cancel)?;
    run(model, constant, cancel)
}

/// Make every column continuous in place.
fn relax_integrality(model: &mut highs::Model, columns: usize) -> Result<(), ProbeError> {
    debug_assert!(columns > 0, "the probe refuses a model with no columns before it gets here");
    if columns == 0 {
        // The range below would be `0..=-1`, and the SAFETY argument assumes at least one entry.
        return Err(ProbeError::Unsupported("the model has no columns to relax".to_owned()));
    }
    let last = i32::try_from(columns - 1).map_err(|_| ProbeError::Failed("too many columns for HiGHS".to_owned()))?;
    let integrality = vec![highs_sys::kHighsVarTypeContinuous; columns];
    // SAFETY: `model` owns a live `HiGHS` instance; `columns > 0` was checked
    // above, and the array holds exactly `last - 0 + 1 == columns` entries,
    // which is what the range call reads.
    let status = unsafe { highs_sys::Highs_changeColsIntegralityByRange(model.as_mut_ptr(), 0, last, integrality.as_ptr()) };
    if status == highs_sys::kHighsStatusError {
        return Err(ProbeError::Failed("HiGHS would not relax the integer columns".to_owned()));
    }
    Ok(())
}

fn solve_mip(
    built: &BuiltModel,
    params: &ProbeParams<'_>,
    limit: f64,
    max_nodes: u32,
    cancel: &AtomicBool,
    constant: f64,
) -> Result<Solved, ProbeError> {
    let mut model = pass_model(built.row_problem.clone(), built.sense).map_err(ProbeError::Failed)?;
    configure(&mut model, params, limit, cancel)?;
    let nodes = i32::try_from(max_nodes).map_err(|_| ProbeError::Failed(format!("mipMaxNodes {max_nodes} is out of range")))?;
    set_option(&mut model, "mip_max_nodes", nodes)?;
    run(model, constant, cancel)
}

/// How many integer columns are fractional in `values`, and per family, most
/// fractional first.
fn fractional_families(names: &[String], integer: &[bool], values: &[f64]) -> (usize, Vec<FractionalFamily>) {
    debug_assert_eq!(names.len(), integer.len());
    debug_assert_eq!(names.len(), values.len());
    let mut families: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let mut fractional_total = 0;
    // A column is fractional when it is further than the library's integrality tolerance from an integer.
    let tolerance = DiagnosticsConfig::default().integrality_tolerance;
    for ((name, is_integer), value) in names.iter().zip(integer).zip(values) {
        if !is_integer {
            continue;
        }
        let entry = families.entry(name_family(name)).or_default();
        entry.1 += 1;
        if (value - value.round()).abs() > tolerance {
            entry.0 += 1;
            fractional_total += 1;
        }
    }
    let mut listed: Vec<FractionalFamily> = families
        .into_iter()
        .filter(|(_, (fractional, _))| *fractional > 0)
        .map(|(family, (fractional, total))| FractionalFamily { family: family.to_owned(), fractional, total })
        .collect();
    listed.sort_by(|a, b| b.fractional.cmp(&a.fractional).then_with(|| a.family.cmp(&b.family)));
    (fractional_total, listed)
}

/// `|incumbent - bound| / max(|incumbent|, |bound|, 1e-9)`.
fn relative_gap(incumbent: Option<f64>, bound: Option<f64>) -> Option<f64> {
    let (incumbent, bound) = (incumbent?, bound?);
    let scale = incumbent.abs().max(bound.abs()).max(1e-9);
    finite((incumbent - bound).abs() / scale)
}

/// Rules of thumb over `measured`, strongest first. None of them is a proof.
#[must_use]
pub fn verdicts(measured: &ProbeMeasured) -> Vec<ProbeVerdict> {
    let mut found = Vec::new();
    let mut say = |code, message: String| found.push(ProbeVerdict { code, certainty: Certainty::Heuristic, message });

    if measured.incumbent.is_none() && measured.root_status != "Infeasible" {
        say(
            VerdictCode::NoIncumbent,
            "the root heuristics found no feasible solution: a primal problem. Look at equality rows, tight capacities and \
             integer links that make feasibility hard to reach, or give the solver a start."
                .to_owned(),
        );
    }
    if let Some(gap) = measured.gap_after_cuts
        && gap > WEAK_GAP
    {
        say(
            VerdictCode::WeakBound,
            format!(
                "the root gap is {:.1}% after cuts: the relaxation is weak. Loose big-M coefficients are the usual cause; \
                 check each M against the largest value its variable can really take.",
                gap * 100.0
            ),
        );
    }
    if let Some(search) = &measured.search
        && search.nodes >= MANY_NODES
        && let (Some(root), Some(now)) = (measured.bound_after_cuts, search.dual_bound)
    {
        let reference = measured.incumbent.or(search.incumbent).unwrap_or(root);
        let distance = (reference - root).abs();
        let moved = (now - root).abs();
        if distance > 0.0 && moved / distance < STALLED_PROGRESS {
            say(
                VerdictCode::Symmetry,
                format!(
                    "after {} nodes the bound moved {:.2}% of the way from the root bound to the incumbent: a stalled bound \
                     over many nodes often means symmetric columns. Look for interchangeable machines, vehicles or periods.",
                    search.nodes,
                    moved / distance * 100.0
                ),
            );
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solver() -> SolverId {
        SolverId { name: "HiGHS".to_owned(), version: "test".to_owned(), helper: "lp-highs test".to_owned() }
    }

    fn probe(source: &str, params: &ProbeParams<'_>) -> Result<ProbeOutcome, ProbeError> {
        let problem = LpProblem::parse(source).expect("fixture parses");
        probe_problem(&problem, params, solver(), &AtomicBool::new(false), &mut |_| {})
    }

    /// Fixed-charge covering with a big-M of 1000 linking `x` to `y`; the
    /// demand of 50 per site means each open site really needs `x <= 50`, so
    /// the relaxation opens 5% of a site.
    const BIG_M: &str = "Minimize\n obj: 100 y1 + 100 y2 + x1 + x2\nSubject To\n demand: x1 + x2 >= 50\n link1: x1 - 1000 y1 <= 0\n link2: x2 - 1000 y2 <= 0\nBinary\n y1 y2\nEnd";

    #[test]
    fn a_small_big_m_model_shows_the_weak_relaxation_and_the_cuts_that_fix_it() {
        let outcome = probe(BIG_M, &ProbeParams::default()).expect("probes");
        let m = &outcome.measured;

        assert_eq!(m.relaxation_status, "Optimal");
        // Opening 5% of one site covers the demand: 0.05 * 100 + 50.
        let root = m.root_bound.expect("root bound");
        assert!((root - 55.0).abs() < 1e-6, "LP bound is 55, got {root}");
        // One site must open: 100 + 50.
        let incumbent = m.incumbent.expect("the root heuristics find the obvious solution");
        assert!((incumbent - 150.0).abs() < 1e-6, "incumbent {incumbent}");
        // Cuts close the whole gap on a model this small.
        assert!((m.bound_after_cuts.expect("a bound") - 150.0).abs() < 1e-6);
        assert_eq!(m.root_status, "Optimal");
        assert!(outcome.verdicts.is_empty(), "a closed gap is not a verdict");
        assert!(outcome.notes.iter().any(|n| n.contains("proved optimality")), "{:?}", outcome.notes);
        assert_eq!(m.integer_columns, 2);
        assert_eq!(m.fractional_columns, 1, "one y is fractional at the relaxation: {m:?}");
        assert_eq!(m.fractional_families, [FractionalFamily { family: "y".to_owned(), fractional: 1, total: 2 }]);
        assert!(m.presolve.is_some());
        assert!(m.search.is_none());
    }

    #[test]
    fn the_verdict_follows_the_measured_gap_and_is_labelled_heuristic() {
        let weak = ProbeMeasured { gap_after_cuts: Some(0.63), incumbent: Some(150.0), bound_after_cuts: Some(55.0), ..measured() };
        let found = verdicts(&weak);
        assert_eq!(found.iter().map(|v| v.code).collect::<Vec<_>>(), [VerdictCode::WeakBound]);
        assert!(found.iter().all(|v| v.certainty == Certainty::Heuristic));
        assert!(found[0].message.contains("63.0%") && found[0].message.contains("big-M"), "{}", found[0].message);

        let tight = ProbeMeasured { gap_after_cuts: Some(0.02), incumbent: Some(150.0), bound_after_cuts: Some(147.0), ..measured() };
        assert!(verdicts(&tight).is_empty(), "a small gap is not a verdict");
    }

    #[test]
    fn no_incumbent_is_a_primal_problem() {
        let found = verdicts(&ProbeMeasured { incumbent: None, ..measured() });
        assert_eq!(found.iter().map(|v| v.code).collect::<Vec<_>>(), [VerdictCode::NoIncumbent]);
        let infeasible = verdicts(&ProbeMeasured { incumbent: None, root_status: "Infeasible".to_owned(), ..measured() });
        assert!(infeasible.is_empty(), "an infeasible model is not a heuristics failure");
    }

    #[test]
    fn a_bound_that_will_not_move_over_many_nodes_reads_as_symmetry() {
        let search = |nodes, dual_bound| ProbeSearch {
            max_nodes: 5000,
            status: "x".to_owned(),
            nodes,
            dual_bound: Some(dual_bound),
            incumbent: None,
        };
        let base = ProbeMeasured { incumbent: Some(100.0), bound_after_cuts: Some(50.0), gap_after_cuts: Some(0.0), ..measured() };

        let stalled = ProbeMeasured { search: Some(search(4000, 50.1)), ..base.clone() };
        assert_eq!(verdicts(&stalled).iter().map(|v| v.code).collect::<Vec<_>>(), [VerdictCode::Symmetry]);
        let moving = ProbeMeasured { search: Some(search(4000, 80.0)), ..base.clone() };
        assert!(verdicts(&moving).is_empty(), "a moving bound is not a verdict");
        let few = ProbeMeasured { search: Some(search(10, 50.1)), ..base };
        assert!(verdicts(&few).is_empty(), "too few nodes to judge");
    }

    #[test]
    fn allowing_nodes_runs_a_search_after_the_root() {
        let outcome = probe(BIG_M, &ProbeParams { max_nodes: 100, ..ProbeParams::default() }).expect("probes");
        let search = outcome.measured.search.expect("a search was requested");
        assert_eq!(search.max_nodes, 100);
        assert_eq!(search.status, "Optimal");
        assert!((search.incumbent.expect("solved") - 150.0).abs() < 1e-6);
    }

    #[test]
    fn a_maximisation_keeps_its_sign() {
        let source = "Maximize\n obj: 5 x + 4 y\nSubject To\n c1: 6 x + 4 y <= 24\n c2: x + 2 y <= 6\nGenerals\n x y\nEnd";
        let m = probe(source, &ProbeParams::default()).expect("probes").measured;
        // LP optimum 21 at (3, 1.5); the integer optimum is 20.
        assert!((m.root_bound.expect("bound") - 21.0).abs() < 1e-6, "{m:?}");
        assert!(m.bound_after_cuts.expect("bound") >= 20.0 - 1e-6, "{m:?}");
    }

    #[test]
    fn a_continuous_model_is_not_probed() {
        let error = probe("Minimize\n obj: x\nSubject To\n c1: x >= 1\nEnd", &ProbeParams::default()).expect_err("no integers");
        assert!(matches!(&error, ProbeError::Unsupported(m) if m.contains("no integer")), "{error}");
    }

    #[test]
    fn a_semi_continuous_model_is_not_probed() {
        let source = "Minimize\n obj: x + y\nSubject To\n c1: x + y >= 3\nBounds\n 2 <= x <= 5\nGenerals\n y\nSemi-continuous\n x\nEnd";
        let error = probe(source, &ProbeParams::default()).expect_err("semi column");
        assert!(matches!(&error, ProbeError::Unsupported(m) if m.contains("semi-continuous column 'x'")), "{error}");
    }

    #[test]
    fn presolve_runs_under_the_probe_limits() {
        let problem = LpProblem::parse(
            "Minimize\n obj: x + y + 5 u\nSubject To\n c1: x + y >= 3\n c2: x - 100 u <= 0\nBounds\n x <= 50\n y <= 50\nBinary\n u\nEnd",
        )
        .expect("fixture parses");
        let built = build_highs_model(&problem).expect("a plain MIP builds");
        let cancel = AtomicBool::new(false);
        let limits = PresolveLimits { time_limit: Some(10.0), cancel: Some(&cancel) };
        let first = presolve_built(&built, &limits).expect("presolves under a generous limit");
        // The build is shared, not consumed: a second presolve and a solve can start from it.
        let second = presolve_built(&built, &PresolveLimits::default()).expect("the built model is reusable");
        assert_eq!((first.rows_after, first.cols_after), (second.rows_after, second.cols_after));
    }

    #[test]
    fn the_wire_certainty_is_the_librarys() {
        // `protocol::Certainty` is built without the library, so it is a copy; its wire name must stay the library's.
        let wire = serde_json::to_value(Certainty::Heuristic).expect("serialises");
        assert_eq!(wire, serde_json::json!(lp_parser_rs::analysis::Certainty::Heuristic.as_str()));
    }

    #[test]
    fn a_set_cancel_flag_fails_the_probe() {
        let problem = LpProblem::parse(BIG_M).expect("fixture parses");
        let error = probe_problem(&problem, &ProbeParams::default(), solver(), &AtomicBool::new(true), &mut |_| {}).expect_err("cancelled");
        assert!(matches!(&error, ProbeError::Failed(m) if m.contains("cancelled")), "{error}");
    }

    #[test]
    fn an_infeasible_mip_reports_no_bound_instead_of_failing() {
        let source = "Minimize\n obj: x\nSubject To\n c1: x >= 2\n c2: x <= 1\nGenerals\n x\nEnd";
        let outcome = probe(source, &ProbeParams::default()).expect("an infeasible model still probes");
        assert!(outcome.measured.incumbent.is_none());
        assert!(outcome.verdicts.is_empty(), "{:?}", outcome.verdicts);
    }

    /// Uncapacitated facility location with the aggregated big-M link
    /// `sum_i x_i_j <= 1000 y_j`: the relaxation opens every site at 0.03.
    fn facility_location(sites: usize, customers: usize) -> String {
        let fixed = (0..sites).map(|j| format!("{} y{j}", 800 + 37 * j));
        let shipping = (0..customers).flat_map(|i| (0..sites).map(move |j| format!("{} x{i}_{j}", 5 + (i * 7 + j * 13 + i * j) % 41)));
        let objective = fixed.chain(shipping).collect::<Vec<_>>().join(" + ");
        let serve = (0..customers).map(|i| {
            let row = (0..sites).map(|j| format!("x{i}_{j}")).collect::<Vec<_>>().join(" + ");
            format!(" serve{i}: {row} = 1")
        });
        let link = (0..sites).map(|j| {
            let row = (0..customers).map(|i| format!("10 x{i}_{j}")).collect::<Vec<_>>().join(" + ");
            format!(" link{j}: {row} - 1000 y{j} <= 0")
        });
        let rows = serve.chain(link).collect::<Vec<_>>().join("\n");
        let binaries = (0..sites).map(|j| format!("y{j}")).collect::<Vec<_>>().join(" ");
        format!("Minimize\n obj: {objective}\nSubject To\n{rows}\nBinary\n {binaries}\nEnd\n")
    }

    #[test]
    fn a_loose_big_m_leaves_a_gap_after_cuts_and_is_reported() {
        let outcome = probe(&facility_location(10, 30), &ProbeParams::default()).expect("probes");
        let m = &outcome.measured;

        // The LP relaxation opens every site at 3%; the root cuts lift the bound a long way
        // but cannot close the gap to the incumbent the heuristics found.
        let root = m.root_bound.expect("root bound");
        assert!((root - 545.59).abs() < 0.01, "LP bound {root}");
        let after = m.bound_after_cuts.expect("bound after cuts");
        assert!(after > root + 100.0, "cuts lift the bound: {root} -> {after}");
        let incumbent = m.incumbent.expect("the heuristics find a solution");
        assert!(incumbent >= after - 1e-6, "a minimisation incumbent never beats the bound: {incumbent} < {after}");
        let gap = m.gap_after_cuts.expect("a gap");
        assert!((gap - (incumbent - after) / incumbent).abs() < 1e-9, "{gap}");
        assert!(gap > WEAK_GAP, "{gap}");

        assert_eq!(m.integer_columns, 10);
        let y = m.fractional_families.iter().find(|f| f.family == "y").expect("the y columns are fractional");
        assert_eq!(y.total, 10);
        assert!(y.fractional >= 1, "{y:?}");
        assert_eq!(m.fractional_columns, y.fractional, "only the integer columns count: {m:?}");

        assert_eq!(outcome.verdicts.iter().map(|v| v.code).collect::<Vec<_>>(), [VerdictCode::WeakBound], "{:?}", outcome.verdicts);
        assert!(outcome.verdicts.iter().all(|v| v.certainty == Certainty::Heuristic));
    }

    fn measured() -> ProbeMeasured {
        ProbeMeasured {
            presolve: None,
            relaxation_status: "Optimal".to_owned(),
            root_bound: Some(0.0),
            root_status: "ReachedNodeLimit".to_owned(),
            bound_after_cuts: Some(0.0),
            incumbent: Some(0.0),
            gap_after_cuts: None,
            root_nodes: 1,
            integer_columns: 1,
            fractional_columns: 0,
            fractional_families: Vec::new(),
            families_truncated: false,
            search: None,
        }
    }
}
