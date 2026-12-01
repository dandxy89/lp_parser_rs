//! Activity-based bound propagation over variable boxes.
//!
//! The rules here are the ones a presolve applies: derive bounds on a variable
//! from the minimum or maximum activity of the rest of a row, and round
//! integer bounds inwards. They are shared by the TUI presolve, which applies
//! the derived bounds to a copy of the problem, and by the MIP structure
//! checks, which propagate over a [`Domains`] snapshot and leave the problem
//! untouched.
//!
//! Semi-continuous and semi-integer variables may also be zero, so their box
//! is widened to include zero when they contribute to a row's activity, and
//! no bound is ever derived *for* them.

use rustc_hash::FxHashMap;

use crate::interner::NameId;
use crate::model::{Coefficient, ComparisonOp, Constraint};
use crate::problem::LpProblem;

/// Numerical tolerance for treating a coefficient as zero or a bound as integral.
pub const EPS: f64 = 1e-9;

/// A derived bound is only stored when it improves on the old one by more than
/// this, relative to the old bound's magnitude.
pub const MIN_TIGHTENING: f64 = 1e-7;

/// A derived `(variable, lower, upper)` bound; `None` leaves that side alone.
pub type BoundUpdate = (NameId, Option<f64>, Option<f64>);

/// The box a variable's activity contribution ranges over.
///
/// A semi column's box is widened to include zero so the activity rules see
/// every value it can take.
#[must_use]
pub fn effective_box(problem: &LpProblem, var: NameId) -> (f64, f64) {
    let Some(variable) = problem.variables.get(&var) else {
        return (0.0, f64::INFINITY);
    };
    let lower = variable.bounds.effective_lower(variable.kind);
    let upper = variable.bounds.effective_upper(variable.kind);
    if variable.kind.is_semi() {
        return (lower.min(0.0), upper.max(0.0));
    }
    (lower, upper)
}

/// Whether `var` is semi-continuous or semi-integer.
///
/// No rule may rewrite such a column's bounds, fix it, or drop a row on the
/// strength of a bound it would have to carry: its domain is `{0} ∪ [l, u]`.
#[must_use]
pub fn is_semi(problem: &LpProblem, var: NameId) -> bool {
    problem.variables.get(&var).is_some_and(|v| v.kind.is_semi())
}

/// Collapse a row's coefficients into `(variable, coefficient)` terms: repeated
/// variables are summed, and terms that are numerically zero or reference an
/// unknown variable are dropped.
///
/// Insertion order is preserved so activity sums are reproducible.
#[must_use]
pub fn row_terms(problem: &LpProblem, coefficients: &[Coefficient]) -> Vec<(NameId, f64)> {
    let mut index: FxHashMap<NameId, usize> = FxHashMap::default();
    index.reserve(coefficients.len());
    let mut terms: Vec<(NameId, f64)> = Vec::with_capacity(coefficients.len());
    for coefficient in coefficients {
        if !problem.variables.contains_key(&coefficient.name) {
            continue;
        }
        if let Some(&slot) = index.get(&coefficient.name) {
            terms[slot].1 += coefficient.value;
        } else {
            index.insert(coefficient.name, terms.len());
            terms.push((coefficient.name, coefficient.value));
        }
    }
    terms.retain(|(_, value)| value.abs() > EPS);
    terms
}

/// A running activity sum that counts infinite contributions separately, so the
/// residual "everything except term j" stays well defined when some other term
/// is unbounded.
///
/// Every contribution to a minimum activity is either finite or `-inf`, and
/// every contribution to a maximum activity is either finite or `+inf`, so the
/// infinities never cancel and a plain count is enough.
#[derive(Debug, Clone, Copy, Default)]
pub struct Activity {
    finite: f64,
    infinities: usize,
}

impl Activity {
    /// Add one term's contribution.
    pub fn add(&mut self, value: f64) {
        debug_assert!(!value.is_nan(), "activity contribution must not be NaN");
        if value.is_infinite() {
            self.infinities += 1;
        } else {
            self.finite += value;
        }
    }

