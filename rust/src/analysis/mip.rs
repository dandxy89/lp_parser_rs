//! Static MIP structure checks.
//!
//! One pass classifies every ordinary row against the variable kinds, runs a
//! few rounds of bound propagation (see [`super::propagate`]) and reports the
//! structure that makes a mixed-integer model slow: loose or unverifiable big-M
//! coefficients, weak aggregated links, binaries that propagation fixes, rows
//! that propagation makes redundant and integer variables with huge domains.
//!
//! Every bound used is either declared in the file or follows from the rows as
//! written; nothing is assumed about variables without a bound. A model with no
//! integer variable gets no findings.

// Coefficients, right-hand sides and propagated bounds are compared exactly on
// purpose: a coefficient of 1 or a box that collapsed to one value either is so
// or is not.
#![allow(clippy::float_cmp)]

use rustc_hash::FxHashMap;

use super::diagnostics::{
    Ctx, DiagnosticCode, DiagnosticSubject, DiagnosticsConfig, RelatedSubject, Sink, SubjectSite, Suggestion, fmt_num,
};
use super::domains::activity_domain;
use super::propagate::{self, Domains, bounded_above, bounded_below, row_terms};
use crate::error::LpResult;
use crate::interner::NameId;
use crate::model::{ComparisonOp, Constraint, ConstraintClass, Variable, VariableKind};
use crate::problem::LpProblem;

/// Round `value` (positive, finite) up to 12 significant digits, so a suggested
/// coefficient carries no float noise and is never below the proven minimum.
fn round_up(value: f64) -> f64 {
    debug_assert!(value.is_finite() && value > 0.0, "only positive finite magnitudes are rounded");
    let digits = value.log10().floor();
    let scale = 10_f64.powf(11.0 - digits);
    let rounded = (value * scale).ceil() / scale;
    if rounded.is_finite() { rounded } else { value }
}

/// General integer domains wider than this are reported.
const WIDE_INTEGER_RANGE: f64 = 1e4;

/// Relative slack before a computed looseness counts: below it the coefficient is already tight.
const TIGHT_SLACK: f64 = 1e-9;

/// Most rows re-propagated without themselves to confirm `row-redundant-after-propagation`.
const MAX_REDUNDANCY_RECHECKS: usize = 256;

/// Most big-M rows re-propagated without themselves. Past it a row is checked against
/// the declared bounds only, which is sound but finds less.
const MAX_SWITCH_RECHECKS: usize = 256;

/// What a row is, for the census and the big-M checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowClass {
    SetPacking,
    SetPartitioning,
    SetCovering,
    VariableUpperBound,
    BigM,
    Knapsack,
    Precedence,
    Other,
}

impl RowClass {
    const ALL: [Self; 8] = [
        Self::SetPacking,
        Self::SetPartitioning,
        Self::SetCovering,
        Self::VariableUpperBound,
        Self::BigM,
        Self::Knapsack,
        Self::Precedence,
        Self::Other,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::SetPacking => "set packing",
            Self::SetPartitioning => "set partitioning",
            Self::SetCovering => "set covering",
            Self::VariableUpperBound => "variable upper bound",
            Self::BigM => "big-M",
            Self::Knapsack => "knapsack",
            Self::Precedence => "precedence",
            Self::Other => "other",
        }
    }
}

/// Whether a variable is 0/1 as declared: binary, or an integer bounded to exactly [0, 1].
fn is_binary(ctx: &Ctx<'_>, variable: &Variable) -> bool {
    variable.kind.is_integer() && activity_domain(ctx, variable) == (0.0, 1.0)
}

/// A row rewritten as `sum a_j x_j <= rhs`.
struct LeRow {
    /// `-1` when the row was `>=` and has been negated, else `1`.
    sign: f64,
    terms: Vec<(NameId, f64)>,
    rhs: f64,
}

/// The `<=` form of a one-sided standard row; `None` for equalities.
fn le_form(terms: &[(NameId, f64)], operator: ComparisonOp, rhs: f64) -> Option<LeRow> {
    debug_assert!(rhs.is_finite(), "callers filter non-finite right-hand sides");
    if bounded_above(operator) && bounded_below(operator) {
        return None;
    }
    let sign = if bounded_below(operator) { -1.0 } else { 1.0 };
    Some(LeRow { sign, terms: terms.iter().map(|&(id, a)| (id, sign * a)).collect(), rhs: sign * rhs })
}

/// One binary term and a continuous remainder.
struct Switch {
    /// The binary variable.
    binary: NameId,
    /// Its coefficient in the `<=` form.
    m: f64,
    /// The continuous terms.
    rest: Vec<(NameId, f64)>,
}

fn find_switch(ctx: &Ctx<'_>, row: &LeRow) -> Option<Switch> {
    let mut binary = None;
    let mut rest = Vec::with_capacity(row.terms.len());
    for &(id, a) in &row.terms {
        let variable = ctx.problem.variables.get(&id)?;
        if is_binary(ctx, variable) {
            if binary.replace((id, a)).is_some() {
                return None;
            }
        } else if variable.kind == VariableKind::Continuous {
            rest.push((id, a));
        } else {
            return None;
        }
    }
    let (binary, m) = binary?;
    (!rest.is_empty()).then_some(Switch { binary, m, rest })
}