    /// The sum, or `None` when an unbounded term makes it infinite.
    #[must_use]
    pub const fn total(self) -> Option<f64> {
        if self.infinities == 0 { Some(self.finite) } else { None }
    }

    /// The sum excluding one previously added contribution, or `None` when the
    /// remainder is still infinite.
    #[must_use]
    pub fn without(self, value: f64) -> Option<f64> {
        debug_assert!(!value.is_infinite() || self.infinities > 0, "the excluded contribution must have been added");
        let (finite, infinities) =
            if value.is_infinite() { (self.finite, self.infinities - 1) } else { (self.finite - value, self.infinities) };
        if infinities == 0 { Some(finite) } else { None }
    }

    /// Number of unbounded contributions.
    #[must_use]
    pub const fn infinities(self) -> usize {
        self.infinities
    }
}

/// This term's contribution to a row's minimum and maximum activity, over `bounds`.
#[must_use]
pub fn contribution(bounds: (f64, f64), coefficient: f64) -> (f64, f64) {
    debug_assert!(coefficient.abs() > EPS, "zero terms are dropped by row_terms");
    let (lower, upper) = bounds;
    if coefficient > 0.0 { (coefficient * lower, coefficient * upper) } else { (coefficient * upper, coefficient * lower) }
}

/// Whether the row is bounded above by its right-hand side (`<=` or `=`).
#[must_use]
pub const fn bounded_above(operator: ComparisonOp) -> bool {
    matches!(operator, ComparisonOp::LT | ComparisonOp::LTE | ComparisonOp::EQ)
}

/// Whether the row is bounded below by its right-hand side (`>=` or `=`).
#[must_use]
pub const fn bounded_below(operator: ComparisonOp) -> bool {
    matches!(operator, ComparisonOp::GT | ComparisonOp::GTE | ComparisonOp::EQ)
}

/// Whether `new` is a strict enough improvement on `old` to be worth storing.
#[must_use]
pub fn is_tighter(old: f64, new: f64) -> bool {
    if !new.is_finite() {
        return false;
    }
    if !old.is_finite() {
        return true;
    }
    (new - old).abs() > MIN_TIGHTENING * (1.0 + old.abs())
}

/// Result of intersecting a derived bound into a box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tighten {
    /// Nothing changed enough to store.
    Unchanged,
    /// The box narrowed.
    Tightened,
    /// The intersection is empty.
    Infeasible,
}

/// A snapshot of every variable's box, indexed like `problem.variables`.
///
/// Tightening a snapshot never touches the problem.
#[derive(Debug, Clone)]
pub struct Domains {
    boxes: Vec<(f64, f64)>,
    semi: Vec<bool>,
}

impl Domains {
    /// The boxes the problem declares (see [`effective_box`]).
    #[must_use]
    pub fn from_problem(problem: &LpProblem) -> Self {
        let boxes = problem.variables.keys().map(|&id| effective_box(problem, id)).collect();
        let semi = problem.variables.values().map(|v| v.kind.is_semi()).collect();
        Self { boxes, semi }
    }

    /// The box of the variable at `index` in `problem.variables`.
    #[must_use]
    pub fn at(&self, index: usize) -> (f64, f64) {
        debug_assert!(index < self.boxes.len(), "variable index out of range");
        self.boxes[index]
    }

    /// The box of `var`, or `None` when the problem has no such variable.
    #[must_use]
    pub fn get(&self, problem: &LpProblem, var: NameId) -> Option<(f64, f64)> {
        problem.variables.get_index_of(&var).map(|i| self.at(i))
    }