/// Classify one-sided and equality rows alike.
fn classify(ctx: &Ctx<'_>, terms: &[(NameId, f64)], operator: ComparisonOp, rhs: f64, ratio: f64) -> RowClass {
    let problem = ctx.problem;
    let kinds: Vec<(bool, bool)> = terms
        .iter()
        .map(|(id, _)| problem.variables.get(id).map_or((false, false), |v| (is_binary(ctx, v), v.kind.is_integer())))
        .collect();
    let all_binary = kinds.iter().all(|k| k.0);
    if terms.len() >= 2 && all_binary && terms.iter().all(|t| t.1 == 1.0) && rhs == 1.0 {
        return match operator {
            ComparisonOp::EQ => RowClass::SetPartitioning,
            ComparisonOp::LT | ComparisonOp::LTE => RowClass::SetPacking,
            ComparisonOp::GT | ComparisonOp::GTE => RowClass::SetCovering,
        };
    }
    let one_sided = operator != ComparisonOp::EQ;
    let binaries = kinds.iter().filter(|k| k.0).count();
    let others_continuous = terms
        .iter()
        .zip(&kinds)
        .filter(|(_, k)| !k.0)
        .all(|((id, _), _)| problem.variables.get(id).is_some_and(|v| v.kind == VariableKind::Continuous));
    if one_sided && binaries == 1 && terms.len() >= 2 && others_continuous {
        let m = terms.iter().zip(&kinds).find(|(_, k)| k.0).map_or(0.0, |(t, _)| t.1.abs());
        let rest_max = terms.iter().zip(&kinds).filter(|(_, k)| !k.0).map(|(t, _)| t.1.abs()).fold(0.0, f64::max);
        if terms.len() == 2 && rhs == 0.0 && terms[0].1.signum() != terms[1].1.signum() {
            return RowClass::VariableUpperBound;
        }
        if m >= ratio * rest_max {
            return RowClass::BigM;
        }
    }
    if one_sided && terms.len() >= 2 && kinds.iter().all(|k| k.1) {
        let le = if matches!(operator, ComparisonOp::GT | ComparisonOp::GTE) { -1.0 } else { 1.0 };
        if terms.iter().all(|t| le * t.1 > 0.0) && le * rhs > 0.0 {
            return RowClass::Knapsack;
        }
    }
    if one_sided && terms.len() == 2 && binaries == 0 {
        let (a, b) = (terms[0].1, terms[1].1);
        if a * b < 0.0 && (a.abs() - b.abs()).abs() <= TIGHT_SLACK * a.abs().max(b.abs()) {
            return RowClass::Precedence;
        }
    }
    RowClass::Other
}

/// A remainder term with no finite bound on the side that matters.
struct Unbounded {
    variable: NameId,
    /// The term's maximum is infinite for want of a lower bound (negative coefficient), not an upper one.
    needs_lower: bool,
}

/// Maximum of the continuous remainder over `domains`, or the first term that makes it infinite.
fn rest_supremum(ctx: &Ctx<'_>, domains: &Domains, switch: &Switch) -> Result<f64, Unbounded> {
    let activity = propagate::row_activity(&switch.rest, |id| domains.get(ctx.problem, id).unwrap_or((0.0, f64::INFINITY)));
    activity.max.total().ok_or_else(|| {
        let (&(variable, coefficient), _) = switch
            .rest
            .iter()
            .zip(&activity.parts)
            .find(|(_, part)| part.1 == f64::INFINITY)
            .expect("an infinite maximum has an infinite term");
        Unbounded { variable, needs_lower: coefficient < 0.0 }
    })
}

/// Largest and smallest finite quantities a row's remainder can reach, for the integrality-leak check.
fn smallest_meaningful(ctx: &Ctx<'_>, domains: &Domains, row: &LeRow, active_rhs: f64) -> Option<f64> {
    let mut smallest = (active_rhs.abs() > 0.0 && active_rhs.is_finite()).then_some(active_rhs.abs());
    for &(id, a) in &row.terms {
        if let Some((low, high)) = domains.get(ctx.problem, id)
            && low.is_finite()
            && high.is_finite()
            && high > low
        {
            let extent = a.abs() * (high - low);
            smallest = Some(smallest.map_or(extent, |s: f64| s.min(extent)));
        }
    }
    smallest
}