    /// Number of variables.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.boxes.len()
    }

    /// Whether there are no variables.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.boxes.is_empty()
    }

    /// Intersect `lower`/`upper` into the box at `index`. Boxes only narrow,
    /// which is what makes the fixpoint loops terminate.
    pub fn narrow(&mut self, index: usize, lower: Option<f64>, upper: Option<f64>) -> Tighten {
        debug_assert!(index < self.boxes.len(), "variable index out of range");
        if self.semi[index] {
            return Tighten::Unchanged;
        }
        let (outcome, narrowed) = narrow_box(self.boxes[index], lower, upper);
        if outcome == Tighten::Tightened {
            self.boxes[index] = narrowed;
        }
        outcome
    }
}

/// Intersect `lower`/`upper` into the box `current`, returning the outcome and
/// the narrowed box (`current` unless the outcome is [`Tighten::Tightened`]).
///
/// Shared by [`Domains::narrow`] and the TUI presolve, which narrows the
/// problem's own bounds. The caller must not narrow a semi column's box.
#[must_use]
pub fn narrow_box(current: (f64, f64), lower: Option<f64>, upper: Option<f64>) -> (Tighten, (f64, f64)) {
    let (old_lower, old_upper) = current;
    let new_lower = lower.map_or(old_lower, |value| old_lower.max(value));
    let new_upper = upper.map_or(old_upper, |value| old_upper.min(value));
    if new_lower > new_upper + EPS {
        return (Tighten::Infeasible, current);
    }
    if !is_tighter(old_lower, new_lower) && !is_tighter(old_upper, new_upper) {
        return (Tighten::Unchanged, current);
    }
    let narrowed = (if new_lower.is_finite() { new_lower } else { old_lower }, if new_upper.is_finite() { new_upper } else { old_upper });
    (Tighten::Tightened, narrowed)
}

/// A row's minimum and maximum activity over some boxes, with each term's share.
#[derive(Debug, Clone)]
pub struct RowActivity {
    /// Minimum activity.
    pub min: Activity,
    /// Maximum activity.
    pub max: Activity,
    /// Each term's `(minimum, maximum)` contribution, in term order.
    pub parts: Vec<(f64, f64)>,
}

/// The activity range of `terms`, with `bounds_of` giving each variable's box.
///
/// The one place a row's activity is summed: the propagation rules, the TUI
/// presolve and the MIP checks all go through it.
#[must_use]
pub fn row_activity(terms: &[(NameId, f64)], mut bounds_of: impl FnMut(NameId) -> (f64, f64)) -> RowActivity {
    let mut min = Activity::default();
    let mut max = Activity::default();
    let mut parts = Vec::with_capacity(terms.len());
    for &(var, coefficient) in terms {
        let (low, high) = contribution(bounds_of(var), coefficient);
        debug_assert!(low != f64::INFINITY, "a minimum-activity contribution is never +inf");
        debug_assert!(high != f64::NEG_INFINITY, "a maximum-activity contribution is never -inf");
        min.add(low);
        max.add(high);
        parts.push((low, high));
    }
    RowActivity { min, max, parts }
}

/// Derive implied bounds from each row's activity range over `domains`.
///
/// For `sum a_j x_j <= rhs`, the tightest any single term can be is
/// `a_j x_j <= rhs - min(rest)`, which turns into a bound on `x_j`. The mirror
/// argument on maximum activity handles `>=`; an equality gives both.
/// One-term rows are left to the caller (they are plain bounds).
#[must_use]
pub fn implied_bounds(problem: &LpProblem, domains: &Domains) -> Vec<BoundUpdate> {
    implied_bounds_skipping(problem, domains, &[])
}