pub(super) fn run(ctx: &Ctx<'_>, sink: &mut Sink) {
    let problem = ctx.problem;
    let config = ctx.config;
    if !problem.variables.values().any(|v| v.kind.is_integer()) {
        return;
    }

    let propagated = propagate::propagate(problem, config.propagation_rounds);
    // An infeasible model has no sound propagated box; fall back to declared bounds.
    let domains = if propagated.infeasible.is_some() { Domains::from_problem(problem) } else { propagated.domains };
    let declared = Domains::from_problem(problem);

    let mut statement_rows: FxHashMap<usize, usize> = FxHashMap::default();
    for constraint in problem.constraints.values() {
        if matches!(constraint, Constraint::Standard { .. })
            && let Some(offset) = constraint.byte_offset()
        {
            *statement_rows.entry(offset).or_insert(0) += 1;
        }
    }
    let mut redundancy_candidates: Vec<(NameId, ComparisonOp, f64)> = Vec::new();
    let mut switch_rechecks = 0_usize;

    for (id, constraint) in &problem.constraints {
        let Constraint::Standard { coefficients, operator, rhs, .. } = constraint else {
            continue;
        };
        if problem.constraint_class(*id) != ConstraintClass::Normal || !rhs.is_finite() {
            continue;
        }
        let terms = row_terms(problem, coefficients);
        if terms.is_empty() || terms.iter().any(|t| !t.1.is_finite()) {
            continue;
        }
        let name = ctx.name(*id);

        if let Some(row) = le_form(&terms, *operator, *rhs) {
            if let Some(switch) = find_switch(ctx, &row) {
                // The row must not bound its own remainder: `x - 1000 u <= 0` bounds x by 1000 u, which
                // would make M look exactly as big as it needs to be.
                let touched = row.terms.iter().any(|&(var, _)| domains.get(problem, var) != declared.get(problem, var));
                let own;
                let row_domains = if !touched {
                    &domains
                } else if switch_rechecks < MAX_SWITCH_RECHECKS {
                    switch_rechecks += 1;
                    let without = propagate::propagate_skipping(problem, config.propagation_rounds, &[*id]);
                    own = if without.infeasible.is_some() { declared.clone() } else { without.domains };
                    &own
                } else {
                    &declared
                };
                check_switch(ctx, sink, row_domains, name, &row, &switch);
            }
            // Redundant over the propagated boxes but not over the declared ones.
            let ranged = constraint.byte_offset().is_some_and(|o| statement_rows.get(&o).is_some_and(|n| *n > 1));
            if terms.len() >= 2
                && !ranged
                && max_activity(ctx, &domains, &row).is_some_and(|max| max <= row.rhs + TIGHT_SLACK * row.rhs.abs().max(1.0))
            {
                let declared_max = max_activity(ctx, &declared, &row);
                if !declared_max.is_some_and(|max| max <= row.rhs + TIGHT_SLACK * row.rhs.abs().max(1.0)) {
                    redundancy_candidates.push((*id, *operator, *rhs));
                }
            }
        }
    }

    report_redundant_rows(ctx, sink, &redundancy_candidates);
    report_domains(ctx, sink, &domains, &declared);
    if let Some(structure) = structure(ctx) {
        report_summary(sink, &structure);
    }
}

/// Maximum activity of a `<=` row over `domains`, or `None` when unbounded.
fn max_activity(ctx: &Ctx<'_>, domains: &Domains, row: &LeRow) -> Option<f64> {
    propagate::row_activity(&row.terms, |id| domains.get(ctx.problem, id).unwrap_or((0.0, f64::INFINITY))).max.total()
}

/// Big-M checks on a row with one binary and a continuous remainder.
fn check_switch(ctx: &Ctx<'_>, sink: &mut Sink, domains: &Domains, name: &str, row: &LeRow, switch: &Switch) {
    let config = ctx.config;
    let binary = ctx.name(switch.binary);
    let m_abs = switch.m.abs();
    let rest_max = switch.rest.iter().map(|t| t.1.abs()).fold(0.0, f64::max);
    debug_assert!(m_abs > 0.0 && rest_max > 0.0, "row_terms drops zero coefficients");

    // The state in which the switch relaxes the row, and the right-hand side there.
    let relaxed_rhs = if switch.m < 0.0 { row.rhs - switch.m } else { row.rhs };
    let active_rhs = if switch.m < 0.0 { row.rhs } else { row.rhs - switch.m };
    let related = vec![RelatedSubject::new(DiagnosticSubject::variable(binary, SubjectSite::Definition), "switches the row")];
    let subject = || DiagnosticSubject::constraint(name).with_variable(binary);

    match rest_supremum(ctx, domains, switch) {
        Err(Unbounded { variable, needs_lower }) => {
            // Without a finite supremum no value of M can be verified; only rows that look like big-M are worth a finding.
            if m_abs >= config.big_m_min_ratio * rest_max {
                let variable = ctx.name(variable);
                let side = if needs_lower { "lower" } else { "upper" };
                sink.push(
                    DiagnosticCode::BigMUnbounded,
                    format!(
                        "Big-M row '{name}' uses M = {} but '{variable}' has no finite {side} bound, so M cannot be checked",
                        fmt_num(m_abs)
                    ),
                    Some(
                        "A big-M value is only valid if it bounds the row's other terms. Give the variable a bound that follows from the model, then size M from it.",
                    ),
                    Some(subject()),
                    related,
                );
            }
        }
        Ok(sup) => {
            let slack = relaxed_rhs - sup;
            let tight = m_abs - slack;
            if slack > TIGHT_SLACK * m_abs.max(1.0) && tight > TIGHT_SLACK * m_abs.max(1.0) {
                let ratio = m_abs / tight;
                if ratio >= config.big_m_min_ratio {
                    sink.push(
                        DiagnosticCode::BigMLoose,
                        format!(
                            "Big-M row '{name}' uses M = {} but the bounds only need {} ({}x tighter)",
                            fmt_num(m_abs),
                            fmt_num(tight),
                            fmt_num((ratio * 10.0).round() / 10.0)
                        ),
                        Some(if switch.m < 0.0 {
                            "A loose M weakens the LP relaxation and slows branching. Use the smallest value the variable bounds allow; the row's right-hand side must stay as written."
                        } else {
                            "A loose M weakens the LP relaxation and slows branching. Use the smallest value the variable bounds allow. This row is relaxed when the switch is 0, so M is in the right-hand side as well: lower the coefficient and the right-hand side together, keeping their difference."
                        }),
                        Some(subject()),
                        related.clone(),
                    );
                    // Only a switch that relaxes the row at 1 can be tightened without touching the right-hand side.
                    if switch.m < 0.0 {
                        sink.suggest(Suggestion::new(binary, row.sign * switch.m, -row.sign * round_up(tight)));
                    }
                }
            }
            // A switch value just inside the integrality tolerance shifts the row by M times the tolerance.
            let leak = m_abs * config.integrality_tolerance;
            if let Some(smallest) = smallest_meaningful(ctx, domains, row, active_rhs)
                && leak > smallest
            {
                sink.push(
                    DiagnosticCode::BigMIntegralityLeak,
                    format!(
                        "Big-M row '{name}': M = {} times the integrality tolerance {} is {}, above its smallest meaningful quantity {}",
                        fmt_num(m_abs),
                        fmt_num(config.integrality_tolerance),
                        fmt_num(leak),
                        fmt_num(smallest)
                    ),
                    Some(
                        "A solver accepts '0' for a binary up to its integrality tolerance, so this row can let the continuous terms through without the switch being on. Shrink M or rescale the variables.",
                    ),
                    Some(subject()),
                    related.clone(),
                );
                if switch.m < 0.0 && slack > 0.0 && tight > 0.0 {
                    sink.suggest(Suggestion::new(binary, row.sign * switch.m, -row.sign * round_up(tight)));
                }
            }
            // sum x_i <= M z with several bounded x_i: x_i <= u_i z is a stronger link.
            if switch.m < 0.0
                && row.rhs == 0.0
                && switch.rest.len() >= 2
                && switch
                    .rest
                    .iter()
                    .all(|&(id, a)| a > 0.0 && domains.get(ctx.problem, id).is_some_and(|(low, high)| low >= 0.0 && high.is_finite()))
            {
                sink.push(
                    DiagnosticCode::WeakAggregatedLink,
                    format!("Row '{name}' links {} variables to '{binary}' through one aggregated inequality", switch.rest.len()),
                    Some(
                        "One row sum(x) <= M z has a weak LP relaxation. Link each variable on its own, x_i <= u_i z, with u_i its upper bound.",
                    ),
                    Some(subject()),
                    related,
                );
            }
        }
    }
}

/// Re-propagate without each candidate row and report those still redundant.
///
/// Each confirmed row stays out of every later check, so two rows that only imply
/// each other (a duplicate pair) are not both reported: removing both would change the model.
fn report_redundant_rows(ctx: &Ctx<'_>, sink: &mut Sink, candidates: &[(NameId, ComparisonOp, f64)]) {
    let problem = ctx.problem;
    let mut skipped: Vec<NameId> = Vec::new();
    for &(id, operator, rhs) in candidates.iter().take(MAX_REDUNDANCY_RECHECKS) {
        let Some(Constraint::Standard { coefficients, .. }) = problem.constraints.get(&id) else {
            continue;
        };
        // The row must not justify its own redundancy, nor may a row already reported.
        skipped.push(id);
        let result = propagate::propagate_skipping(problem, ctx.config.propagation_rounds, &skipped);
        let terms = row_terms(problem, coefficients);
        let confirmed = result.infeasible.is_none()
            && le_form(&terms, operator, rhs)
                .and_then(|row| max_activity(ctx, &result.domains, &row).map(|max| max <= row.rhs + TIGHT_SLACK * row.rhs.abs().max(1.0)))
                .unwrap_or(false);
        if !confirmed {
            skipped.pop();
            continue;
        }
        let name = ctx.name(id);
        sink.push(
            DiagnosticCode::RowRedundantAfterPropagation,
            format!("Constraint '{name}' always holds once the other rows are propagated through the variable bounds"),
            Some("The other rows already imply it, so it only adds work for the solver. It can usually be removed."),
            Some(DiagnosticSubject::constraint(name)),
            Vec::new(),
        );
    }
}