/// [`implied_bounds`] ignoring the `skip` rows, so a row's own consequences cannot be
/// used to justify it.
#[must_use]
pub fn implied_bounds_skipping(problem: &LpProblem, domains: &Domains, skip: &[NameId]) -> Vec<BoundUpdate> {
    debug_assert_eq!(domains.len(), problem.variables.len(), "domains must come from this problem");
    let mut updates = Vec::new();
    let semi = |var: NameId| problem.variables.get(&var).is_some_and(|v| v.kind.is_semi());

    for (id, constraint) in &problem.constraints {
        let Constraint::Standard { coefficients, operator, rhs, .. } = constraint else {
            continue;
        };
        if skip.contains(id) {
            continue;
        }
        let terms = row_terms(problem, coefficients);
        if terms.len() < 2 {
            continue;
        }
        let RowActivity { min, max, parts } = row_activity(&terms, |var| domains.get(problem, var).unwrap_or((0.0, f64::INFINITY)));

        for (&(var, coefficient), &(min_contribution, max_contribution)) in terms.iter().zip(&parts) {
            // A semi column still contributes to the others' bounds, but never receives one.
            if semi(var) {
                continue;
            }
            if bounded_above(*operator)
                && let Some(rest) = min.without(min_contribution)
            {
                let bound = (rhs - rest) / coefficient;
                updates.push(if coefficient > 0.0 { (var, None, Some(bound)) } else { (var, Some(bound), None) });
            }
            if bounded_below(*operator)
                && let Some(rest) = max.without(max_contribution)
            {
                let bound = (rhs - rest) / coefficient;
                updates.push(if coefficient > 0.0 { (var, Some(bound), None) } else { (var, None, Some(bound)) });
            }
        }
    }
    updates
}

/// An integer variable's bound rounded inwards with `round` (`ceil` for a
/// lower bound, `floor` for an upper), or `None` when it is already integral.
///
/// A bound within [`EPS`] (relative to its magnitude) of an integer is taken to
/// be that integer: `2.9999999999999996` is float noise for `3`, and flooring
/// it to `2` would cut off a feasible point. `outward` (`-1.0` for a lower
/// bound, `+1.0` for an upper) nudges the value away from the interior by that
/// tolerance before rounding.
#[must_use]
pub fn rounded_bound(value: f64, round: fn(f64) -> f64, outward: f64) -> Option<f64> {
    debug_assert!((outward.abs() - 1.0).abs() < f64::EPSILON, "outward must be a unit direction");
    if !value.is_finite() {
        return None;
    }
    let rounded = round(value + outward * EPS * value.abs().max(1.0));
    debug_assert!(rounded.fract() == 0.0, "a rounded bound is integral");
    (rounded - value != 0.0).then_some(rounded)
}

/// Inward roundings of the declared bounds of every integer variable.
///
/// An absent bound is the solver's implicit 0 / +inf, both already integral.
#[must_use]
pub fn integer_roundings(problem: &LpProblem) -> Vec<BoundUpdate> {
    let mut updates = Vec::new();
    for (var_id, variable) in &problem.variables {
        if !variable.kind.is_integer() {
            continue;
        }
        let lower = variable.bounds.lower.and_then(|value| rounded_bound(value, f64::ceil, -1.0));
        let upper = variable.bounds.upper.and_then(|value| rounded_bound(value, f64::floor, 1.0));
        if lower.is_some() || upper.is_some() {
            updates.push((*var_id, lower, upper));
        }
    }
    updates
}

/// The outcome of [`propagate`].
#[derive(Debug, Clone)]
pub struct Propagated {
    /// The narrowed boxes.
    pub domains: Domains,
    /// Rounds that changed something.
    pub rounds: usize,
    /// Name of a variable whose box became empty, when propagation proved infeasibility.
    pub infeasible: Option<NameId>,
}

/// Run up to `rounds` rounds of bound propagation plus integer rounding over
/// the problem's declared boxes, stopping early at a fixpoint.
///
/// Every derived bound follows from the rows as written, so the result is a
/// valid (not necessarily tightest) box for every feasible point.
#[must_use]
pub fn propagate(problem: &LpProblem, rounds: usize) -> Propagated {
    propagate_skipping(problem, rounds, &[])
}