/// Binaries propagation fixes and integers with huge domains.
fn report_domains(ctx: &Ctx<'_>, sink: &mut Sink, domains: &Domains, declared: &Domains) {
    for (index, (id, variable)) in ctx.problem.variables.iter().enumerate() {
        let name = ctx.name(*id);
        let (low, high) = domains.at(index);
        if is_binary(ctx, variable) {
            let (declared_low, declared_high) = declared.at(index);
            if declared_low == declared_high || low > high {
                continue;
            }
            if low == high {
                sink.push(
                    DiagnosticCode::BinaryFixedByPropagation,
                    format!("Binary variable '{name}' is fixed to {} by the constraints", fmt_num(low)),
                    Some("Propagation through the rows leaves one value, so the variable is not a decision. Fix it in the bounds or remove it."),
                    Some(DiagnosticSubject::variable(name, SubjectSite::Definition)),
                    Vec::new(),
                );
            }
        } else if matches!(variable.kind, VariableKind::Integer | VariableKind::General) {
            let width = high - low;
            if !width.is_finite() || width > WIDE_INTEGER_RANGE {
                let range = format!("[{}, {}]", fmt_num(low), fmt_num(high));
                sink.push(
                    DiagnosticCode::WideIntegerDomain,
                    format!("Integer variable '{name}' ranges over {range}"),
                    Some("Branching on a very wide or unbounded integer is slow and can overflow. Bound it tightly, or model it as continuous if it need not be integral."),
                    Some(DiagnosticSubject::variable(name, SubjectSite::Bound)),
                    Vec::new(),
                );
            }
        }
    }
}

/// How many rows of one class a model has.
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct RowCount {
    /// Class name: `set packing`, `set partitioning`, `set covering`, `variable upper bound`, `big-M`,
    /// `knapsack`, `precedence` or `other`.
    pub class: &'static str,
    /// Rows of the class.
    pub count: usize,
}

/// The mix of integer variables and row classes of a mixed-integer model.
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MipStructure {
    /// Variables that are 0/1: binary, or integer bounded to exactly [0, 1].
    pub binary_variables: usize,
    /// Other integer and general variables.
    pub integer_variables: usize,
    /// Ordinary standard rows by class, omitting classes with no rows.
    pub rows: Vec<RowCount>,
}

impl MipStructure {
    /// Total ordinary rows counted.
    #[must_use]
    pub fn row_count(&self) -> usize {
        self.rows.iter().map(|r| r.count).sum()
    }
}

/// The census, or `None` for a model without integer variables.
fn structure(ctx: &Ctx<'_>) -> Option<MipStructure> {
    let problem = ctx.problem;
    if !problem.variables.values().any(|v| v.kind.is_integer()) {
        return None;
    }
    let mut binary_variables = 0_usize;
    let mut integer_variables = 0_usize;
    for variable in problem.variables.values() {
        if is_binary(ctx, variable) {
            binary_variables += 1;
        } else if variable.kind.is_integer() {
            integer_variables += 1;
        }
    }
    let mut census = [0_usize; RowClass::ALL.len()];
    for (id, constraint) in &problem.constraints {
        let Constraint::Standard { coefficients, operator, rhs, .. } = constraint else {
            continue;
        };
        if problem.constraint_class(*id) != ConstraintClass::Normal || !rhs.is_finite() {
            continue;
        }
        let terms = row_terms(problem, coefficients);
        if terms.is_empty() || terms.iter().any(|t| !t.1.is_finite()) {
            continue;
        }
        census[classify(ctx, &terms, *operator, *rhs, ctx.config.big_m_min_ratio) as usize] += 1;
    }
    let rows = RowClass::ALL
        .iter()
        .filter(|c| census[**c as usize] > 0)
        .map(|c| RowCount { class: c.label(), count: census[*c as usize] })
        .collect();
    Some(MipStructure { binary_variables, integer_variables, rows })
}

impl LpProblem {
    /// Census of a mixed-integer model's variables and row classes, as reported by
    /// the `mip-structure-summary` diagnostic. `None` when there is no integer variable.
    ///
    /// # Errors
    ///
    /// Returns a validation error when [`DiagnosticsConfig::validate`] fails.
    pub fn mip_structure(&self, config: &DiagnosticsConfig) -> LpResult<Option<MipStructure>> {
        config.validate()?;
        Ok(structure(&Ctx { problem: self, config }))
    }
}

/// The problem-wide census as a finding.
fn report_summary(sink: &mut Sink, structure: &MipStructure) {
    let rows = structure.row_count();
    let classes: Vec<String> = structure.rows.iter().map(|r| format!("{} {}", r.count, r.class)).collect();
    sink.push(
        DiagnosticCode::MipStructureSummary,
        format!(
            "MIP structure: {} binary and {} general integer variables; {rows} {} ({})",
            structure.binary_variables,
            structure.integer_variables,
            if rows == 1 { "row" } else { "rows" },
            if classes.is_empty() { "none".to_owned() } else { classes.join(", ") }
        ),
        Some("Set packing, partitioning and covering rows tighten well; big-M, knapsack and precedence rows are where formulations usually have room to improve."),
        None,
        Vec::new(),
    );
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;
    use crate::analysis::{DiagnosticsConfig, ModelDiagnostics};
    use crate::problem::LpProblem;

    /// A small unit-commitment model: binary commitments `u` and start-ups `s`,
    /// continuous output `p`, loose big-M links `p - 1000 u <= 0` against a 400
    /// capacity, minimum output rows, a start-up chain and one link whose
    /// continuous side has no finite bound.
    const UNIT_COMMITMENT: &str = "\
Minimize
 cost: 10 p1 + 10 p2 + 10 p3 + 500 s2 + 500 s3 + 50 u1 + 50 u2 + 50 u3 + q + r
Subject To
 demand1: p1 >= 150
 demand2: p2 >= 250
 demand3: p3 >= 200
 max_1: p1 - 1000 u1 <= 0
 max_2: p2 - 1000 u2 <= 0
 max_3: p3 - 1000 u3 <= 0
 min_1: p1 - 100 u1 >= 0
 min_2: p2 - 100 u2 >= 0
 min_3: p3 - 100 u3 >= 0
 start_2: s2 - u2 + u1 >= 0
 start_3: s3 - u3 + u2 >= 0
 ramp: q - r - 1000 w <= 0
Bounds
 p1 <= 400
 p2 <= 400
 p3 <= 400
Binary
 u1 u2 u3 s2 s3 w
End";

    fn diagnose(text: &str) -> ModelDiagnostics {
        diagnose_with(text, &DiagnosticsConfig::default())
    }

    fn diagnose_with(text: &str, config: &DiagnosticsConfig) -> ModelDiagnostics {
        LpProblem::parse(text).expect("fixture parses").diagnostics_with_config(config).expect("config is valid")
    }

    fn subjects(result: &ModelDiagnostics, code: DiagnosticCode) -> Vec<&str> {
        result.with_code(code).filter_map(|d| d.subject.as_ref().map(|s| s.name.as_str())).collect()
    }

    #[test]
    fn unit_commitment_loose_big_m_carries_a_tightening() {
        let result = diagnose(UNIT_COMMITMENT);
        assert_eq!(subjects(&result, DiagnosticCode::BigMLoose), ["max_1", "max_2", "max_3"]);
        let first = result.with_code(DiagnosticCode::BigMLoose).next().unwrap();
        let suggestion = first.suggestion.as_ref().expect("a loose big-M row suggests a tighter M");
        assert_eq!((suggestion.coefficient_of.as_str(), suggestion.current, suggestion.proposed), ("u1", -1000.0, -400.0));
        assert!(first.message.contains("400") && first.message.contains("1000"), "{}", first.message);
        // The minimum-output rows are tight and the chain is not big-M.
        assert!(!subjects(&result, DiagnosticCode::BigMLoose).iter().any(|n| n.starts_with("min_") || n.starts_with("start_")));
    }

    #[test]
    fn unbounded_remainder_cannot_be_checked() {
        let result = diagnose(UNIT_COMMITMENT);
        let findings: Vec<_> = result.with_code(DiagnosticCode::BigMUnbounded).collect();
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].subject.as_ref().unwrap().name, "ramp");
        assert!(findings[0].message.contains("'q'"), "{}", findings[0].message);
        assert!(findings[0].suggestion.is_none());
    }

    #[test]
    fn a_tight_big_m_is_not_reported() {
        let text = UNIT_COMMITMENT.replace("p1 - 1000 u1 <= 0", "p1 - 400 u1 <= 0");
        let result = diagnose(&text);
        assert!(!subjects(&result, DiagnosticCode::BigMLoose).contains(&"max_1"));
    }

    #[test]
    fn rounds_of_propagation_find_bounds_the_file_does_not_declare() {
        let text = "Minimize\n obj: p + u\nSubject To\n cap: p + q <= 400\n link: p - 1000 u <= 0\nBinary\n u\nEnd";
        let propagated = diagnose(text);
        assert_eq!(subjects(&propagated, DiagnosticCode::BigMLoose), ["link"]);
        let config = DiagnosticsConfig { propagation_rounds: 0, ..DiagnosticsConfig::default() };
        let declared = diagnose_with(text, &config);
        assert!(declared.with_code(DiagnosticCode::BigMLoose).next().is_none());
        assert_eq!(subjects(&declared, DiagnosticCode::BigMUnbounded), ["link"]);
    }

    #[test]
    fn a_row_cannot_bound_its_own_remainder() {
        // `x <= 1000 u` is the only thing bounding x, so M = 1000 cannot be checked,
        // with or without propagation rounds.
        let text = "Minimize\n obj: x + u\nSubject To\n link: x - 1000 u <= 0\nBinary\n u\nEnd";
        for rounds in [0, 3] {
            let config = DiagnosticsConfig { propagation_rounds: rounds, ..DiagnosticsConfig::default() };
            let result = diagnose_with(text, &config);
            assert_eq!(subjects(&result, DiagnosticCode::BigMUnbounded), ["link"], "rounds {rounds}");
            assert!(result.with_code(DiagnosticCode::BigMLoose).next().is_none());
        }
        let free = "Minimize\n obj: p + u\nSubject To\n link: p - q - 1000 u <= 0\nBounds\n p <= 400\n q free\nBinary\n u\nEnd";
        let result = diagnose(free);
        let finding = result.with_code(DiagnosticCode::BigMUnbounded).next().expect("q is free");
        assert!(finding.message.contains("'q' has no finite lower bound"), "{}", finding.message);
        let above = diagnose(text);
        let finding = above.with_code(DiagnosticCode::BigMUnbounded).next().unwrap();
        assert!(finding.message.contains("'x' has no finite upper bound"), "{}", finding.message);
    }

    #[test]
    fn m_in_the_right_hand_side_is_not_advised_to_stay() {
        // `x + 1000 u <= 1000` relaxes at u = 0, so M is in the right-hand side too.
        let text = "Minimize\n obj: x + u\nSubject To\n link: x + 1000 u <= 1000\nBounds\n x <= 400\nBinary\n u\nEnd";
        let result = diagnose(text);
        let finding = result.with_code(DiagnosticCode::BigMLoose).next().expect("1000 against 400");
        let advice = finding.explanation.as_deref().unwrap();
        assert!(!advice.contains("must stay as written") && advice.contains("right-hand side"), "{advice}");
        assert!(finding.suggestion.is_none());
        let below = diagnose(UNIT_COMMITMENT);
        let advice = below.with_code(DiagnosticCode::BigMLoose).next().unwrap().explanation.clone().unwrap();
        assert!(advice.contains("must stay as written"), "{advice}");
    }

    #[test]
    fn integrality_leak_is_a_heuristic() {
        assert_eq!(DiagnosticCode::BigMIntegralityLeak.certainty(), crate::analysis::Certainty::Heuristic);
    }

    #[test]
    fn min_ratio_controls_big_m_loose() {
        let config = DiagnosticsConfig { big_m_min_ratio: 3.0, ..DiagnosticsConfig::default() };
        // 1000 / 400 = 2.5 is below the raised threshold.
        assert!(diagnose_with(UNIT_COMMITMENT, &config).with_code(DiagnosticCode::BigMLoose).next().is_none());
    }

    #[test]
    fn huge_m_leaks_through_the_integrality_tolerance() {
        let text = "Minimize\n obj: p + u\nSubject To\n link: p - 10000000 u <= 0\n floor: p >= 0.5\nBounds\n p <= 1\nBinary\n u\nEnd";
        let result = diagnose(text);
        assert_eq!(subjects(&result, DiagnosticCode::BigMIntegralityLeak), ["link"]);
        let leak = result.with_code(DiagnosticCode::BigMIntegralityLeak).next().unwrap();
        assert_eq!(leak.suggestion.as_ref().map(|s| s.proposed), Some(-1.0));
        let config = DiagnosticsConfig { integrality_tolerance: 1e-9, ..DiagnosticsConfig::default() };
        assert!(diagnose_with(text, &config).with_code(DiagnosticCode::BigMIntegralityLeak).next().is_none());
    }

    #[test]
    fn aggregated_link_is_weak() {
        let text = "Minimize\n obj: a + b + c + v\nSubject To\n link: a + b + c - 1000 v <= 0\n need: a + b + c >= 1\nBounds\n a <= 100\n b <= 100\n c <= 100\nBinary\n v\nEnd";
        let result = diagnose(text);
        assert_eq!(subjects(&result, DiagnosticCode::WeakAggregatedLink), ["link"]);
        // A single bounded variable is a plain variable upper bound, not an aggregate.
        let single = "Minimize\n obj: a + v\nSubject To\n link: a - 1000 v <= 0\nBounds\n a <= 100\nBinary\n v\nEnd";
        assert!(diagnose(single).with_code(DiagnosticCode::WeakAggregatedLink).next().is_none());
    }

    #[test]
    fn propagation_fixes_a_binary() {
        let text = "Minimize\n obj: a + b + c\nSubject To\n both: 2 a + 2 b >= 4\n free: c + a <= 5\nBinary\n a b c\nEnd";
        let result = diagnose(text);
        assert_eq!(subjects(&result, DiagnosticCode::BinaryFixedByPropagation), ["a", "b"]);
    }

    #[test]
    fn redundancy_needs_the_other_rows() {
        let text =
            "Minimize\n obj: x + y + z\nSubject To\n tight: x + y <= 4\n loose: 2 x + y <= 12\nBounds\n x <= 10\n y <= 10\nBinary\n z\nEnd";
        let result = diagnose(text);
        assert_eq!(subjects(&result, DiagnosticCode::RowRedundantAfterPropagation), ["loose"]);
        assert!(result.with_code(DiagnosticCode::RowRedundantByBounds).next().is_none());
    }

    #[test]
    fn a_row_never_justifies_its_own_redundancy() {
        // y = 0 makes `x + y <= 4` the only thing bounding x.
        let text = "Minimize\n obj: x + y + z\nSubject To\n only: x + y <= 4\nBounds\n x <= 10\n y = 0\nBinary\n z\nEnd";
        let result = diagnose(text);
        assert!(result.with_code(DiagnosticCode::RowRedundantAfterPropagation).next().is_none(), "{:?}", result.diagnostics);
    }

    #[test]
    fn duplicate_rows_are_not_both_redundant() {
        // Each copy makes the other redundant, but dropping both loses the row.
        let text =
            "Minimize\n obj: x + y\nSubject To\n a: x + y <= 4\n b: x + y <= 4\nBounds\n 2 <= x <= 10\n 2 <= y <= 10\nGeneral\n x y\nEnd";
        let result = diagnose(text);
        assert_eq!(subjects(&result, DiagnosticCode::RowRedundantAfterPropagation), ["a"], "{:?}", result.diagnostics);
    }

    #[test]
    fn wide_integer_domains_are_reported() {
        let text = "Minimize\n obj: g + h + k + z\nSubject To\n c: g + h + k + z >= 1\nBounds\n h <= 100000\n k <= 100\nGeneral\n g h k\nBinary\n z\nEnd";
        let result = diagnose(text);
        assert_eq!(subjects(&result, DiagnosticCode::WideIntegerDomain), ["g", "h"]);
    }

    #[test]
    fn summary_counts_the_row_classes() {
        let result = diagnose(UNIT_COMMITMENT);
        let summary: Vec<_> = result.with_code(DiagnosticCode::MipStructureSummary).collect();
        assert_eq!(summary.len(), 1);
        assert!(summary[0].subject.is_none());
        let message = &summary[0].message;
        assert_eq!(
            message, "MIP structure: 6 binary and 0 general integer variables; 12 rows (6 variable upper bound, 1 big-M, 5 other)",
            "max and min rows link one output to one commitment; ramp is the big-M row"
        );
    }

    #[test]
    fn structure_is_available_without_running_the_checks() {
        let problem = LpProblem::parse(UNIT_COMMITMENT).unwrap();
        let structure = problem.mip_structure(&DiagnosticsConfig::default()).unwrap().expect("a MIP");
        assert_eq!((structure.binary_variables, structure.integer_variables, structure.row_count()), (6, 0, 12));
        assert_eq!(structure.rows.iter().find(|r| r.class == "big-M").map(|r| r.count), Some(1));
        let lp = LpProblem::parse("Minimize\n obj: x\nSubject To\n c: x >= 1\nEnd").unwrap();
        assert_eq!(lp.mip_structure(&DiagnosticsConfig::default()).unwrap(), None);
        let bad = DiagnosticsConfig { max_per_code: 0, ..DiagnosticsConfig::default() };
        assert!(problem.mip_structure(&bad).is_err());
    }

    #[test]
    fn continuous_models_get_no_mip_findings() {
        let result = diagnose("Minimize\n obj: x\nSubject To\n c: x + y >= 1\nEnd");
        assert!(result.diagnostics.iter().all(|d| d.category != crate::analysis::DiagnosticCategory::Performance));
    }

    #[test]
    fn truncation_keeps_one_finding_per_name_family() {
        let mut text = String::from("Minimize\n obj: p + u\nSubject To\n");
        let mut binaries = String::new();
        for family in ["alpha", "beta", "gamma"] {
            for i in 0..4 {
                writeln!(text, " {family}_{i}: p{family}{i} - 1000 u{family}{i} <= 0").unwrap();
                writeln!(binaries, " u{family}{i}").unwrap();
            }
        }
        text.push_str("Bounds\n");
        for family in ["alpha", "beta", "gamma"] {
            for i in 0..4 {
                writeln!(text, " p{family}{i} <= 10").unwrap();
            }
        }
        write!(text, "Binary\n{binaries}End").unwrap();
        let config = DiagnosticsConfig { max_per_code: 2, ..DiagnosticsConfig::default() };
        let result = diagnose_with(&text, &config);
        let names = subjects(&result, DiagnosticCode::BigMLoose);
        for family in ["alpha", "beta", "gamma"] {
            assert!(names.iter().any(|n| n.starts_with(family)), "{family} hidden: {names:?}");
        }
        let notice = result.with_code(DiagnosticCode::DiagnosticsTruncated).find(|d| d.message.contains("big-m-loose")).expect("truncated");
        assert!(notice.explanation.as_deref().is_some_and(|e| e.contains("name family")), "{notice:?}");
    }

    #[test]
    fn many_single_member_families_are_capped_too() {
        // Names ending in letters are each their own family; the cap still holds.
        let mut text = String::from("Minimize\n obj: p + u\nSubject To\n");
        let mut tail = String::from("Bounds\n");
        let mut binaries = String::new();
        for a in 'a'..='e' {
            for b in 'a'..='e' {
                writeln!(text, " link_{a}{b}: p{a}{b} - 1000 u{a}{b} <= 0").unwrap();
                writeln!(tail, " p{a}{b} <= 10").unwrap();
                writeln!(binaries, " u{a}{b}").unwrap();
            }
        }
        write!(text, "{tail}Binary\n{binaries}End").unwrap();
        let config = DiagnosticsConfig { max_per_code: 2, ..DiagnosticsConfig::default() };
        let result = diagnose_with(&text, &config);
        let kept = subjects(&result, DiagnosticCode::BigMLoose).len();
        assert!(kept <= 4, "at most twice the cap is kept, got {kept}");
        let notice = result.with_code(DiagnosticCode::DiagnosticsTruncated).find(|d| d.message.contains("big-m-loose")).expect("truncated");
        assert!(notice.message.starts_with(&format!("{} further", 25 - kept)), "{}", notice.message);
    }

    #[test]
    fn name_families_strip_generated_indices() {
        use crate::analysis::name_family;
        assert_eq!(name_family("cap_12"), "cap");
        assert_eq!(name_family("cap(a,3)"), "cap(a");
        assert_eq!(name_family("ship[4]"), "ship");
        assert_eq!(name_family("x(3,4)"), "x");
        assert_eq!(name_family("flow:7"), "flow");
        assert_eq!(name_family("flow#7"), "flow");
        assert_eq!(name_family("c1"), "c");
        assert_eq!(name_family("123"), "123");
        assert_eq!(name_family("plain"), "plain");
    }
}