/// [`propagate`] ignoring the `skip` rows.
#[must_use]
pub fn propagate_skipping(problem: &LpProblem, rounds: usize, skip: &[NameId]) -> Propagated {
    let mut domains = Domains::from_problem(problem);
    let mut done = 0;
    let integer: Vec<bool> = problem.variables.values().map(|v| v.kind.is_integer()).collect();
    for _ in 0..rounds {
        let mut changed = false;
        for (var, lower, upper) in implied_bounds_skipping(problem, &domains, skip) {
            let Some(index) = problem.variables.get_index_of(&var) else {
                continue;
            };
            match domains.narrow(index, lower, upper) {
                Tighten::Unchanged => {}
                Tighten::Tightened => changed = true,
                Tighten::Infeasible => return Propagated { domains, rounds: done, infeasible: Some(var) },
            }
        }
        // Integer columns round inwards after each round, so a fractional
        // implied bound becomes an integral one before the next round.
        for (index, (&var, &is_integer)) in problem.variables.keys().zip(&integer).enumerate() {
            if !is_integer {
                continue;
            }
            let (lower, upper) = domains.at(index);
            let lower = rounded_bound(lower, f64::ceil, -1.0);
            let upper = rounded_bound(upper, f64::floor, 1.0);
            if lower.is_none() && upper.is_none() {
                continue;
            }
            let (old_lower, old_upper) = domains.at(index);
            let (new_lower, new_upper) = (lower.unwrap_or(old_lower), upper.unwrap_or(old_upper));
            if new_lower > new_upper + EPS {
                return Propagated { domains, rounds: done, infeasible: Some(var) };
            }
            domains.boxes[index] = (new_lower, new_upper);
            changed = true;
        }
        if !changed {
            break;
        }
        done += 1;
    }
    Propagated { domains, rounds: done, infeasible: None }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> LpProblem {
        LpProblem::parse(text).expect("fixture parses")
    }

    fn boxed(problem: &LpProblem, domains: &Domains, name: &str) -> (f64, f64) {
        domains.get(problem, problem.name_id(name).expect("variable exists")).expect("variable in domains")
    }

    #[test]
    fn propagation_narrows_through_a_chain() {
        let problem = parse("Minimize\n obj: x\nSubject To\n c1: x + y <= 4\n c2: y <= 3\n c3: x - y >= 0\nBounds\n 0 <= x <= 100\nEnd");
        let result = propagate(&problem, 5);
        assert!(result.infeasible.is_none());
        let (_, x_upper) = boxed(&problem, &result.domains, "x");
        assert!(x_upper <= 4.0 + 1e-9, "x <= 4 follows from c1 and y >= 0, got {x_upper}");
    }

    #[test]
    fn propagation_rounds_integers_inwards() {
        let problem = parse("Minimize\n obj: x\nSubject To\n c1: 2 x + 2 y <= 5\nBounds\n x <= 10\n y <= 10\nGeneral\n x y\nEnd");
        let result = propagate(&problem, 3);
        assert_eq!(boxed(&problem, &result.domains, "x").1, 2.0);
    }

    #[test]
    fn zero_rounds_keeps_declared_boxes() {
        let problem = parse("Minimize\n obj: x\nSubject To\n c1: x + y <= 4\nBounds\n x <= 100\nEnd");
        let result = propagate(&problem, 0);
        assert_eq!(boxed(&problem, &result.domains, "x"), (0.0, 100.0));
    }

    #[test]
    fn infeasible_propagation_is_reported() {
        let problem = parse("Minimize\n obj: x\nSubject To\n c1: x + y <= 1\n c2: x + y >= 3\nBounds\n x <= 5\n y <= 5\nEnd");
        assert!(propagate(&problem, 5).infeasible.is_some());
    }

    #[test]
    fn semi_columns_never_receive_bounds() {
        let problem = parse("Minimize\n obj: x\nSubject To\n c1: x + y <= 4\nBounds\n 2 <= x <= 100\nSemi-Continuous\n x\nEnd");
        let result = propagate(&problem, 3);
        assert_eq!(boxed(&problem, &result.domains, "x"), (0.0, 100.0));
    }
}
