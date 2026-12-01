use std::fmt::{Display, Formatter, Result as FmtResult, Write as _};

use indexmap::IndexMap;
use indexmap::map::Entry;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::error::{EntityKind, LpParseError, LpResult};
use crate::interner::{NameId, NameInterner};
use crate::lexer::{Lexer, ParseResult, RawCoefficient, RawConstraint, RawObjective, RawQuadraticTerm};
use crate::lp::LpProblemParser;
use crate::model::{Coefficient, Constraint, ConstraintClass, Objective, QuadraticTerm, Sense, Variable, VariableKind, VariableType};
use crate::mps::{extract_mps_name, parse_mps};
use crate::{INFINITE_BOUND_THRESHOLD, NUMERIC_EPSILON};

/// Whether a coefficient is effectively zero: its magnitude is below
/// [`NUMERIC_EPSILON`].
///
/// The test is absolute on purpose. Measuring against the value being
/// replaced would drop a perfectly ordinary new coefficient (`50`) whenever
/// the old one was huge (`1e12`).
#[inline]
fn is_effectively_zero(value: f64) -> bool {
    debug_assert!(value.is_finite(), "is_effectively_zero called with non-finite value: {value}");
    value.abs() < NUMERIC_EPSILON
}

/// Apply a discrete kind to names, interning each and updating the variable map.
/// Kind is set without clobbering existing bounds.
#[inline]
fn apply_variable_kind(interner: &mut NameInterner, variables: &mut IndexMap<NameId, Variable>, names: &[&str], kind: VariableKind) {
    for &name in names {
        let id = interner.intern(name);
        match variables.entry(id) {
            Entry::Occupied(mut entry) => {
                let existing = entry.get().kind;
                // Only override continuous (default) kind so explicit SOS/binary from bounds wins,
                // except that binary beats general/integer: `{0, 1}` is the stronger statement.
                if existing == VariableKind::Continuous || is_binary_over_integer(existing, kind) {
                    entry.get_mut().set_kind(kind);
                } else if is_semi_integer(existing, kind) {
                    entry.get_mut().set_kind(VariableKind::SemiInteger);
                }
            }
            Entry::Vacant(entry) => {
                entry.insert(Variable::new(id).with_kind(kind));
            }
        }
    }
}

/// Whether declaring `new` on a variable already of kind `existing` makes it
/// binary: a variable listed in both `generals` (or `integers`) and
/// `binaries` is binary, whichever section comes first.
const fn is_binary_over_integer(existing: VariableKind, new: VariableKind) -> bool {
    matches!((existing, new), (VariableKind::General | VariableKind::Integer, VariableKind::Binary))
}

/// Whether declaring `new` on a variable already of kind `existing` makes it
/// semi-integer (CPLEX: listed in both `generals` and `semi-continuous`).
///
/// A binary variable is excluded: semi-continuity adds nothing to `{0, 1}`.
const fn is_semi_integer(existing: VariableKind, new: VariableKind) -> bool {
    matches!(
        (existing, new),
        (VariableKind::General | VariableKind::Integer, VariableKind::SemiContinuous)
            | (VariableKind::SemiContinuous, VariableKind::General | VariableKind::Integer)
    )
}

/// Update a coefficient in a vector using index-based `swap_remove`.
#[inline]
fn update_coefficient_vec(coefficients: &mut Vec<Coefficient>, variable_id: NameId, new_value: f64) {
    if let Some(idx) = coefficients.iter().position(|c| c.name == variable_id) {
        if is_effectively_zero(new_value) {
            coefficients.swap_remove(idx);
        } else {
            coefficients[idx].value = new_value;
        }
    } else if !is_effectively_zero(new_value) {
        coefficients.push(Coefficient { name: variable_id, value: new_value });
    }
}

/// Drop a leading UTF-8 byte order mark, which some Windows editors write.
#[inline]
fn strip_byte_order_mark(input: &str) -> &str {
    input.strip_prefix('\u{FEFF}').unwrap_or(input)
}

/// Extract the problem name from LP file header comments.
///
/// Supports multiple formats:
/// 1. `\Problem name: my_problem` or `\\Problem name: my_problem`
/// 2. `\* my_problem *\` (CPLEX block comment style)
///
/// Only the leading comment block is scanned: the scan stops at the first
/// non-comment, non-blank line, so files without a name comment don't pay
/// for a full-file scan.
fn extract_problem_name(input: &str) -> Option<String> {
    for line in input.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !trimmed.starts_with('\\') {
            return None;
        }

        // Handle block comment format: \* name *\
        if let Some(inner) = trimmed.strip_prefix("\\*").and_then(|s| s.strip_suffix("*\\")) {
            let name = inner.trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }

        // Handle single/double backslash prefix
        let content = trimmed.strip_prefix("\\\\").or_else(|| trimmed.strip_prefix('\\'));

        if let Some(c) = content {
            let c = c.trim();
            let prefix = "problem name:";
            if c.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix)) {
                return Some(c[prefix.len()..].trim().to_string());
            }
        }
    }
    None
}

/// Register variables from coefficient lists into the variables map.
#[inline]
fn register_variables_from_coefficients(
    variables: &mut IndexMap<NameId, Variable>,
    coefficients: &[Coefficient],
    var_type: Option<&VariableType>,
) {
    for coeff in coefficients {
        variables.entry(coeff.name).or_insert_with(|| {
            let v = Variable::new(coeff.name);
            if let Some(vt) = var_type { v.with_var_type(vt.clone()) } else { v }
        });
    }
}

/// The error for a sum of repeated terms that overflowed to infinity (or
/// NaN), located at the entry's byte offset when it has one.
fn merged_overflow_error(what: &str, byte_offset: Option<usize>) -> LpParseError {
    let message = format!("the {what} overflows when its repeated terms are summed");
    match byte_offset {
        Some(position) => LpParseError::parse_error(position, message),
        None => LpParseError::validation_error(message),
    }
}

/// Rows at most this long are merged by a linear scan; longer ones use a
/// hash index. Most LP rows are short, where a scan beats hashing.
const LINEAR_MERGE_LIMIT: usize = 16;

/// Intern a slice of raw coefficients into model coefficients.
///
/// Repeated terms for the same variable (`x + x`) are summed, matching
/// solver LP readers; first-occurrence order is preserved.
///
/// # Errors
///
/// Returns an error when a sum of finite terms overflows.
#[inline]
fn intern_coefficients(interner: &mut NameInterner, raw: &[RawCoefficient<'_>], byte_offset: Option<usize>) -> LpResult<Vec<Coefficient>> {
    let mut merged: Vec<Coefficient> = Vec::with_capacity(raw.len());
    let mut index: FxHashMap<NameId, usize> = FxHashMap::default();
    if raw.len() > LINEAR_MERGE_LIMIT {
        index.reserve(raw.len());
    }
    for rc in raw {
        let name = interner.intern(rc.name);
        let existing = if raw.len() > LINEAR_MERGE_LIMIT { index.get(&name).copied() } else { merged.iter().position(|c| c.name == name) };
        if let Some(at) = existing {
            let sum = merged[at].value + rc.value;
            if !sum.is_finite() {
                return Err(merged_overflow_error(&format!("coefficient of '{}'", rc.name), byte_offset));
            }
            merged[at].value = sum;
        } else {
            if raw.len() > LINEAR_MERGE_LIMIT {
                index.insert(name, merged.len());
            }
            merged.push(Coefficient { name, value: rc.value });
        }
    }
    debug_assert!(merged.len() <= raw.len(), "merging never adds terms");
    Ok(merged)
}

/// Intern raw quadratic terms. Repeated products of the same pair (`x * y`
/// and `y * x` included) are summed into the first occurrence, keeping its
/// orientation, so a written model reads back identically.
///
/// # Errors
///
/// Returns an error when a sum of finite terms overflows.
fn intern_quadratic(interner: &mut NameInterner, raw: &[RawQuadraticTerm<'_>], byte_offset: Option<usize>) -> LpResult<Vec<QuadraticTerm>> {
    let mut merged: Vec<QuadraticTerm> = Vec::with_capacity(raw.len());
    let mut index: FxHashMap<(NameId, NameId), usize> = FxHashMap::default();
    for term in raw {
        let (var1, var2) = (interner.intern(term.var1), interner.intern(term.var2));
        let key = if var1 <= var2 { (var1, var2) } else { (var2, var1) };
        if let Some(&at) = index.get(&key) {
            let sum = merged[at].coefficient + term.coefficient;
            if !sum.is_finite() {
                let what = format!("quadratic coefficient of '{} * {}'", interner.resolve(var1), interner.resolve(var2));
                return Err(merged_overflow_error(&what, byte_offset));
            }
            merged[at].coefficient = sum;
        } else {
            index.insert(key, merged.len());
            merged.push(QuadraticTerm { var1, var2, coefficient: term.coefficient });
        }
    }
    debug_assert!(merged.len() <= raw.len(), "merging never adds terms");
    Ok(merged)
}

/// Intern a raw constraint into a model constraint.
///
/// # Errors
///
/// Returns an error when summing repeated terms overflows.
#[inline]
fn intern_constraint(interner: &mut NameInterner, raw: &RawConstraint<'_>) -> LpResult<Constraint> {
    Ok(match raw {
        RawConstraint::Standard { name, coefficients, operator, rhs, byte_offset } => Constraint::Standard {
            name: interner.intern(name),
            coefficients: intern_coefficients(interner, coefficients, *byte_offset)?,
            operator: *operator,
            rhs: *rhs,
            byte_offset: *byte_offset,
        },
        RawConstraint::SOS { name, sos_type, weights, byte_offset } => Constraint::SOS {
            name: interner.intern(name),
            sos_type: *sos_type,
            weights: intern_coefficients(interner, weights, *byte_offset)?,
            byte_offset: *byte_offset,
        },
        RawConstraint::General { name, resultant, function, byte_offset } => Constraint::General {
            name: interner.intern(name),
            resultant: interner.intern(resultant),
            function: function.map_variables(|v| interner.intern(v)),
            byte_offset: *byte_offset,
        },
        RawConstraint::Quadratic { name, coefficients, quadratic, operator, rhs, byte_offset } => Constraint::Quadratic {
            name: interner.intern(name),
            coefficients: intern_coefficients(interner, coefficients, *byte_offset)?,
            quadratic: intern_quadratic(interner, quadratic, *byte_offset)?,
            operator: *operator,
            rhs: *rhs,
            byte_offset: *byte_offset,
        },
        RawConstraint::Indicator { name, variable, active_value, coefficients, operator, rhs, byte_offset } => Constraint::Indicator {
            name: interner.intern(name),
            variable: interner.intern(variable),
            active_value: *active_value,
            coefficients: intern_coefficients(interner, coefficients, *byte_offset)?,
            operator: *operator,
            rhs: *rhs,
            byte_offset: *byte_offset,
        },
    })
}

/// Intern a raw objective into a model objective.
///
/// # Errors
///
/// Returns an error when summing repeated terms overflows.
#[inline]
fn intern_objective(interner: &mut NameInterner, raw: &RawObjective<'_>) -> LpResult<Objective> {
    Ok(Objective {
        name: interner.intern(&raw.name),
        coefficients: intern_coefficients(interner, &raw.coefficients, raw.byte_offset)?,
        constant: raw.constant,
        quadratic: intern_quadratic(interner, &raw.quadratic, raw.byte_offset)?,
        attributes: raw.attributes,
        byte_offset: raw.byte_offset,
    })
}

/// Represents a Linear Programming (LP) problem.
///
/// All name strings are stored in the embedded [`NameInterner`] and referenced
/// by [`NameId`] throughout, so the problem does not borrow from the input
/// and each name is stored once. The maps are [`IndexMap`]s, which keep
/// declaration order, so a parsed problem is written back out in the order it
/// was read.
///
/// The fields are public for reading and for direct edits; the mutation
/// methods keep the maps consistent with each other (for example
/// [`Self::rename_variable`] updates every constraint), which direct edits do
/// not.
#[derive(Clone, Debug, Default)]
pub struct LpProblem {
    /// The problem name (from comments), not interned.
    pub name: Option<String>,
    /// The optimisation sense (minimise/maximise).
    pub sense: Sense,
    /// Objectives keyed by interned name.
    pub objectives: IndexMap<NameId, Objective>,
    /// Constraints keyed by interned name.
    pub constraints: IndexMap<NameId, Constraint>,
    /// Variables keyed by interned name.
    pub variables: IndexMap<NameId, Variable>,
    /// Class of each constraint that is not an ordinary one (lazy constraints
    /// and user cuts), keyed by constraint name. A constraint with no entry is
    /// [`ConstraintClass::Normal`]; use [`Self::constraint_class`] to read it.
    ///
    /// Invariant: every key names a constraint in [`Self::constraints`] and no
    /// value is [`ConstraintClass::Normal`].
    pub constraint_classes: IndexMap<NameId, ConstraintClass>,
    /// The name interner holding all interned strings.
    pub interner: NameInterner,
    /// Non-fatal problems found while reading the input (for example MPS
    /// sections that were skipped). Empty for problems built in code.
    pub parse_warnings: Vec<String>,
}

impl LpProblem {
    #[must_use]
    #[inline]
    /// Create a new empty `LpProblem`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Intern a name string, returning its [`NameId`].
    /// Convenience wrapper around `self.interner.intern()`.
    #[inline]
    pub fn intern(&mut self, name: &str) -> NameId {
        self.interner.intern(name)
    }

    /// Resolve a [`NameId`] back to its string.
    /// Convenience wrapper around `self.interner.resolve()`.
    #[inline]
    #[must_use]
    pub fn resolve(&self, id: NameId) -> &str {
        self.interner.resolve(id)
    }

    /// Look up a [`NameId`] for a name string without interning.
    /// Returns `None` if the name has not been interned.
    #[inline]
    #[must_use]
    pub fn name_id(&self, name: &str) -> Option<NameId> {
        self.interner.get(name)
    }

    /// Ensure a variable exists in the problem, creating it with the given type if not present.
    #[inline]
    fn ensure_variable_exists(&mut self, name_id: NameId, var_type: Option<VariableType>) {
        if let Entry::Vacant(entry) = self.variables.entry(name_id) {
            let variable = var_type.map_or_else(|| Variable::new(name_id), |vt| Variable::new(name_id).with_var_type(vt));
            entry.insert(variable);
        }
    }

    #[must_use]
    #[inline]
    /// Override the problem name.
    pub fn with_problem_name(self, problem_name: impl Into<String>) -> Self {
        Self { name: Some(problem_name.into()), ..self }
    }

    #[must_use]
    #[inline]
    /// Override the problem sense.
    pub fn with_sense(self, sense: Sense) -> Self {
        Self { sense, ..self }
    }

    #[must_use]
    #[inline]
    /// Returns the name of the LP Problem.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    #[must_use]
    #[inline]
    /// Returns the number of constraints.
    pub fn constraint_count(&self) -> usize {
        self.constraints.len()
    }

    #[must_use]
    #[inline]
    /// Returns the number of objectives.
    pub fn objective_count(&self) -> usize {
        self.objectives.len()
    }

    #[must_use]
    #[inline]
    /// Returns the number of variables.
    pub fn variable_count(&self) -> usize {
        self.variables.len()
    }

    #[inline]
    /// Parse a `LpProblem` from a string slice (LP format).
    ///
    /// # Example
    ///
    /// ```rust
    /// use lp_parser_rs::LpProblem;
    ///
    /// let problem = LpProblem::parse("Minimize\n obj: x + 2 y\nSubject To\n c1: x + y >= 1\nEnd")?;
    /// assert_eq!(problem.variable_count(), 2);
    /// assert_eq!(problem.constraint_count(), 1);
    /// # Ok::<(), lp_parser_rs::LpParseError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the input string is not a valid LP file format.
    pub fn parse(input: &str) -> LpResult<Self> {
        Self::try_from(input)
    }

    /// Parse a `LpProblem` from an MPS-format string.
    ///
    /// # Example
    ///
    /// ```rust
    /// use lp_parser_rs::LpProblem;
    ///
    /// let input = "\
    /// NAME          example
    /// ROWS
    ///  N  COST
    ///  L  LIM1
    /// COLUMNS
    ///     X         COST      1.0   LIM1      1.0
    ///     Y         COST      2.0   LIM1      1.0
    /// RHS
    ///     RHS       LIM1      4.0
    /// ENDATA
    /// ";
    ///
    /// let problem = LpProblem::parse_mps(input)?;
    /// assert_eq!(problem.name(), Some("example"));
    /// assert_eq!(problem.variable_count(), 2);
    /// # Ok::<(), lp_parser_rs::LpParseError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the input string is not valid MPS format.
    pub fn parse_mps(input: &str) -> LpResult<Self> {
        let input = strip_byte_order_mark(input);
        // Empty-input validation is owned by the inner MPS parser.
        let problem_name = extract_mps_name(input);
        let parsed = parse_mps(input)?;
        from_parse_result(parsed, problem_name)
    }

    /// Whether `path` names an MPS file: a `.mps` extension in any case. Every
    /// command-line tool in this workspace picks its parser with this rule.
    #[must_use]
    pub fn is_mps_path(path: &std::path::Path) -> bool {
        path.extension().and_then(|extension| extension.to_str()).is_some_and(|extension| extension.eq_ignore_ascii_case("mps"))
    }

    /// Parse `input` as the file at `path` would be read: MPS for a `.mps`
    /// extension (see [`Self::is_mps_path`]), otherwise LP.
    ///
    /// # Example
    ///
    /// ```rust
    /// use std::path::Path;
    /// use lp_parser_rs::LpProblem;
    ///
    /// let problem = LpProblem::parse_for_path("Minimize\n obj: x\nSubject To\n c1: x >= 1\nEnd", Path::new("model.lp"))?;
    /// assert_eq!(problem.variable_count(), 1);
    /// # Ok::<(), lp_parser_rs::LpParseError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if `input` is not valid in the format the extension names.
    pub fn parse_for_path(input: &str, path: &std::path::Path) -> LpResult<Self> {
        if Self::is_mps_path(path) { Self::parse_mps(input) } else { Self::parse(input) }
    }

    #[inline]
    /// Add a new variable to the problem.
    ///
    /// If a variable with the same name already exists, it will be replaced.
    pub fn add_variable(&mut self, variable: Variable) {
        debug_assert!(!self.interner.resolve(variable.name).is_empty(), "variable name must not be empty");
        self.variables.insert(variable.name, variable);
    }

    /// The class of the constraint named by `id`: [`ConstraintClass::Normal`]
    /// unless it was declared lazy or a user cut.
    #[inline]
    #[must_use]
    pub fn constraint_class(&self, id: NameId) -> ConstraintClass {
        self.constraint_classes.get(&id).copied().unwrap_or_default()
    }

    /// Set the class of a constraint (ordinary, lazy or user cut).
    ///
    /// # Errors
    ///
    /// Returns an error if the constraint does not exist, or if it is an SOS
    /// or general constraint and `class` is not [`ConstraintClass::Normal`]
    /// (those have their own sections and cannot be lazy or a cut).
    pub fn set_constraint_class(&mut self, constraint_name: &str, class: ConstraintClass) -> LpResult<()> {
        Self::check_name(constraint_name, "constraint_name")?;
        let con_id = self
            .interner
            .get(constraint_name)
            .filter(|id| self.constraints.contains_key(id))
            .ok_or_else(|| LpParseError::not_found(EntityKind::Constraint, constraint_name))?;
        if class.is_normal() {
            self.constraint_classes.shift_remove(&con_id);
            return Ok(());
        }
        if matches!(self.constraints[&con_id], Constraint::SOS { .. } | Constraint::General { .. }) {
            return Err(LpParseError::invalid_operation("SOS and general constraints cannot be lazy constraints or user cuts"));
        }
        self.constraint_classes.insert(con_id, class);
        Ok(())
    }

    #[inline]
    /// Add a new constraint to the problem.
    ///
    /// If a constraint with the same name already exists, it will be replaced,
    /// and the replacement is an ordinary constraint (see
    /// [`Self::set_constraint_class`]).
    pub fn add_constraint(&mut self, constraint: Constraint) {
        debug_assert!(!self.interner.resolve(constraint.name()).is_empty(), "constraint name must not be empty");
        let name_id = constraint.name();

        match &constraint {
            Constraint::SOS { weights, .. } => {
                for coeff in weights {
                    self.ensure_variable_exists(coeff.name, Some(VariableType::SOS));
                    // SOS membership sets kind without wiping bounds.
                }
            }
            Constraint::Standard { .. } | Constraint::Indicator { .. } | Constraint::Quadratic { .. } | Constraint::General { .. } => {
                constraint.for_each_variable(|id| self.ensure_variable_exists(id, None));
            }
        }

        self.constraint_classes.shift_remove(&name_id);
        self.constraints.insert(name_id, constraint);
    }

    #[inline]
    /// Add a new objective to the problem.
    ///
    /// If an objective with the same name already exists, it will be replaced.
    pub fn add_objective(&mut self, objective: Objective) {
        debug_assert!(!self.interner.resolve(objective.name).is_empty(), "objective name must not be empty");
        for coeff in &objective.coefficients {
            self.ensure_variable_exists(coeff.name, None);
        }
        for term in &objective.quadratic {
            self.ensure_variable_exists(term.var1, None);
            self.ensure_variable_exists(term.var2, None);
        }

        let name_id = objective.name;
        self.objectives.insert(name_id, objective);
    }

    // LP Problem Modification Methods

    /// Reject a non-finite numeric input at the API boundary.
    fn check_finite(value: f64, what: &str) -> LpResult<()> {
        if value.is_finite() {
            return Ok(());
        }
        Err(LpParseError::validation_error(format!("{what} must be a finite number, got: {value}")))
    }

    /// Reject an empty name at the API boundary. See [`Self::check_finite`].
    fn check_name(name: &str, what: &str) -> LpResult<()> {
        if name.is_empty() { Err(LpParseError::validation_error(format!("{what} must not be empty"))) } else { Ok(()) }
    }

    /// Update a variable coefficient in an objective.
    ///
    /// Adds the term if the variable is not in the objective yet (creating the
    /// variable if needed); a coefficient whose magnitude is below `1e-10`
    /// removes the term instead.
    ///
    /// # Errors
    ///
    /// Returns an error if the specified objective does not exist, `variable_name`
    /// is empty, or `new_coefficient` is not finite.
    pub fn update_objective_coefficient(&mut self, objective_name: &str, variable_name: &str, new_coefficient: f64) -> LpResult<()> {
        Self::check_name(variable_name, "variable_name")?;
        Self::check_finite(new_coefficient, "coefficient")?;

        let obj_id = self.interner.get(objective_name).ok_or_else(|| LpParseError::not_found(EntityKind::Objective, objective_name))?;

        let var_id = self.interner.intern(variable_name);

        let objective = self.objectives.get_mut(&obj_id).ok_or_else(|| LpParseError::not_found(EntityKind::Objective, objective_name))?;

        update_coefficient_vec(&mut objective.coefficients, var_id, new_coefficient);

        if !is_effectively_zero(new_coefficient) {
            self.variables.entry(var_id).or_insert_with(|| Variable::new(var_id));
        }

        Ok(())
    }

    /// Update a variable coefficient in a constraint.
    ///
    /// Works on the linear part of standard, indicator and quadratic
    /// constraints. As with [`Self::update_objective_coefficient`], a missing
    /// term is added and a coefficient below `1e-10` in magnitude removes it.
    ///
    /// # Errors
    ///
    /// Returns an error if the constraint does not exist, is an SOS or general
    /// constraint, `variable_name` is empty, or `new_coefficient` is not finite.
    pub fn update_constraint_coefficient(&mut self, constraint_name: &str, variable_name: &str, new_coefficient: f64) -> LpResult<()> {
        Self::check_name(variable_name, "variable_name")?;
        Self::check_finite(new_coefficient, "coefficient")?;

        let con_id = self.interner.get(constraint_name).ok_or_else(|| LpParseError::not_found(EntityKind::Constraint, constraint_name))?;

        let var_id = self.interner.intern(variable_name);

        let constraint =
            self.constraints.get_mut(&con_id).ok_or_else(|| LpParseError::not_found(EntityKind::Constraint, constraint_name))?;

        match constraint {
            // The linear coefficients of an indicator's constraint or a quadratic constraint.
            Constraint::Standard { coefficients, .. }
            | Constraint::Indicator { coefficients, .. }
            | Constraint::Quadratic { coefficients, .. } => {
                update_coefficient_vec(coefficients, var_id, new_coefficient);

                if !is_effectively_zero(new_coefficient) {
                    self.variables.entry(var_id).or_insert_with(|| Variable::new(var_id));
                }
            }
            Constraint::SOS { .. } => {
                return Err(LpParseError::invalid_operation("Cannot update coefficients in SOS constraints using this method"));
            }
            Constraint::General { .. } => {
                return Err(LpParseError::invalid_operation("general constraints have no coefficients to update"));
            }
        }

        Ok(())
    }

    /// Update the right-hand side value of a constraint.
    ///
    /// # Example
    ///
    /// Parse, mutate, and write back. The rest of the mutation API
    /// (`rename_*`, `update_*`, `remove_*`) follows the same pattern:
    ///
    /// ```rust
    /// use lp_parser_rs::LpProblem;
    /// use lp_parser_rs::writer::write_lp_string;
    ///
    /// let mut problem = LpProblem::parse("Minimize\n obj: x\nSubject To\n c1: x >= 1\nEnd")?;
    /// problem.update_constraint_rhs("c1", 5.0)?;
    /// assert!(write_lp_string(&problem)?.contains("c1: x >= 5"));
    /// # Ok::<(), lp_parser_rs::LpParseError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the constraint does not exist, is an SOS or general
    /// constraint, `constraint_name` is empty, or `new_rhs` is not finite.
    pub fn update_constraint_rhs(&mut self, constraint_name: &str, new_rhs: f64) -> LpResult<()> {
        Self::check_name(constraint_name, "constraint_name")?;
        Self::check_finite(new_rhs, "right-hand side")?;
        let con_id = self.interner.get(constraint_name).ok_or_else(|| LpParseError::not_found(EntityKind::Constraint, constraint_name))?;

        let constraint =
            self.constraints.get_mut(&con_id).ok_or_else(|| LpParseError::not_found(EntityKind::Constraint, constraint_name))?;

        match constraint {
            Constraint::Standard { rhs, .. } | Constraint::Indicator { rhs, .. } | Constraint::Quadratic { rhs, .. } => {
                *rhs = new_rhs;
                Ok(())
            }
            Constraint::SOS { .. } => Err(LpParseError::invalid_operation("SOS constraints do not have right-hand side values")),
            Constraint::General { .. } => Err(LpParseError::invalid_operation("general constraints do not have right-hand side values")),
        }
    }

    /// Rename a variable throughout the entire problem.
    ///
    /// # Errors
    ///
    /// Returns an error if the variable does not exist, the new name is already in
    /// use, or either name is empty.
    ///
    /// # Panics
    ///
    /// Panics if the internal state is inconsistent (variable passed filter but missing from map).
    pub fn rename_variable(&mut self, old_name: &str, new_name: &str) -> LpResult<()> {
        Self::check_name(old_name, "old_name")?;
        Self::check_name(new_name, "new_name")?;
        let old_id = self
            .interner
            .get(old_name)
            .filter(|id| self.variables.contains_key(id))
            .ok_or_else(|| LpParseError::not_found(EntityKind::Variable, old_name))?;

        let new_id = self.interner.intern(new_name);

        if old_id != new_id && self.variables.contains_key(&new_id) {
            return Err(LpParseError::already_exists(EntityKind::Variable, new_name));
        }

        let (index, _, variable) = self.variables.shift_remove_full(&old_id).expect("variable must exist: filter check passed");
        let new_variable = Variable::new(new_id).with_kind(variable.kind).with_bounds(variable.bounds);
        self.variables.shift_insert(index, new_id, new_variable);

        // PERF: O(n*m) scan over all objectives and constraints to rename the variable.
        // Acceptable because rename is infrequent in typical LP workflows. For mutation-heavy
        // workloads, prefer batch operations or maintain a reverse index.
        let rename_terms = |terms: &mut [QuadraticTerm]| {
            for term in terms {
                if term.var1 == old_id {
                    term.var1 = new_id;
                }
                if term.var2 == old_id {
                    term.var2 = new_id;
                }
            }
        };
        for objective in self.objectives.values_mut() {
            for coeff in &mut objective.coefficients {
                if coeff.name == old_id {
                    coeff.name = new_id;
                }
            }
            rename_terms(&mut objective.quadratic);
        }

        for constraint in self.constraints.values_mut() {
            match constraint {
                Constraint::Standard { coefficients, .. } => {
                    for coeff in coefficients {
                        if coeff.name == old_id {
                            coeff.name = new_id;
                        }
                    }
                }
                Constraint::Indicator { variable, coefficients, .. } => {
                    if *variable == old_id {
                        *variable = new_id;
                    }
                    for coeff in coefficients {
                        if coeff.name == old_id {
                            coeff.name = new_id;
                        }
                    }
                }
                Constraint::Quadratic { coefficients, quadratic, .. } => {
                    for coeff in coefficients {
                        if coeff.name == old_id {
                            coeff.name = new_id;
                        }
                    }
                    rename_terms(quadratic);
                }
                Constraint::General { resultant, function, .. } => {
                    for variable in std::iter::once(resultant).chain(function.variables_mut()) {
                        if *variable == old_id {
                            *variable = new_id;
                        }
                    }
                }
                Constraint::SOS { weights, .. } => {
                    for weight in weights {
                        if weight.name == old_id {
                            weight.name = new_id;
                        }
                    }
                }
            }
        }

        debug_assert!(!self.variables.contains_key(&old_id), "postcondition: old_id must be gone from variables");
        debug_assert!(self.variables.contains_key(&new_id), "postcondition: new_id must be present in variables");
        Ok(())
    }

    /// Rename a constraint.
    ///
    /// # Errors
    ///
    /// Returns an error if the constraint does not exist, the new name is already in
    /// use, or either name is empty.
    ///
    /// # Panics
    ///
    /// Panics if the internal state is inconsistent (constraint passed filter but missing from map).
    pub fn rename_constraint(&mut self, old_name: &str, new_name: &str) -> LpResult<()> {
        Self::check_name(old_name, "old_name")?;
        Self::check_name(new_name, "new_name")?;
        let old_id = self
            .interner
            .get(old_name)
            .filter(|id| self.constraints.contains_key(id))
            .ok_or_else(|| LpParseError::not_found(EntityKind::Constraint, old_name))?;

        let new_id = self.interner.intern(new_name);

        if old_id != new_id && self.constraints.contains_key(&new_id) {
            return Err(LpParseError::already_exists(EntityKind::Constraint, new_name));
        }

        let (index, _, mut constraint) = self.constraints.shift_remove_full(&old_id).expect("constraint must exist: filter check passed");

        *constraint.name_mut() = new_id;

        self.constraints.shift_insert(index, new_id, constraint);
        if let Some((class_index, _, class)) = self.constraint_classes.shift_remove_full(&old_id) {
            self.constraint_classes.shift_insert(class_index, new_id, class);
        }

        debug_assert!(!self.constraints.contains_key(&old_id), "postcondition: old_id must be gone from constraints");
        debug_assert!(self.constraints.contains_key(&new_id), "postcondition: new_id must be present in constraints");
        Ok(())
    }

    /// Rename an objective.
    ///
    /// # Errors
    ///
    /// Returns an error if the objective does not exist, the new name is already in
    /// use, or either name is empty.
    ///
    /// # Panics
    ///
    /// Panics if the internal state is inconsistent (objective passed filter but missing from map).
    pub fn rename_objective(&mut self, old_name: &str, new_name: &str) -> LpResult<()> {
        Self::check_name(old_name, "old_name")?;
        Self::check_name(new_name, "new_name")?;
        let old_id = self
            .interner
            .get(old_name)
            .filter(|id| self.objectives.contains_key(id))
            .ok_or_else(|| LpParseError::not_found(EntityKind::Objective, old_name))?;

        let new_id = self.interner.intern(new_name);

        if old_id != new_id && self.objectives.contains_key(&new_id) {
            return Err(LpParseError::already_exists(EntityKind::Objective, new_name));
        }

        let (index, _, mut objective) = self.objectives.shift_remove_full(&old_id).expect("objective must exist: filter check passed");
        objective.name = new_id;
        self.objectives.shift_insert(index, new_id, objective);

        debug_assert!(!self.objectives.contains_key(&old_id), "postcondition: old_id must be gone from objectives");
        debug_assert!(self.objectives.contains_key(&new_id), "postcondition: new_id must be present in objectives");
        Ok(())
    }

    /// Remove a variable from the entire problem.
    ///
    /// # Errors
    ///
    /// Returns an error if `variable_name` is empty, the variable does not
    /// exist, or it is the indicator variable of an indicator constraint or
    /// appears in a general constraint (remove the constraint first: dropping
    /// only part of it would change what it means).
    ///
    /// An SOS set left with no members is removed too.
    pub fn remove_variable(&mut self, variable_name: &str) -> LpResult<()> {
        Self::check_name(variable_name, "variable_name")?;
        let var_id = self
            .interner
            .get(variable_name)
            .filter(|id| self.variables.contains_key(id))
            .ok_or_else(|| LpParseError::not_found(EntityKind::Variable, variable_name))?;

        if let Some(constraint) =
            self.constraints.values().find(|c| matches!(c, Constraint::Indicator { variable, .. } if *variable == var_id))
        {
            return Err(LpParseError::invalid_operation(format!(
                "variable '{variable_name}' is the indicator of constraint '{}'; remove that constraint first",
                self.interner.resolve(constraint.name())
            )));
        }
        if let Some(constraint) = self.constraints.values().find(|c| {
            matches!(c, Constraint::General { resultant, function, .. } if *resultant == var_id || function.variables().contains(&var_id))
        }) {
            return Err(LpParseError::invalid_operation(format!(
                "variable '{variable_name}' appears in general constraint '{}'; remove that constraint first",
                self.interner.resolve(constraint.name())
            )));
        }

        self.variables.shift_remove(&var_id);

        // PERF: O(n*m) scan over all objectives and constraints to remove the variable.
        // Acceptable because removal is infrequent in typical LP workflows. For mutation-heavy
        // workloads, prefer batch operations or maintain a reverse index.
        for objective in self.objectives.values_mut() {
            objective.coefficients.retain(|c| c.name != var_id);
            objective.quadratic.retain(|t| t.var1 != var_id && t.var2 != var_id);
        }

        for constraint in self.constraints.values_mut() {
            match constraint {
                Constraint::Standard { coefficients, .. } | Constraint::Indicator { coefficients, .. } => {
                    coefficients.retain(|c| c.name != var_id);
                }
                Constraint::Quadratic { name, coefficients, quadratic, operator, rhs, byte_offset } => {
                    coefficients.retain(|c| c.name != var_id);
                    quadratic.retain(|t| t.var1 != var_id && t.var2 != var_id);
                    if quadratic.is_empty() {
                        // No quadratic term left: it is an ordinary linear constraint now.
                        *constraint = Constraint::Standard {
                            name: *name,
                            coefficients: std::mem::take(coefficients),
                            operator: *operator,
                            rhs: *rhs,
                            byte_offset: *byte_offset,
                        };
                    }
                }
                Constraint::SOS { weights, .. } => {
                    weights.retain(|w| w.name != var_id);
                }
                // Refused above when it references the variable.
                Constraint::General { .. } => {}
            }
        }

        // An SOS set with no members cannot be written validly, so it goes with its last member.
        let emptied: Vec<NameId> = self
            .constraints
            .iter()
            .filter(|(_, c)| matches!(c, Constraint::SOS { weights, .. } if weights.is_empty()))
            .map(|(id, _)| *id)
            .collect();
        for id in emptied {
            self.constraints.shift_remove(&id);
            self.constraint_classes.shift_remove(&id);
        }

        debug_assert!(!self.variables.contains_key(&var_id), "postcondition: variable must be removed");
        Ok(())
    }

    /// Remove a constraint from the problem.
    ///
    /// # Errors
    ///
    /// Returns an error if `constraint_name` is empty or the constraint does
    /// not exist.
    pub fn remove_constraint(&mut self, constraint_name: &str) -> LpResult<()> {
        Self::check_name(constraint_name, "constraint_name")?;
        let con_id = self.interner.get(constraint_name).ok_or_else(|| LpParseError::not_found(EntityKind::Constraint, constraint_name))?;

        if self.constraints.shift_remove(&con_id).is_none() {
            return Err(LpParseError::not_found(EntityKind::Constraint, constraint_name));
        }
        self.constraint_classes.shift_remove(&con_id);
        Ok(())
    }

    /// Remove an objective from the problem.
    ///
    /// # Errors
    ///
    /// Returns an error if `objective_name` is empty or the objective does not
    /// exist.
    pub fn remove_objective(&mut self, objective_name: &str) -> LpResult<()> {
        Self::check_name(objective_name, "objective_name")?;
        let obj_id = self.interner.get(objective_name).ok_or_else(|| LpParseError::not_found(EntityKind::Objective, objective_name))?;

        if self.objectives.shift_remove(&obj_id).is_none() {
            return Err(LpParseError::not_found(EntityKind::Objective, objective_name));
        }
        Ok(())
    }

    /// Update the type of a variable from a legacy [`VariableType`].
    ///
    /// A bound ([`VariableType::LowerBound`], [`VariableType::UpperBound`],
    /// [`VariableType::DoubleBound`]) is merged into the declared bounds, as in
    /// a `Bounds` section: the kind and any side it does not set are kept.
    /// Every other type replaces both the kind and the bounds; in particular
    /// [`VariableType::Free`] makes the variable continuous on `(-inf, +inf)`.
    ///
    /// # Errors
    ///
    /// Returns an error if `variable_name` is empty or the variable does not
    /// exist.
    pub fn update_variable_type(&mut self, variable_name: &str, new_type: VariableType) -> LpResult<()> {
        Self::check_name(variable_name, "variable_name")?;
        let var_id = self.interner.get(variable_name).ok_or_else(|| LpParseError::not_found(EntityKind::Variable, variable_name))?;

        let variable = self.variables.get_mut(&var_id).ok_or_else(|| LpParseError::not_found(EntityKind::Variable, variable_name))?;

        if matches!(new_type, VariableType::LowerBound(_) | VariableType::UpperBound(_) | VariableType::DoubleBound(_, _)) {
            let (kind, bounds) = new_type.into_kind_and_bounds();
            debug_assert_eq!(kind, VariableKind::Continuous, "a bound declaration carries no kind of its own");
            variable.set_bounds(variable.bounds.merge(bounds));
        } else {
            variable.set_var_type(new_type);
        }
        Ok(())
    }

    /// Set the problem name.
    pub fn set_name(&mut self, name: impl Into<String>) {
        self.name = Some(name.into());
    }

    /// Set the optimisation sense.
    pub const fn set_sense(&mut self, sense: Sense) {
        self.sense = sense;
    }
}

// Custom Serialize/Deserialize that resolves NameId → String on output and
// interns String → NameId on input. Inner model types (Coefficient, Constraint,
// Objective, Variable) are serialised through LpProblem — they don't need
// standalone serde impls.
#[cfg(feature = "serde")]
mod serde_support {
    use indexmap::IndexMap;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use crate::interner::{NameId, NameInterner};
    use crate::model::{
        Coefficient, ComparisonOp, Constraint, ConstraintClass, GeneralFunction, Objective, ObjectiveAttributes, QuadraticTerm, SOSType,
        Sense, Variable, VariableType,
    };
    use crate::problem::LpProblem;

    #[derive(Serialize, Deserialize)]
    struct SerdeCoefficient {
        name: String,
        value: f64,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "type")]
    enum SerdeConstraint {
        Standard {
            name: String,
            coefficients: Vec<SerdeCoefficient>,
            operator: ComparisonOp,
            rhs: f64,
            /// Omitted for ordinary constraints, so older snapshots still load.
            #[serde(default, skip_serializing_if = "is_normal")]
            class: ConstraintClass,
        },
        Sos {
            name: String,
            sos_type: SOSType,
            weights: Vec<SerdeCoefficient>,
        },
        General {
            name: String,
            resultant: String,
            function: GeneralFunction<String>,
        },
        Quadratic {
            name: String,
            coefficients: Vec<SerdeCoefficient>,
            quadratic: Vec<SerdeQuadraticTerm>,
            operator: ComparisonOp,
            rhs: f64,
            #[serde(default, skip_serializing_if = "is_normal")]
            class: ConstraintClass,
        },
        Indicator {
            name: String,
            variable: String,
            active_value: bool,
            coefficients: Vec<SerdeCoefficient>,
            operator: ComparisonOp,
            rhs: f64,
            #[serde(default, skip_serializing_if = "is_normal")]
            class: ConstraintClass,
        },
    }

    #[derive(Serialize, Deserialize)]
    struct SerdeObjective {
        name: String,
        coefficients: Vec<SerdeCoefficient>,
        // Default keeps pre-constant serialised problems deserialisable.
        #[serde(default)]
        constant: f64,
        /// Omitted for a linear objective, so older snapshots still load.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        quadratic: Vec<SerdeQuadraticTerm>,
        /// Omitted when no multi-objective attribute is set.
        #[serde(default, skip_serializing_if = "ObjectiveAttributes::is_empty")]
        attributes: ObjectiveAttributes,
    }

    #[derive(Serialize, Deserialize)]
    struct SerdeQuadraticTerm {
        var1: String,
        var2: String,
        coefficient: f64,
    }

    fn quadratic_to_serde(terms: &[QuadraticTerm], interner: &NameInterner) -> Vec<SerdeQuadraticTerm> {
        terms
            .iter()
            .map(|t| SerdeQuadraticTerm {
                var1: interner.resolve(t.var1).to_string(),
                var2: interner.resolve(t.var2).to_string(),
                coefficient: t.coefficient,
            })
            .collect()
    }

    fn quadratic_from_serde(terms: &[SerdeQuadraticTerm], interner: &mut NameInterner) -> Vec<QuadraticTerm> {
        terms
            .iter()
            .map(|t| QuadraticTerm { var1: interner.intern(&t.var1), var2: interner.intern(&t.var2), coefficient: t.coefficient })
            .collect()
    }

    #[derive(Serialize, Deserialize)]
    struct SerdeVariable {
        name: String,
        #[serde(default)]
        kind: crate::model::VariableKind,
        #[serde(default)]
        bounds: crate::model::VariableBounds,
        /// Legacy field retained for deserialising pre-split snapshots.
        #[serde(default, skip_serializing)]
        var_type: Option<VariableType>,
    }

    #[derive(Serialize, Deserialize)]
    struct SerdeLpProblem {
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        sense: Sense,
        objectives: Vec<SerdeObjective>,
        constraints: Vec<SerdeConstraint>,
        variables: Vec<SerdeVariable>,
    }

    // Serde's `skip_serializing_if` passes the field by reference.
    #[expect(clippy::trivially_copy_pass_by_ref)]
    const fn is_normal(class: &ConstraintClass) -> bool {
        class.is_normal()
    }

    fn coeff_to_serde(c: &Coefficient, interner: &NameInterner) -> SerdeCoefficient {
        SerdeCoefficient { name: interner.resolve(c.name).to_string(), value: c.value }
    }

    fn coeffs_to_serde(coeffs: &[Coefficient], interner: &NameInterner) -> Vec<SerdeCoefficient> {
        coeffs.iter().map(|c| coeff_to_serde(c, interner)).collect()
    }

    fn coeff_from_serde(sc: &SerdeCoefficient, interner: &mut NameInterner) -> Coefficient {
        Coefficient { name: interner.intern(&sc.name), value: sc.value }
    }

    fn coeffs_from_serde(scs: &[SerdeCoefficient], interner: &mut NameInterner) -> Vec<Coefficient> {
        scs.iter().map(|sc| coeff_from_serde(sc, interner)).collect()
    }

    impl Serialize for LpProblem {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let proxy = SerdeLpProblem {
                name: self.name.clone(),
                sense: self.sense.clone(),
                objectives: self
                    .objectives
                    .values()
                    .map(|obj| SerdeObjective {
                        name: self.interner.resolve(obj.name).to_string(),
                        coefficients: coeffs_to_serde(&obj.coefficients, &self.interner),
                        constant: obj.constant,
                        quadratic: quadratic_to_serde(&obj.quadratic, &self.interner),
                        attributes: obj.attributes,
                    })
                    .collect(),
                constraints: self
                    .constraints
                    .values()
                    .map(|con| match con {
                        Constraint::Standard { name, coefficients, operator, rhs, .. } => SerdeConstraint::Standard {
                            name: self.interner.resolve(*name).to_string(),
                            coefficients: coeffs_to_serde(coefficients, &self.interner),
                            operator: *operator,
                            rhs: *rhs,
                            class: self.constraint_class(*name),
                        },
                        Constraint::SOS { name, sos_type, weights, .. } => SerdeConstraint::Sos {
                            name: self.interner.resolve(*name).to_string(),
                            sos_type: *sos_type,
                            weights: coeffs_to_serde(weights, &self.interner),
                        },
                        Constraint::General { name, resultant, function, .. } => SerdeConstraint::General {
                            name: self.interner.resolve(*name).to_string(),
                            resultant: self.interner.resolve(*resultant).to_string(),
                            function: function.map_variables(|v| self.interner.resolve(*v).to_string()),
                        },
                        Constraint::Quadratic { name, coefficients, quadratic, operator, rhs, .. } => SerdeConstraint::Quadratic {
                            name: self.interner.resolve(*name).to_string(),
                            coefficients: coeffs_to_serde(coefficients, &self.interner),
                            quadratic: quadratic_to_serde(quadratic, &self.interner),
                            operator: *operator,
                            rhs: *rhs,
                            class: self.constraint_class(*name),
                        },
                        Constraint::Indicator { name, variable, active_value, coefficients, operator, rhs, .. } => {
                            SerdeConstraint::Indicator {
                                name: self.interner.resolve(*name).to_string(),
                                variable: self.interner.resolve(*variable).to_string(),
                                active_value: *active_value,
                                coefficients: coeffs_to_serde(coefficients, &self.interner),
                                operator: *operator,
                                rhs: *rhs,
                                class: self.constraint_class(*name),
                            }
                        }
                    })
                    .collect(),
                variables: self
                    .variables
                    .values()
                    .map(|var| SerdeVariable {
                        name: self.interner.resolve(var.name).to_string(),
                        kind: var.kind,
                        bounds: var.bounds,
                        var_type: None,
                    })
                    .collect(),
            };
            proxy.serialize(serializer)
        }
    }

    /// Rebuild one constraint (recording a non-default class in `constraint_classes`).
    fn constraint_from_serde(
        sc: &SerdeConstraint,
        interner: &mut NameInterner,
        constraint_classes: &mut IndexMap<NameId, ConstraintClass>,
    ) -> (NameId, Constraint) {
        match sc {
            SerdeConstraint::Standard { name, coefficients, operator, rhs, class } => {
                let name_id = interner.intern(name);
                if !class.is_normal() {
                    constraint_classes.insert(name_id, *class);
                }
                let con = Constraint::Standard {
                    name: name_id,
                    coefficients: coeffs_from_serde(coefficients, interner),
                    operator: *operator,
                    rhs: *rhs,
                    byte_offset: None,
                };
                (name_id, con)
            }
            SerdeConstraint::General { name, resultant, function } => {
                let name_id = interner.intern(name);
                let con = Constraint::General {
                    name: name_id,
                    resultant: interner.intern(resultant),
                    function: function.map_variables(|v| interner.intern(v)),
                    byte_offset: None,
                };
                (name_id, con)
            }
            SerdeConstraint::Quadratic { name, coefficients, quadratic, operator, rhs, class } => {
                let name_id = interner.intern(name);
                if !class.is_normal() {
                    constraint_classes.insert(name_id, *class);
                }
                let con = Constraint::Quadratic {
                    name: name_id,
                    coefficients: coeffs_from_serde(coefficients, interner),
                    quadratic: quadratic_from_serde(quadratic, interner),
                    operator: *operator,
                    rhs: *rhs,
                    byte_offset: None,
                };
                (name_id, con)
            }
            SerdeConstraint::Indicator { name, variable, active_value, coefficients, operator, rhs, class } => {
                let name_id = interner.intern(name);
                if !class.is_normal() {
                    constraint_classes.insert(name_id, *class);
                }
                let con = Constraint::Indicator {
                    name: name_id,
                    variable: interner.intern(variable),
                    active_value: *active_value,
                    coefficients: coeffs_from_serde(coefficients, interner),
                    operator: *operator,
                    rhs: *rhs,
                    byte_offset: None,
                };
                (name_id, con)
            }
            SerdeConstraint::Sos { name, sos_type, weights } => {
                let name_id = interner.intern(name);
                let con = Constraint::SOS {
                    name: name_id,
                    sos_type: *sos_type,
                    weights: coeffs_from_serde(weights, interner),
                    byte_offset: None,
                };
                (name_id, con)
            }
        }
    }
    impl<'de> Deserialize<'de> for LpProblem {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            let proxy = SerdeLpProblem::deserialize(deserializer)?;
            let mut interner = NameInterner::new();

            let objectives: IndexMap<NameId, Objective> = proxy
                .objectives
                .iter()
                .map(|so| {
                    let name_id = interner.intern(&so.name);
                    let obj = Objective {
                        name: name_id,
                        coefficients: coeffs_from_serde(&so.coefficients, &mut interner),
                        constant: so.constant,
                        quadratic: quadratic_from_serde(&so.quadratic, &mut interner),
                        attributes: so.attributes,
                        byte_offset: None,
                    };
                    (name_id, obj)
                })
                .collect();

            let mut constraint_classes: IndexMap<NameId, ConstraintClass> = IndexMap::new();
            let constraints: IndexMap<NameId, Constraint> =
                proxy.constraints.iter().map(|sc| constraint_from_serde(sc, &mut interner, &mut constraint_classes)).collect();

            let variables: IndexMap<NameId, Variable> = proxy
                .variables
                .iter()
                .map(|sv| {
                    let name_id = interner.intern(&sv.name);
                    let var = if let Some(ref vt) = sv.var_type {
                        Variable::new(name_id).with_var_type(vt.clone())
                    } else {
                        Variable::new(name_id).with_kind(sv.kind).with_bounds(sv.bounds)
                    };
                    (name_id, var)
                })
                .collect();

            Ok(Self {
                name: proxy.name,
                sense: proxy.sense,
                objectives,
                constraints,
                variables,
                constraint_classes,
                interner,
                parse_warnings: Vec::new(),
            })
        }
    }
}

impl Display for LpProblem {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        if let Some(problem_name) = self.name() {
            writeln!(f, "Problem name: {problem_name}")?;
        }
        writeln!(f, "Sense: {}", self.sense)?;
        writeln!(f, "Objectives: {}", self.objective_count())?;
        writeln!(f, "Constraints: {}", self.constraint_count())?;
        writeln!(f, "Variables: {}", self.variable_count())
    }
}

/// Convert a [`ParseResult`] into an [`LpProblem`], interning all names and
/// building the full model. Shared by both LP and MPS parse paths.
///
/// # Errors
///
/// Returns an error when summing the repeated terms of an entry overflows.
fn from_parse_result(mut parsed: ParseResult<'_>, problem_name: Option<String>) -> LpResult<LpProblem> {
    // An empty objective section with no constraints is degenerate but valid LP.
    debug_assert!(parsed.objectives.iter().all(|o| !o.name.is_empty()), "all objectives must have non-empty names");

    // Double the constraint count as a heuristic: one entry for the constraint
    // name itself, plus at least one new variable name per constraint on average.
    let estimated_names = parsed.objectives.len()
        + parsed.constraints.len() * 2
        + parsed.bounds.len()
        + parsed.generals.len()
        + parsed.integers.len()
        + parsed.binaries.len();
    let mut interner = NameInterner::with_capacity(estimated_names.max(16));

    let estimated_variables =
        parsed.bounds.len() + parsed.generals.len() + parsed.integers.len() + parsed.binaries.len() + parsed.constraints.len();
    let mut variables: IndexMap<NameId, Variable> = IndexMap::with_capacity(estimated_variables);
    let mut constraint_counter: u32 = 0;

    // Auto-generated names (`C<n>`, `SOS<n>`) must not collide with a name the
    // file declares explicitly, even one that appears later in the file. Only
    // needed when something is unnamed.
    let all_raw = || parsed.constraints.iter().chain(&parsed.lazy_constraints).chain(&parsed.user_cuts).chain(&parsed.sos);
    let reserved: FxHashSet<&str> = if all_raw().any(|c| c.name() == "__c__") {
        all_raw().filter_map(|c| (c.name() != "__c__").then_some(c.name())).collect()
    } else {
        FxHashSet::default()
    };

    let objectives = intern_objectives(&mut interner, &parsed.objectives, &mut variables)?;
    let mut constraints = IndexMap::with_capacity(parsed.constraints.len() + parsed.lazy_constraints.len() + parsed.user_cuts.len());
    let mut constraint_classes = IndexMap::new();
    for (raw, class) in [
        (&parsed.constraints, ConstraintClass::Normal),
        (&parsed.lazy_constraints, ConstraintClass::Lazy),
        (&parsed.user_cuts, ConstraintClass::UserCut),
    ] {
        let mut names = NameAllocation { counter: &mut constraint_counter, reserved: &reserved };
        for id in intern_constraints(&mut interner, raw, &mut variables, &mut constraints, &mut names)? {
            if class.is_normal() {
                // A later ordinary definition replaces a lazy one of the same name.
                constraint_classes.shift_remove(&id);
            } else {
                constraint_classes.insert(id, class);
            }
        }
    }

    process_bounds(&mut interner, &parsed.bounds, &mut variables);
    process_variable_types(&mut interner, &parsed, &mut variables);
    let mut parse_warnings = std::mem::take(&mut parsed.warnings);
    intern_sos_constraints(
        &mut interner,
        &parsed.sos,
        &mut variables,
        &mut constraints,
        &mut constraint_counter,
        &reserved,
        &mut parse_warnings,
    )?;

    debug_assert!(constraint_classes.keys().all(|id| constraints.contains_key(id)), "every classed constraint must exist");
    Ok(LpProblem {
        name: problem_name,
        sense: parsed.sense,
        objectives,
        constraints,
        variables,
        constraint_classes,
        interner,
        parse_warnings,
    })
}

impl TryFrom<&str> for LpProblem {
    type Error = LpParseError;

    fn try_from(input: &str) -> Result<Self, Self::Error> {
        // The lexer skips a byte order mark itself, so offsets stay relative to `input`.
        let problem_name = extract_problem_name(strip_byte_order_mark(input));

        let lexer = Lexer::new(input);
        let parser = LpProblemParser::new();
        let parsed = parser.parse(lexer).map_err(|e| LpParseError::from(e).with_source(input))?;

        from_parse_result(parsed, problem_name).map_err(|e| e.with_source(input))
    }
}

impl core::str::FromStr for LpProblem {
    type Err = LpParseError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::try_from(input)
    }
}

/// Intern raw objectives, assigning auto-names to unnamed ones.
fn intern_objectives(
    interner: &mut NameInterner,
    raw_objectives: &[RawObjective<'_>],
    variables: &mut IndexMap<NameId, Variable>,
) -> LpResult<IndexMap<NameId, Objective>> {
    let mut objectives = IndexMap::with_capacity(raw_objectives.len());
    let mut obj_counter: u32 = 0;
    let mut name_buf = String::with_capacity(16);
    // `OBJ<n>` must skip names declared explicitly anywhere in the section.
    let reserved: FxHashSet<&str> = raw_objectives.iter().map(|o| o.name.as_ref()).filter(|n| *n != "__obj__").collect();

    for raw_obj in raw_objectives {
        let mut obj = intern_objective(interner, raw_obj)?;

        if raw_obj.name == "__obj__" {
            loop {
                obj_counter += 1;
                name_buf.clear();
                write!(name_buf, "OBJ{obj_counter}").expect("writing to String cannot fail");
                if !reserved.contains(name_buf.as_str()) {
                    break;
                }
            }
            obj.name = interner.intern(&name_buf);
            debug_assert!(!objectives.contains_key(&obj.name), "auto-generated objective name must be unused");
        }

        register_variables_from_coefficients(variables, &obj.coefficients, None);
        for term in &obj.quadratic {
            variables.entry(term.var1).or_insert_with(|| Variable::new(term.var1));
            variables.entry(term.var2).or_insert_with(|| Variable::new(term.var2));
        }
        let name = obj.name;
        if objectives.contains_key(&name) {
            return Err(LpParseError::parse_error(
                raw_obj.byte_offset.unwrap_or(0),
                format!("duplicate objective name '{}'", interner.resolve(name)),
            ));
        }
        objectives.insert(name, obj);
    }

    Ok(objectives)
}

/// State for generating constraint names: the running `C<n>` counter and
/// the names the file declares explicitly.
struct NameAllocation<'a, 'r> {
    counter: &'a mut u32,
    reserved: &'a FxHashSet<&'r str>,
}

/// Intern raw constraints into `constraints`, assigning auto-names to unnamed
/// ones. Returns the final name of each constraint, in order.
fn intern_constraints(
    interner: &mut NameInterner,
    raw_constraints: &[RawConstraint<'_>],
    variables: &mut IndexMap<NameId, Variable>,
    constraints: &mut IndexMap<NameId, Constraint>,
    names: &mut NameAllocation<'_, '_>,
) -> LpResult<Vec<NameId>> {
    let mut name_buf = String::with_capacity(16);
    let mut ids = Vec::with_capacity(raw_constraints.len());

    for raw_con in raw_constraints {
        let mut con = intern_constraint(interner, raw_con)?;
        let final_id = assign_constraint_name(interner, constraints, names.reserved, &mut con, names.counter, "C", &mut name_buf);
        register_constraint_variables(variables, &con);
        if constraints.contains_key(&final_id) {
            return Err(LpParseError::parse_error(
                raw_con.byte_offset().unwrap_or(0),
                format!("duplicate constraint name '{}'", interner.resolve(final_id)),
            ));
        }
        constraints.insert(final_id, con);
        ids.push(final_id);
    }

    Ok(ids)
}

/// Map a bound value of magnitude `>= 1e30` to the matching infinity (the
/// CPLEX convention for "unbounded" in both LP and MPS files).
fn saturate_infinite_bound(value: f64) -> f64 {
    if value >= INFINITE_BOUND_THRESHOLD {
        f64::INFINITY
    } else if value <= -INFINITE_BOUND_THRESHOLD {
        f64::NEG_INFINITY
    } else {
        value
    }
}

/// Process bounds declarations into the variables map.
///
/// Bound-shaped declarations update [`VariableBounds`](crate::model::VariableBounds); kind-shaped declarations
/// (Binary/Integer/…) update [`VariableKind`] without clobbering bounds.
fn process_bounds(interner: &mut NameInterner, bounds: &[(&str, VariableType)], variables: &mut IndexMap<NameId, Variable>) {
    for &(var_name, ref decl) in bounds {
        let var_id = interner.intern(var_name);
        let is_bound_decl = matches!(
            decl,
            VariableType::Free | VariableType::LowerBound(_) | VariableType::UpperBound(_) | VariableType::DoubleBound(_, _)
        );
        let (kind, mut bounds_decl) = decl.clone().into_kind_and_bounds();
        bounds_decl.lower = bounds_decl.lower.map(saturate_infinite_bound);
        bounds_decl.upper = bounds_decl.upper.map(saturate_infinite_bound);
        match variables.entry(var_id) {
            Entry::Occupied(mut entry) => {
                let var = entry.get_mut();
                // Apply the kind for kind-only declarations (e.g. BV → Binary); for
                // bound-shaped declarations only override a still-default kind.
                if !is_bound_decl || kind != VariableKind::Continuous {
                    var.set_kind(kind);
                }
                var.set_bounds(var.bounds.merge(bounds_decl));
            }
            Entry::Vacant(entry) => {
                entry.insert(Variable::new(var_id).with_kind(kind).with_bounds(bounds_decl));
            }
        }
    }
}

/// Apply generals, integers, binaries, and semi-continuous type declarations.
fn process_variable_types(interner: &mut NameInterner, parsed: &ParseResult<'_>, variables: &mut IndexMap<NameId, Variable>) {
    apply_variable_kind(interner, variables, &parsed.generals, VariableKind::General);
    apply_variable_kind(interner, variables, &parsed.integers, VariableKind::Integer);
    apply_variable_kind(interner, variables, &parsed.binaries, VariableKind::Binary);
    apply_variable_kind(interner, variables, &parsed.semi_continuous, VariableKind::SemiContinuous);
}

/// Intern SOS constraints and add them to the constraints map.
fn intern_sos_constraints(
    interner: &mut NameInterner,
    raw_sos: &[RawConstraint<'_>],
    variables: &mut IndexMap<NameId, Variable>,
    constraints: &mut IndexMap<NameId, Constraint>,
    constraint_counter: &mut u32,
    reserved: &FxHashSet<&str>,
    warnings: &mut Vec<String>,
) -> LpResult<()> {
    let mut name_buf = String::with_capacity(16);
    for raw_sos_con in raw_sos {
        if matches!(raw_sos_con, RawConstraint::Standard { .. }) {
            continue;
        }
        let mut sos = intern_constraint(interner, raw_sos_con)?;
        let mut final_id = assign_constraint_name(interner, constraints, reserved, &mut sos, constraint_counter, "SOS", &mut name_buf);
        if constraints.contains_key(&final_id) {
            // An SOS entry sharing a name with an existing constraint would
            // delete that constraint outright; rename the SOS entry instead.
            warnings
                .push(format!("SOS constraint name '{}' is already in use: the SOS entry has been renamed", interner.resolve(final_id)));
            final_id = generate_constraint_name(interner, constraints, reserved, constraint_counter, "SOS", &mut name_buf);
            set_constraint_name(&mut sos, final_id);
        }
        register_constraint_variables(variables, &sos);
        debug_assert!(!constraints.contains_key(&final_id), "SOS constraint name must be free before insertion");
        constraints.insert(final_id, sos);
    }
    Ok(())
}

/// Assign a name to a constraint, generating one if unnamed.
/// Returns the final [`NameId`].
#[inline]
fn assign_constraint_name(
    interner: &mut NameInterner,
    existing: &IndexMap<NameId, Constraint>,
    reserved: &FxHashSet<&str>,
    constraint: &mut Constraint,
    counter: &mut u32,
    prefix: &str,
    name_buf: &mut String,
) -> NameId {
    let current_name = interner.resolve(constraint.name());
    let is_unnamed = current_name == "__c__" || current_name.is_empty();

    let final_id =
        if is_unnamed { generate_constraint_name(interner, existing, reserved, counter, prefix, name_buf) } else { constraint.name() };

    set_constraint_name(constraint, final_id);

    final_id
}

/// Generate `{prefix}{n}` for the first `n` that no existing constraint claims
/// and no explicit name in the file reserves, so an auto-generated name can
/// never displace one already in the map or be displaced by a later one.
fn generate_constraint_name(
    interner: &mut NameInterner,
    existing: &IndexMap<NameId, Constraint>,
    reserved: &FxHashSet<&str>,
    counter: &mut u32,
    prefix: &str,
    name_buf: &mut String,
) -> NameId {
    loop {
        *counter += 1;
        name_buf.clear();
        write!(name_buf, "{prefix}{}", *counter).expect("writing to String cannot fail");
        if reserved.contains(name_buf.as_str()) {
            continue;
        }
        let candidate = interner.intern(name_buf);
        if !existing.contains_key(&candidate) {
            return candidate;
        }
    }
}

/// Overwrite a constraint's name, whichever variant it is.
const fn set_constraint_name(constraint: &mut Constraint, name_id: NameId) {
    *constraint.name_mut() = name_id;
}

/// Register variables referenced by a constraint into the variables map.
#[inline]
fn register_constraint_variables(variables: &mut IndexMap<NameId, Variable>, constraint: &Constraint) {
    match constraint {
        Constraint::Standard { coefficients, .. } => {
            register_variables_from_coefficients(variables, coefficients, None);
        }
        Constraint::SOS { weights, .. } => {
            register_variables_from_coefficients(variables, weights, Some(&VariableType::SOS));
        }
        Constraint::Indicator { .. } | Constraint::Quadratic { .. } | Constraint::General { .. } => {
            constraint.for_each_variable(|id| {
                variables.entry(id).or_insert_with(|| Variable::new(id));
            });
        }
    }
}

#[cfg(test)]
mod test {
    use crate::model::{
        Coefficient, ComparisonOp, Constraint, Objective, SOSType, Sense, Variable, VariableBounds, VariableKind, VariableType,
    };
    use crate::problem::LpProblem;

    const COMPLETE_INPUT: &str = "\\ This file has been generated by Author
\\ ENCODING=ISO-8859-1
\\Problem name: diet
Minimize
 obj1: -0.5 x - 2y - 8z
 obj2: y + x + z
 obj3: 10z - 2.5x
       + y
subject to:
c1:  3 x1 + x2 + 2 x3 = 30
c2:  2 x1 + x2 + 3 x3 + x4 >= 15
c3:  2 x2 + 3 x4 <= 25
bounds
x1 free
x2 >= 1
100 <= x2dfsdf <= -1
Integers
X31
X32
Generals
Route_A_1
Route_A_2
Route_A_3
Binary
V8
Semi-Continuous
 y
SOS
csos1: S1:: V1:1 V3:2 V5:3
csos2: S2:: V2:2 V4:1 V5:2.5
End";

    const SMALL_INPUT: &str = "\\ This file has been generated by Author
\\ ENCODING=ISO-8859-1
\\Problem name: diet
Minimize
 obj1: -0.5 x - 2y - 8z
 obj2: y + x + z
 obj3: 10z - 2.5x
       + y
subject to:
c1:  3 x1 + x2 + 2 x3 = 30
c2:  2 x1 + x2 + 3 x3 + x4 >= 15
c3:  2 x2 + 3 x4 <= 25
bounds
x1 free
x2 >= 1
100 <= x2dfsdf <= -1
End";

    #[test]
    fn test_parse_inputs() {
        let problem = LpProblem::try_from(SMALL_INPUT).unwrap();
        assert_eq!(problem.objectives.len(), 3);
        assert_eq!(problem.constraints.len(), 3);

        let problem = LpProblem::try_from(COMPLETE_INPUT).unwrap();
        assert_eq!(problem.objectives.len(), 3);
        assert_eq!(problem.constraints.len(), 5);
    }

    #[test]
    fn test_problem_lifecycle() {
        let problem = LpProblem::new();
        assert_eq!(problem.name(), None);
        assert_eq!(problem.sense, Sense::Minimize);
        assert_eq!((problem.objective_count(), problem.constraint_count(), problem.variable_count()), (0, 0, 0));

        let problem = LpProblem::new().with_problem_name("test").with_sense(Sense::Maximize);
        assert_eq!(problem.name(), Some("test"));
        assert_eq!(problem.sense, Sense::Maximize);

        let display = format!("{problem}");
        assert!(display.contains("Problem name: test") && display.contains("Sense: Maximize"));
    }

    #[test]
    fn test_add_and_replace_elements() {
        let mut problem = LpProblem::new();
        let x1 = problem.intern("x1");
        let x2 = problem.intern("x2");
        let x3 = problem.intern("x3");
        let s1 = problem.intern("s1");

        // Add variable
        problem.add_variable(Variable::new(x1).with_var_type(VariableType::Binary));
        assert_eq!(problem.variable_count(), 1);

        // Replace variable
        problem.add_variable(Variable::new(x1).with_var_type(VariableType::Integer));
        assert_eq!(problem.variable_count(), 1);
        assert_eq!(problem.variables[&x1].kind, VariableKind::Integer);

        // Add constraint (auto-creates variables)
        let c1 = problem.intern("c1");
        problem.add_constraint(Constraint::Standard {
            name: c1,
            coefficients: vec![Coefficient { name: x1, value: 1.0 }, Coefficient { name: x2, value: 2.0 }],
            operator: ComparisonOp::LTE,
            rhs: 5.0,
            byte_offset: None,
        });
        assert_eq!(problem.constraint_count(), 1);
        assert_eq!(problem.variable_count(), 2);

        // Add objective
        let obj1 = problem.intern("obj1");
        problem.add_objective(Objective {
            name: obj1,
            coefficients: vec![Coefficient { name: x3, value: 1.0 }],
            constant: 0.0,
            quadratic: Vec::new(),
            attributes: crate::model::ObjectiveAttributes::default(),
            byte_offset: None,
        });
        assert_eq!(problem.objective_count(), 1);
        assert_eq!(problem.variable_count(), 3);

        // SOS constraint creates SOS-typed variables
        let sos1 = problem.intern("sos1");
        problem.add_constraint(Constraint::SOS {
            name: sos1,
            sos_type: SOSType::S1,
            weights: vec![Coefficient { name: s1, value: 1.0 }],
            byte_offset: None,
        });
        assert_eq!(problem.variables[&s1].kind, VariableKind::Sos);
    }

    #[test]
    fn test_parsing_variations() {
        let p = LpProblem::parse("minimize\nx1\nsubject to\nx1 <= 1\nend").unwrap();
        assert_eq!(p.sense, Sense::Minimize);
        assert_eq!((p.objective_count(), p.constraint_count()), (1, 1));

        let p = LpProblem::parse("maximize\n2x1 + 3x2\nsubject to\nx1 + x2 <= 10\nend").unwrap();
        assert_eq!(p.sense, Sense::Maximize);

        let p = LpProblem::parse("minimize\nobj1: x1\nobj2: x2\nsubject to\nc1: x1 <= 10\nc2: x1 >= 0\nend").unwrap();
        assert_eq!((p.objective_count(), p.constraint_count()), (2, 2));

        // Variable types
        let input = "minimize\nx1\nsubject to\nx1 <= 1\nintegers\nx1\nend";
        let p = LpProblem::parse(input).unwrap();
        let x1 = p.name_id("x1").unwrap();
        assert_eq!(p.variables[&x1].kind, VariableKind::Integer);

        let input = "minimize\nx1\nsubject to\nx1 <= 1\nbinaries\nx1\nend";
        let p = LpProblem::parse(input).unwrap();
        let x1 = p.name_id("x1").unwrap();
        assert_eq!(p.variables[&x1].kind, VariableKind::Binary);

        let input = "minimize\nx1\nsubject to\nx1 <= 1\ngenerals\nx1\nend";
        let p = LpProblem::parse(input).unwrap();
        let x1 = p.name_id("x1").unwrap();
        assert_eq!(p.variables[&x1].kind, VariableKind::General);

        let input = "minimize\nx1\nsubject to\nx1 <= 1\nsemi-continuous\nx1\nend";
        let p = LpProblem::parse(input).unwrap();
        let x1 = p.name_id("x1").unwrap();
        assert_eq!(p.variables[&x1].kind, VariableKind::SemiContinuous);

        // Bounds
        let p = LpProblem::parse("minimize\nx1 + x2\nsubject to\nx1 <= 10\nbounds\nx1 >= 0\nx2 <= 5\nend").unwrap();
        let x1 = p.name_id("x1").unwrap();
        let x2 = p.name_id("x2").unwrap();
        assert_eq!(p.variables[&x1].bounds, VariableBounds::lower(0.0));
        assert_eq!(p.variables[&x2].bounds, VariableBounds::upper(5.0));

        // Empty constraints section is valid
        assert!(LpProblem::parse("minimize\nx1\nsubject to\nend").is_ok());
    }

    #[test]
    fn test_gt_glued_to_variable_is_comparison() {
        let p = LpProblem::parse("minimize\nx + y\nsubject to\nc: x + y>=3\nend").unwrap();
        assert!(p.name_id("y>").is_none());
        let Constraint::Standard { operator, rhs, .. } = &p.constraints[&p.name_id("c").unwrap()] else { panic!("expected standard") };
        assert_eq!((*operator, *rhs), (ComparisonOp::GTE, 3.0));
    }

    // Parsed coefficients round-trip bit-exactly from source text.
    #[allow(clippy::float_cmp)]
    #[test]
    fn test_duplicate_variable_terms_sum() {
        // Repeated terms for the same variable sum, matching solver LP readers.
        let p = LpProblem::parse("minimize\nobj: x1 + x1\nsubject to\nc1: 2 x1 + 3 x1 - x1 <= 8\nend").unwrap();
        let obj = p.objectives.values().next().unwrap();
        assert_eq!(obj.coefficients.len(), 1);
        assert_eq!(obj.coefficients[0].value, 2.0);
        let Constraint::Standard { coefficients, .. } = p.constraints.values().next().unwrap() else {
            panic!("expected standard constraint");
        };
        assert_eq!(coefficients.len(), 1);
        assert_eq!(coefficients[0].value, 4.0);
    }

    #[test]
    fn test_duplicate_names_are_errors() {
        let err = LpProblem::parse("minimize\nx1\nsubject to\nc1: x1 <= 1\nc1: x1 >= 2\nend").unwrap_err();
        assert!(err.to_string().contains("duplicate constraint name 'c1'"), "{err}");

        let err = LpProblem::parse("minimize\nobj: x1\nobj: 3 x2\nsubject to\nc1: x1 <= 1\nend").unwrap_err();
        assert!(err.to_string().contains("duplicate objective name 'obj'"), "{err}");
    }

    #[test]
    fn test_keyword_as_constraint_label() {
        // A keyword followed by `:` is a label, not a section header.
        let p = LpProblem::parse("minimize\nx1\nsubject to\nend: x1 <= 1\nend").unwrap();
        assert!(p.constraints.contains_key(&p.name_id("end").unwrap()));
    }

    #[test]
    fn test_keywords_as_variable_and_sos_names() {
        let input =
            "minimize\nobj: min + s1 + S2 + bin\nsubject to\nc1: gen + free + st >= 1\nbounds\nfree free\nsos\ns1: S1:: s1:1 S2:2\nend";
        let p = LpProblem::parse(input).unwrap();
        for name in ["min", "s1", "S2", "bin", "gen", "free", "st"] {
            assert!(p.name_id(name).is_some_and(|id| p.variables.contains_key(&id)), "variable {name} missing");
        }
        let free = &p.variables[&p.name_id("free").unwrap()];
        assert_eq!(free.bounds, VariableBounds::free());
        let Constraint::SOS { sos_type, weights, .. } = &p.constraints[&p.name_id("s1").unwrap()] else { panic!("expected SOS") };
        assert_eq!((*sos_type, weights.len()), (SOSType::S1, 2));
    }

    #[test]
    fn test_separate_bound_lines_merge_into_double_bound() {
        // `x >= lb` followed by `x <= ub` must merge, not overwrite.
        let p = LpProblem::parse("minimize\nx1\nsubject to\nc1: x1 <= 10\nbounds\nx1 >= 2\nx1 <= 8\nend").unwrap();
        let x1 = p.name_id("x1").unwrap();
        assert_eq!(p.variables[&x1].bounds, VariableBounds::range(2.0, 8.0));

        // Reverse declaration order merges too.
        let p = LpProblem::parse("minimize\nx1\nsubject to\nc1: x1 <= 10\nbounds\nx1 <= 8\nx1 >= 2\nend").unwrap();
        let x1 = p.name_id("x1").unwrap();
        assert_eq!(p.variables[&x1].bounds, VariableBounds::range(2.0, 8.0));

        // Same-side redeclaration keeps last-wins semantics.
        let p = LpProblem::parse("minimize\nx1\nsubject to\nc1: x1 <= 10\nbounds\nx1 >= 2\nx1 >= 3\nend").unwrap();
        let x1 = p.name_id("x1").unwrap();
        assert_eq!(p.variables[&x1].bounds, VariableBounds::lower(3.0));
    }

    #[test]
    fn test_single_sided_bound_keeps_the_other_side() {
        // A later one-sided bound refines that side only; the opposite side of
        // an existing double bound must survive. Dropping it silently relaxes
        // the model and can turn a bounded problem unbounded.
        let p = LpProblem::parse("minimize\nobj: x\nsubject to\nc1: x <= 10\nbounds\n0 <= x <= 5\nx >= 2\nend").unwrap();
        let x = p.name_id("x").unwrap();
        assert_eq!(p.variables[&x].bounds, VariableBounds::range(2.0, 5.0), "later lower bound must not discard the upper bound");

        // Same in the other direction.
        let p = LpProblem::parse("minimize\nobj: x\nsubject to\nc1: x <= 10\nbounds\n0 <= x <= 5\nx <= 3\nend").unwrap();
        let x = p.name_id("x").unwrap();
        assert_eq!(p.variables[&x].bounds, VariableBounds::range(0.0, 3.0), "later upper bound must not discard the lower bound");
    }

    #[test]
    fn test_ranged_constraint_generated_name_avoids_user_name() {
        // `c1: 2 <= x <= 10` expands to `c1` plus a generated upper half. When
        // the user already owns `c1_rng`, the generated half must move aside
        // rather than be overwritten and lose `x <= 10`.
        let p = LpProblem::parse("minimize\nobj: x\nsubject to\nc1: 2 <= x <= 10\nc1_rng: x >= 99\nend").unwrap();
        assert_eq!(p.constraint_count(), 3, "range halves and the user constraint must all survive: {:?}", p.constraints);

        let user = p.name_id("c1_rng").expect("user constraint c1_rng must exist");
        let Constraint::Standard { operator, rhs, .. } = &p.constraints[&user] else { panic!("expected standard constraint") };
        assert_eq!((*operator, *rhs), (ComparisonOp::GTE, 99.0), "user constraint c1_rng must keep its own body");

        let upper = p
            .constraints
            .values()
            .filter_map(|c| match c {
                Constraint::Standard { operator: ComparisonOp::LTE, rhs, .. } => Some(*rhs),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(upper, vec![10.0], "the range's upper half x <= 10 must survive");
    }

    #[test]
    fn test_sos_does_not_silently_replace_standard_constraint() {
        // An SOS entry sharing a name with a standard constraint must not
        // delete it without trace.
        let p = LpProblem::parse("minimize\nobj: x + y\nsubject to\nc1: x + y <= 10\nsos\nc1: S1:: x:1 y:2\nend").unwrap();
        assert_eq!(p.constraint_count(), 2, "the standard constraint must survive the SOS name clash: {:?}", p.constraints);
        assert!(p.constraints.values().any(|c| matches!(c, Constraint::Standard { .. })), "the standard constraint x + y <= 10 was lost");
        assert!(p.constraints.values().any(|c| matches!(c, Constraint::SOS { .. })), "the SOS constraint was lost");
    }

    /// Weights with no set to belong to, and a set with no weights, used to
    /// vanish without a trace; both are errors now.
    #[test]
    fn test_sos_section_rejects_orphan_weights_and_empty_sets() {
        for sos in ["sos\nx:1 y:2", "sos\ns1: S1::", "sos\ns1: S1::\ns2: S2:: x:1 y:2", "sos\nx:1\ns1: S1:: y:2"] {
            let input = format!("minimize\nobj: x + y\nsubject to\nc1: x + y <= 10\n{sos}\nend");
            assert!(LpProblem::parse(&input).is_err(), "'{sos}' must be rejected");
        }
    }

    /// CPLEX allows an SOS set without a name (`S1:: x:1 y:2`); it is named
    /// `SOS<n>` like any other unnamed set.
    #[test]
    fn test_sos_unnamed_set_is_auto_named() {
        let p =
            LpProblem::parse("minimize\nobj: x + y + z\nsubject to\nc1: x + y <= 10\nsos\nS1:: x:1 y:2\ns2: S2:: y:1 z:2\nend").unwrap();
        let sos1 = p.name_id("SOS1").expect("the unnamed set must be named SOS1");
        let Constraint::SOS { sos_type, weights, .. } = &p.constraints[&sos1] else { panic!("SOS1 must be an SOS constraint") };
        assert_eq!((*sos_type, weights.len()), (SOSType::S1, 2));
        assert!(matches!(p.constraints[&p.name_id("s2").unwrap()], Constraint::SOS { sos_type: SOSType::S2, .. }));

        // A name other than S1/S2 before '::' is not a set type.
        assert!(LpProblem::parse("minimize\nobj: x\nsubject to\nc1: x <= 1\nsos\nS3:: x:1\nend").is_err());
    }

    /// Repeated terms merge in first-occurrence order on both sides of
    /// `LINEAR_MERGE_LIMIT` (short rows scan, long rows use a hash index).
    #[test]
    #[allow(clippy::float_cmp)]
    fn test_repeated_terms_merge_in_short_and_long_rows() {
        for width in [3, super::LINEAR_MERGE_LIMIT, super::LINEAR_MERGE_LIMIT + 1, 4 * super::LINEAR_MERGE_LIMIT] {
            // x0 .. x{width-2}, then x0 again: `width` terms, one repeat.
            let terms: Vec<String> =
                (0..width - 1).map(|i| format!("{} x{i}", i + 1)).chain(std::iter::once("10 x0".to_string())).collect();
            let input = format!("minimize\nobj: x0\nsubject to\nc: {} >= 1\nend", terms.join(" + "));
            let p = LpProblem::parse(&input).unwrap();
            let Constraint::Standard { coefficients, .. } = &p.constraints[&p.name_id("c").unwrap()] else { panic!("c must be standard") };
            let got: Vec<(&str, f64)> = coefficients.iter().map(|c| (p.resolve(c.name), c.value)).collect();
            let expected: Vec<(String, f64)> =
                (0..width - 1).map(|i| (format!("x{i}"), if i == 0 { 11.0 } else { f64::from(u32::try_from(i + 1).unwrap()) })).collect();
            assert_eq!(got.len(), expected.len(), "width {width}");
            for ((name, value), (want_name, want_value)) in got.iter().zip(&expected) {
                assert_eq!((*name, *value), (want_name.as_str(), *want_value), "width {width}");
            }
        }
    }

    /// Summing repeated terms (`x + x`) must not overflow into an infinite
    /// coefficient that no individual term had.
    #[test]
    fn test_merged_duplicate_terms_overflowing_is_an_error() {
        for input in [
            "minimize\nobj: x\nsubject to\nc: 1e308 x + 1e308 x >= 1\nend",
            "minimize\nobj: 1e308 x + 1e308 x\nsubject to\nc: x >= 1\nend",
            // Halved by `/ 2`, so three terms are needed to overflow.
            "minimize\nobj: [ 1.7e308 x * y + 1.7e308 y * x + 1.7e308 x * y ] / 2\nsubject to\nc: x >= 1\nend",
            "minimize\nobj: x\nsubject to\nc: [ 1e308 x ^ 2 + 1e308 x ^ 2 ] >= 1\nend",
        ] {
            let error = LpProblem::parse(input).expect_err("an overflowing merged coefficient must be rejected");
            assert!(error.to_string().contains("overflow"), "unexpected error for {input:?}: {error}");
        }
        // Large but finite sums are fine.
        LpProblem::parse("minimize\nobj: x\nsubject to\nc: 1e307 x + 1e307 x >= 1\nend").unwrap();
    }

    /// Files saved by some Windows editors start with a UTF-8 byte order mark.
    #[test]
    fn test_leading_byte_order_mark_is_ignored() {
        let source = "\u{FEFF}\\Problem name: bom\nMinimize\n obj: x\nSubject To\n c1: x >= 1\nEnd";
        let lp = LpProblem::parse(source).unwrap();
        assert_eq!((lp.name(), lp.constraint_count()), (Some("bom"), 1));
        // Offsets stay relative to the raw input, byte order mark included.
        let offset = lp.constraints.values().next().and_then(Constraint::byte_offset);
        assert_eq!(offset, source.find("c1"));

        let mps = "\u{FEFF}NAME          bom\nROWS\n N  COST\n L  LIM1\nCOLUMNS\n    X         COST      1.0   LIM1      1.0\nRHS\n    RHS       LIM1      4.0\nENDATA\n";
        let mps = LpProblem::parse_mps(mps).unwrap();
        assert_eq!((mps.name(), mps.constraint_count()), (Some("bom"), 1));
    }

    #[test]
    fn test_parse_errors() {
        let invalid = [
            "",
            "   \n\t  ",
            "invalid_sense\nx1\nsubject to\nend",
            "minimize\nend",
            "minimize\nx1\nsubject",
            "minimize\nx1 x2\nsubject to\nend",
            "minimize\nx1\nsubject to\nx1 <= x2\nend",
            "minimize\nx1\nsubject to\nx1 2 <= 1\nend",
        ];
        for input in invalid {
            assert!(LpProblem::parse(input).is_err(), "Should fail: {input}");
        }

        // An empty objective is valid per the CPLEX spec.
        let p = LpProblem::parse("minimize\nsubject to\nx1 <= 1\nend").unwrap();
        assert_eq!((p.objective_count(), p.constraint_count()), (0, 1));
    }

    #[test]
    fn test_case_insensitivity() {
        for (min, st, end) in [("MINIMIZE", "SUBJECT TO", "END"), ("Minimize", "Subject To", "End"), ("MiNiMiZe", "SuBjEcT tO", "EnD")] {
            assert!(LpProblem::parse(&format!("{min}\nx1\n{st}\nx1 <= 1\n{end}")).is_ok());
        }
    }

    #[test]
    fn test_whitespace_handling() {
        assert!(LpProblem::parse("minimize\n\tx1\t+\t x2 \nsubject to\n\t x1\t+ x2\t<=\t10\nend").is_ok());
        assert!(LpProblem::parse("\n\n\nminimize\n\n\nx1\n\n\nsubject to\n\n\nx1 <= 1\n\n\nend\n\n\n").is_ok());
        assert!(LpProblem::parse("minimize\r\nx1\r\nsubject to\r\nx1 <= 1\r\nend\r\n").is_ok());
    }

    #[test]
    fn test_scientific_notation() {
        let inputs = [
            "minimize\n1e10x1\nsubject to\nx1 <= 1e10\nend",
            "minimize\n1E-10x1\nsubject to\nx1 <= 1E-10\nend",
            "minimize\n2.5e+3x1\nsubject to\nx1 <= 2.5e+3\nend",
            "minimize\n1.23456789e+100x1\nsubject to\nx1 <= 1.23456789e+100\nend",
        ];
        for input in inputs {
            assert_eq!(LpProblem::parse(input).unwrap().objective_count(), 1);
        }
    }

    #[test]
    fn test_special_values() {
        assert!(LpProblem::parse("minimize\nx1\nsubject to\nx1 >= -infinity\nend").is_ok());
        assert!(LpProblem::parse("minimize\n0x1 + 0x2\nsubject to\n0x1 + 0x2 = 0\nend").is_ok());
        let input = format!("minimize\n{}x1\nsubject to\nx1 <= {}\nend", f64::MAX, f64::MAX);
        assert!(LpProblem::parse(&input).is_ok());
    }

    #[test]
    fn test_name_patterns() {
        let mut problem = LpProblem::new();
        let names = ["x", "X1", "var_123", "x.1.2", "_var", "VAR123ABC"];
        for name in names {
            let id = problem.intern(name);
            problem.add_variable(Variable::new(id));
        }
        assert_eq!(problem.variable_count(), names.len());
    }

    #[test]
    fn test_large_problem() {
        let mut problem = LpProblem::new();
        for i in 0..100 {
            let var_name = format!("x{i}");
            let con_name = format!("c{i}");
            let var_id = problem.intern(&var_name);
            let con_id = problem.intern(&con_name);
            problem.add_variable(Variable::new(var_id));
            problem.add_constraint(Constraint::Standard {
                name: con_id,
                coefficients: vec![Coefficient { name: var_id, value: 1.0 }],
                operator: ComparisonOp::LTE,
                rhs: 10.0,
                byte_offset: None,
            });
        }
        assert_eq!(problem.variable_count(), 100);
        assert_eq!(problem.constraint_count(), 100);
    }

    #[test]
    fn test_fixed_bounds_forms() {
        // `x1 = 5` fixes the variable at 5 via a degenerate double bound.
        let p = LpProblem::parse("minimize\nx1\nsubject to\nc1: x1 <= 10\nbounds\nx1 = 5\nend").unwrap();
        let x1 = p.name_id("x1").unwrap();
        assert_eq!(p.variables[&x1].bounds, VariableBounds::range(5.0, 5.0));

        // The reversed `5 = x1` form is accepted too.
        let p = LpProblem::parse("minimize\nx1\nsubject to\nc1: x1 <= 10\nbounds\n5 = x1\nend").unwrap();
        let x1 = p.name_id("x1").unwrap();
        assert_eq!(p.variables[&x1].bounds, VariableBounds::range(5.0, 5.0));
    }

    #[test]
    fn test_reversed_upper_bound() {
        // `5 >= x1` reads as an upper bound of 5 on x1.
        let p = LpProblem::parse("minimize\nx1\nsubject to\nc1: x1 <= 10\nbounds\n5 >= x1\nend").unwrap();
        let x1 = p.name_id("x1").unwrap();
        assert_eq!(p.variables[&x1].bounds, VariableBounds::upper(5.0));
    }

    // Parsed values round-trip bit-exactly from source text.
    #[allow(clippy::float_cmp)]
    #[test]
    fn test_objective_constant() {
        // Trailing constant term (CPLEX: the objective may include a constant).
        let p = LpProblem::parse("minimize\nobj: x + 2 y + 10\nsubject to\nc1: x >= 1\nend").unwrap();
        let obj = p.objectives.values().next().unwrap();
        assert_eq!(obj.constant, 10.0);
        assert_eq!(obj.coefficients.len(), 2);

        // A trailing constant followed by another named objective binds as a
        // constant, not as a coefficient of the next objective's name.
        let p = LpProblem::parse("minimize\nobj1: x + 5\nobj2: y\nsubject to\nc1: x >= 1\nend").unwrap();
        let objs: Vec<_> = p.objectives.values().collect();
        assert_eq!(objs.len(), 2);
        assert_eq!(objs[0].constant, 5.0);
        assert_eq!(objs[0].coefficients.len(), 1);
        assert_eq!(objs[1].constant, 0.0);
        assert_eq!(objs[1].coefficients.len(), 1);
    }

    #[test]
    fn test_empty_objective() {
        // CPLEX permits an empty objective function, named or not.
        let p = LpProblem::parse("minimize\nsubject to\nc1: x + y >= 1\nend").unwrap();
        assert_eq!(p.objective_count(), 0);
        let p = LpProblem::parse("minimize\nobj:\nsubject to\nc1: x + y >= 1\nend").unwrap();
        assert_eq!(p.objective_count(), 1);
        assert!(
            p.objectives.values().next().unwrap().coefficients.is_empty(),
            "expected empty, got {:?}",
            p.objectives.values().next().unwrap().coefficients
        );
    }

    // Parsed values round-trip bit-exactly from source text.
    #[allow(clippy::float_cmp)]
    #[test]
    fn test_constraint_lhs_constant_folds_into_rhs() {
        let p = LpProblem::parse("minimize\nobj: x\nsubject to\nc1: x + 2 <= 10\nend").unwrap();
        let c1 = p.name_id("c1").unwrap();
        let Constraint::Standard { rhs, .. } = &p.constraints[&c1] else { panic!("expected standard constraint") };
        assert_eq!(*rhs, 8.0);
    }

    #[test]
    fn test_eq_prefixed_operators() {
        // CPLEX accepts `=<` and `=>` as synonyms of `<=` and `>=`.
        let p = LpProblem::parse("minimize\nobj: x\nsubject to\nc1: x =< 10\nc2: x => 1\nend").unwrap();
        let c1 = p.name_id("c1").unwrap();
        let c2 = p.name_id("c2").unwrap();
        let Constraint::Standard { operator, .. } = &p.constraints[&c1] else { panic!("expected standard constraint") };
        assert_eq!(*operator, ComparisonOp::LTE);
        let Constraint::Standard { operator, .. } = &p.constraints[&c2] else { panic!("expected standard constraint") };
        assert_eq!(*operator, ComparisonOp::GTE);
    }

    // Parsed values round-trip bit-exactly from source text.
    #[allow(clippy::float_cmp)]
    #[test]
    fn test_ranged_and_flipped_constraints() {
        // `lo <= expr <= hi` expands into two constraints, like MPS RANGES.
        let p = LpProblem::parse("minimize\nobj: x + y\nsubject to\nc1: -2 <= x + y <= 10\nend").unwrap();
        assert_eq!(p.constraint_count(), 2);
        let lower = p.name_id("c1").unwrap();
        let upper = p.name_id("c1_rng").unwrap();
        let Constraint::Standard { operator, rhs, .. } = &p.constraints[&lower] else { panic!("expected standard constraint") };
        assert_eq!((*operator, *rhs), (ComparisonOp::GTE, -2.0));
        let Constraint::Standard { operator, rhs, .. } = &p.constraints[&upper] else { panic!("expected standard constraint") };
        assert_eq!((*operator, *rhs), (ComparisonOp::LTE, 10.0));

        // Reversed range: `hi >= expr >= lo`.
        let p = LpProblem::parse("minimize\nobj: x\nsubject to\nc1: 10 >= x >= 2\nend").unwrap();
        assert_eq!(p.constraint_count(), 2);

        // Flipped single constraint: `10 >= x` normalises to `x <= 10`.
        let p = LpProblem::parse("minimize\nobj: x\nsubject to\nc1: 10 >= x\nend").unwrap();
        let c1 = p.name_id("c1").unwrap();
        let Constraint::Standard { operator, rhs, .. } = &p.constraints[&c1] else { panic!("expected standard constraint") };
        assert_eq!((*operator, *rhs), (ComparisonOp::LTE, 10.0));

        // A flipped/ranged entry must not swallow the following constraint.
        let p = LpProblem::parse("minimize\nobj: x\nsubject to\nc1: x <= 10\ny + z >= 3\nend").unwrap();
        assert_eq!(p.constraint_count(), 2);
    }

    /// A range needs both operators pointing the same way: `lo <= expr <= hi`
    /// or `hi >= expr >= lo`. Mixed directions and `=` have no range meaning.
    #[test]
    fn test_ranged_constraint_rejects_mixed_or_equality_operators() {
        for body in ["c1: 2 <= x >= 10", "c1: 10 >= x <= 2", "c1: 2 = x <= 5", "c1: 2 <= x = 5", "c1: 2 = x = 2", "c1: 2 < x > 1"] {
            let input = format!("minimize\nobj: x\nsubject to\n{body}\nend");
            assert!(LpProblem::parse(&input).is_err(), "'{body}' must be rejected");
        }
        // Strict and non-strict of the same direction may be mixed.
        for body in ["c1: 2 < x <= 10", "c1: 10 >= x > 2"] {
            let input = format!("minimize\nobj: x\nsubject to\n{body}\nend");
            assert_eq!(LpProblem::parse(&input).unwrap().constraint_count(), 2, "'{body}' must parse as a range");
        }
    }

    #[test]
    fn test_backslash_comment_inside_token_stream() {
        // Per CPLEX, `\` starts a comment anywhere on a line, even glued to a name.
        let p = LpProblem::parse("minimize\nobj: x\\y + z\nsubject to\nc1: x >= 1\nend").unwrap();
        assert!(p.name_id("x").is_some());
        assert!(p.name_id("x\\y").is_none());
    }

    // Parsed RHS values round-trip bit-exactly from source text.
    #[allow(clippy::float_cmp)]
    #[test]
    fn test_strict_comparison_operators() {
        let p = LpProblem::parse("minimize\nx1\nsubject to\nc1: x1 < 1\nc2: x1 > 1\nend").unwrap();
        let c1 = p.name_id("c1").unwrap();
        let c2 = p.name_id("c2").unwrap();
        let Constraint::Standard { operator, rhs, .. } = &p.constraints[&c1] else {
            panic!("expected standard constraint");
        };
        assert_eq!(*operator, ComparisonOp::LT);
        assert_eq!(*rhs, 1.0);
        let Constraint::Standard { operator, .. } = &p.constraints[&c2] else {
            panic!("expected standard constraint");
        };
        assert_eq!(*operator, ComparisonOp::GT);
    }

    #[test]
    fn test_strict_and_reversed_bounds() {
        // Strict operators in single bounds are synonyms of `<=` / `>=`.
        let p = LpProblem::parse("minimize\nx1\nsubject to\nc1: x1 >= 0\nbounds\nx1 < 5\nend").unwrap();
        let x1 = p.name_id("x1").unwrap();
        assert_eq!(p.variables[&x1].bounds, VariableBounds::upper(5.0));

        let p = LpProblem::parse("minimize\nx1\nsubject to\nc1: x1 <= 9\nbounds\nx1 > 1\nend").unwrap();
        let x1 = p.name_id("x1").unwrap();
        assert_eq!(p.variables[&x1].bounds, VariableBounds::lower(1.0));

        // Reversed double bound: `10 >= x1 >= 0`.
        let p = LpProblem::parse("minimize\nx1\nsubject to\nc1: x1 >= 0\nbounds\n10 >= x1 >= 0\nend").unwrap();
        let x1 = p.name_id("x1").unwrap();
        assert_eq!(p.variables[&x1].bounds, VariableBounds::range(0.0, 10.0));
    }

    #[test]
    fn test_strict_double_bounds() {
        // All mixes of strict and non-strict operators collapse to a DoubleBound.
        for bound_line in ["0 < x1 < 5", "0 <= x1 < 5", "0 < x1 <= 5"] {
            let input = format!("minimize\nx1\nsubject to\nc1: x1 <= 10\nbounds\n{bound_line}\nend");
            let p = LpProblem::parse(&input).unwrap();
            let x1 = p.name_id("x1").unwrap();
            assert_eq!(p.variables[&x1].bounds, VariableBounds::range(0.0, 5.0), "failed for bound line: {bound_line}");
        }
    }

    #[test]
    fn test_double_colon_constraint_separator() {
        // `::` is accepted as a named-constraint separator, as some writers emit it.
        let p = LpProblem::parse("minimize\nx1\nsubject to\nc1:: x1 <= 1\nend").unwrap();
        assert_eq!(p.constraint_count(), 1);
        let c1 = p.name_id("c1").unwrap();
        assert!(matches!(&p.constraints[&c1], Constraint::Standard { operator: ComparisonOp::LTE, .. }));
    }

    #[test]
    fn test_missing_end_keyword() {
        // The trailing `End` keyword is optional.
        let p = LpProblem::parse("minimize\nx1\nsubject to\nc1: x1 <= 1").unwrap();
        assert_eq!((p.objective_count(), p.constraint_count()), (1, 1));
    }

    #[test]
    fn test_repeated_optional_sections_extend() {
        // Two `bounds` blocks both apply.
        let p = LpProblem::parse("minimize\nx1 + x2\nsubject to\nc1: x1 <= 10\nbounds\nx1 >= 1\nbounds\nx2 <= 5\nend").unwrap();
        let x1 = p.name_id("x1").unwrap();
        let x2 = p.name_id("x2").unwrap();
        assert_eq!(p.variables[&x1].bounds, VariableBounds::lower(1.0));
        assert_eq!(p.variables[&x2].bounds, VariableBounds::upper(5.0));

        // Interleaved binaries/generals/binaries blocks all accumulate.
        let p = LpProblem::parse("minimize\nx1\nsubject to\nc1: x1 <= 1\nbinaries\nb1\ngenerals\ng1\nbinaries\nb2\nend").unwrap();
        let b1 = p.name_id("b1").unwrap();
        let b2 = p.name_id("b2").unwrap();
        let g1 = p.name_id("g1").unwrap();
        assert_eq!(p.variables[&b1].kind, VariableKind::Binary);
        assert_eq!(p.variables[&b2].kind, VariableKind::Binary);
        assert_eq!(p.variables[&g1].kind, VariableKind::General);
    }

    #[test]
    fn test_section_aliases_full_parse() {
        // `max`, `st`, `bound`, `gen`, and `bin` are all accepted aliases.
        let p = LpProblem::parse("max\nx1\nst\nc1: x1 <= 1\nbound\nx1 <= 4\ngen\ng1\nbin\nb1\nend").unwrap();
        assert_eq!(p.sense, Sense::Maximize);
        let x1 = p.name_id("x1").unwrap();
        let g1 = p.name_id("g1").unwrap();
        let b1 = p.name_id("b1").unwrap();
        assert_eq!(p.variables[&x1].bounds, VariableBounds::upper(4.0));
        assert_eq!(p.variables[&g1].kind, VariableKind::General);
        assert_eq!(p.variables[&b1].kind, VariableKind::Binary);

        // `such that` is a multi-word alias for `subject to`.
        let p = LpProblem::parse("minimize\nx1\nsuch that\nc1: x1 <= 1\nend").unwrap();
        assert_eq!(p.constraint_count(), 1);
    }

    #[test]
    fn test_huge_bounds_are_infinite() {
        let p =
            LpProblem::parse("minimize\nx + y + z\nsubject to\nc: x + y + z >= 1\nbounds\nx <= 1e30\n-1e30 <= y <= 1e31\nz >= -2e30\nend")
                .unwrap();
        let var = |name: &str| p.variables[&p.name_id(name).unwrap()].bounds;
        assert_eq!(var("x"), VariableBounds::upper(f64::INFINITY));
        assert_eq!(var("y"), VariableBounds::free());
        assert_eq!(var("z"), VariableBounds::lower(f64::NEG_INFINITY));

        let mps = "NAME t\nROWS\n N  obj\nCOLUMNS\n    x  obj  1\n    y  obj  1\nBOUNDS\n UP BND  x  1e30\n LO BND  y  -1e30\n UP BND  y  9.99e29\nENDATA\n";
        let p = LpProblem::parse_mps(mps).unwrap();
        let var = |name: &str| p.variables[&p.name_id(name).unwrap()].bounds;
        assert_eq!(var("x").upper, Some(f64::INFINITY));
        assert_eq!(var("y"), VariableBounds::range(f64::NEG_INFINITY, 9.99e29));
    }

    #[test]
    fn test_semi_integer_declaration_is_detected() {
        assert!(super::is_semi_integer(VariableKind::General, VariableKind::SemiContinuous));
        assert!(super::is_semi_integer(VariableKind::Integer, VariableKind::SemiContinuous));
        assert!(super::is_semi_integer(VariableKind::SemiContinuous, VariableKind::General));
        assert!(!super::is_semi_integer(VariableKind::Binary, VariableKind::SemiContinuous));
        assert!(!super::is_semi_integer(VariableKind::Continuous, VariableKind::SemiContinuous));

        // The combination becomes semi-integer and the bounds survive.
        let p = LpProblem::parse("minimize\nx\nsubject to\nc: x >= 1\nbounds\nx <= 10\ngenerals\nx\nsemi-continuous\nx\nend").unwrap();
        let x = &p.variables[&p.name_id("x").unwrap()];
        assert_eq!(x.kind, VariableKind::SemiInteger);
        assert_eq!(x.bounds, VariableBounds::upper(10.0));

        // Section order does not matter, nor does `integers` versus `generals`.
        let p = LpProblem::parse("minimize\nx\nsubject to\nc: x >= 1\nsemi\nx\nintegers\nx\nend").unwrap();
        assert_eq!(p.variables[&p.name_id("x").unwrap()].kind, VariableKind::SemiInteger);

        // A binary stays binary: semi-continuity adds nothing to {0, 1}.
        let p = LpProblem::parse("minimize\nx\nsubject to\nc: x >= 1\nbinary\nx\nsemi\nx\nend").unwrap();
        assert_eq!(p.variables[&p.name_id("x").unwrap()].kind, VariableKind::Binary);
    }

    /// A variable listed as both integer and binary is binary: `{0, 1}` is
    /// the stronger statement, and keeping `General` would drop it.
    #[test]
    fn test_binary_wins_over_general_or_integer() {
        for section in ["generals", "integers"] {
            for input in [
                format!("minimize\nx\nsubject to\nc: x >= 1\n{section}\nx\nbinary\nx\nend"),
                format!("minimize\nx\nsubject to\nc: x >= 1\nbinary\nx\n{section}\nx\nend"),
                format!("minimize\nx\nsubject to\nc: x >= 1\n{section}\nx\nbinary\nx\nsemi\nx\nend"),
            ] {
                let p = LpProblem::parse(&input).unwrap();
                assert_eq!(p.variables[&p.name_id("x").unwrap()].kind, VariableKind::Binary, "{input:?}");
            }
        }
    }

    #[test]
    fn test_auto_generated_names_skip_later_explicit_names() {
        let p = LpProblem::parse("minimize\nx\nsubject to\nx >= 1\nC1: x <= 5\nend").unwrap();
        assert_eq!(p.constraint_count(), 2);
        assert!(p.constraints.contains_key(&p.name_id("C1").unwrap()));
        assert!(p.constraints.contains_key(&p.name_id("C2").unwrap()));

        let p = LpProblem::parse("minimize\nx\nOBJ1: y\nsubject to\nc: x + y >= 1\nend").unwrap();
        assert_eq!(p.objective_count(), 2);
        assert!(p.objectives.contains_key(&p.name_id("OBJ1").unwrap()));
        assert!(p.objectives.contains_key(&p.name_id("OBJ2").unwrap()));
    }

    #[test]
    fn test_auto_generated_names() {
        // An unnamed objective resolves to OBJ1; unnamed constraints to C1, C2, ...
        let p = LpProblem::parse("minimize\nx1\nsubject to\nx1 <= 1\nx1 >= 0\nend").unwrap();
        let obj1 = p.name_id("OBJ1").expect("auto-generated objective name missing");
        assert!(p.objectives.contains_key(&obj1));
        let c1 = p.name_id("C1").expect("auto-generated constraint name C1 missing");
        let c2 = p.name_id("C2").expect("auto-generated constraint name C2 missing");
        assert!(p.constraints.contains_key(&c1));
        assert!(p.constraints.contains_key(&c2));
    }

    #[test]
    fn test_infinite_coefficients_are_rejected() {
        // 1e400 overflows f64 to infinity: an infinite coefficient is not a valid model.
        let err = LpProblem::parse("minimize\n1e400 x1\nsubject to\nc1: x1 <= 1\nend").unwrap_err();
        assert!(err.to_string().contains("infinite coefficient"), "{err}");
        assert!(LpProblem::parse("minimize\nobj: inf x\nsubject to\nc1: x <= 1\nend").is_err());
        assert!(LpProblem::parse("minimize\nobj: x\nsubject to\nc1: -inf x <= 1\nend").is_err());
        assert!(LpProblem::parse("minimize\nobj: x + inf\nsubject to\nc1: x <= 1\nend").is_err());
        assert!(LpProblem::parse("minimize\nobj: x\nsubject to\nc1: x + inf <= inf\nend").is_err());
        // Infinity stays valid where it means an absent bound.
        assert!(LpProblem::parse("minimize\nobj: x\nsubject to\nc1: -inf <= x <= 1\nbounds\n-inf <= x <= +inf\nend").is_ok());
    }

    #[expect(clippy::float_cmp)]
    #[test]
    fn test_infinity_prefixed_variable_name() {
        let p = LpProblem::parse("minimize\nobj: x\nsubject to\nc: -inflow + x >= 0\nend").unwrap();
        let Constraint::Standard { coefficients, .. } = &p.constraints[&p.name_id("c").unwrap()] else { panic!("expected standard") };
        let inflow = p.name_id("inflow").unwrap();
        assert!(coefficients.iter().any(|c| c.name == inflow && c.value == -1.0), "{coefficients:?}");
        assert!(p.name_id("low").is_none());
    }

    #[test]
    fn test_empty_variable_type_sections() {
        // `generals`/`binaries` headers with zero identifiers still parse.
        let p = LpProblem::parse("minimize\nx1\nsubject to\nc1: x1 <= 1\ngenerals\nbinaries\nend").unwrap();
        assert_eq!(p.constraint_count(), 1);
        let x1 = p.name_id("x1").unwrap();
        // Empty type sections declare nothing, so x1 keeps LP's default bounds.
        assert!(p.variables[&x1].bounds.is_unspecified());
    }

    // Parsed RHS values round-trip bit-exactly from source text.
    #[allow(clippy::float_cmp)]
    #[test]
    fn test_signed_rhs_values() {
        let p = LpProblem::parse("minimize\nx1\nsubject to\nc1: x1 <= +5\nc2: x1 >= -5\nc3: x1 <= inf\nend").unwrap();
        let expected = [("c1", 5.0), ("c2", -5.0), ("c3", f64::INFINITY)];
        for (name, want) in expected {
            let id = p.name_id(name).unwrap();
            let Constraint::Standard { rhs, .. } = &p.constraints[&id] else {
                panic!("expected standard constraint for {name}");
            };
            assert_eq!(*rhs, want, "wrong RHS for {name}");
        }
    }

    #[test]
    fn test_lexer_error_surfaces_as_parse_error() {
        // A standalone `|` cannot start any token, so the lexer error must
        // propagate out of `parse` rather than panic or be swallowed.
        assert!(LpProblem::parse("minimize\nx1\nsubject to\nc1: x1 <= | 1\nend").is_err());
        assert!(LpProblem::parse("minimize\n| x1\nsubject to\nc1: x1 <= 1\nend").is_err());

        // The error points at the offending line, not the start of the input.
        let err = LpProblem::parse("minimize\nx\nsubject to\nc1: x >= 1\nc2: x ^ 3\nend").unwrap_err();
        let crate::LpParseError::ParseError { context: Some(context), .. } = &err else {
            panic!("expected a parse error with context: {err:?}")
        };
        assert_eq!((context.line, context.column), (5, 7));
    }
}

#[cfg(test)]
mod modification_tests {
    use crate::model::{Coefficient, ComparisonOp, Constraint, Objective, SOSType, Sense, VariableBounds, VariableKind, VariableType};
    use crate::problem::LpProblem;

    fn create_test_problem() -> LpProblem {
        let mut problem = LpProblem::new().with_sense(Sense::Minimize);
        let x1 = problem.intern("x1");
        let x2 = problem.intern("x2");
        let obj1 = problem.intern("obj1");
        let c1 = problem.intern("c1");

        problem.add_objective(Objective {
            name: obj1,
            coefficients: vec![Coefficient { name: x1, value: 2.0 }, Coefficient { name: x2, value: 3.0 }],
            constant: 0.0,
            quadratic: Vec::new(),
            attributes: crate::model::ObjectiveAttributes::default(),
            byte_offset: None,
        });
        problem.add_constraint(Constraint::Standard {
            name: c1,
            coefficients: vec![Coefficient { name: x1, value: 1.0 }, Coefficient { name: x2, value: 1.0 }],
            operator: ComparisonOp::LTE,
            rhs: 10.0,
            byte_offset: None,
        });
        problem
    }

    #[test]
    // The updated RHS must round-trip bit-exactly, so compare floats strictly.
    #[allow(clippy::float_cmp)]
    fn test_update_coefficients() {
        let mut p = create_test_problem();

        p.update_objective_coefficient("obj1", "x1", 5.0).unwrap();
        p.update_objective_coefficient("obj1", "x3", 1.5).unwrap();
        p.update_objective_coefficient("obj1", "x2", 0.0).unwrap();

        let obj1 = p.name_id("obj1").unwrap();
        let x1 = p.name_id("x1").unwrap();
        let x3 = p.name_id("x3").unwrap();
        let coeffs: Vec<_> = p.objectives[&obj1].coefficients.iter().map(|c| (c.name, c.value)).collect();
        assert!(coeffs.contains(&(x1, 5.0)) && coeffs.contains(&(x3, 1.5)));
        let x2 = p.name_id("x2").unwrap();
        assert!(!coeffs.iter().any(|(n, _)| *n == x2));

        p.update_constraint_coefficient("c1", "x1", 3.0).unwrap();
        p.update_constraint_coefficient("c1", "x3", 2.5).unwrap();
        p.update_constraint_coefficient("c1", "x2", 0.0).unwrap();

        p.update_constraint_rhs("c1", 15.0).unwrap();
        let c1 = p.name_id("c1").unwrap();
        if let Constraint::Standard { rhs, .. } = p.constraints.get(&c1).unwrap() {
            assert_eq!(*rhs, 15.0);
        }

        assert!(p.update_objective_coefficient("nonexistent", "x1", 1.0).is_err());
        assert!(p.update_constraint_coefficient("nonexistent", "x1", 1.0).is_err());
    }

    /// Replacing a huge coefficient with an ordinary one must keep the term:
    /// "effectively zero" is judged on the new value alone.
    #[test]
    #[allow(clippy::float_cmp)]
    fn test_update_coefficient_from_huge_value_keeps_term() {
        let mut p = LpProblem::parse("Minimize\n obj: 1e12 x + y\nSubject To\n c: 1e12 x + y >= 1\nEnd").unwrap();
        p.update_constraint_coefficient("c", "x", 50.0).unwrap();
        p.update_objective_coefficient("obj", "x", 50.0).unwrap();

        let x = p.name_id("x").unwrap();
        let c = p.name_id("c").unwrap();
        let obj = p.name_id("obj").unwrap();
        let Constraint::Standard { coefficients, .. } = &p.constraints[&c] else { panic!("c must be a standard constraint") };
        assert_eq!(coefficients.iter().find(|coeff| coeff.name == x).map(|coeff| coeff.value), Some(50.0));
        let objective = &p.objectives[&obj].coefficients;
        assert_eq!(objective.iter().find(|coeff| coeff.name == x).map(|coeff| coeff.value), Some(50.0));

        // A genuinely tiny value still removes the term.
        p.update_constraint_coefficient("c", "x", 1e-12).unwrap();
        let Constraint::Standard { coefficients, .. } = &p.constraints[&c] else { panic!("c must be a standard constraint") };
        assert!(!coefficients.iter().any(|coeff| coeff.name == x));
    }

    #[test]
    #[expect(clippy::similar_names)]
    fn test_rename_operations() {
        let mut p = create_test_problem();

        p.rename_variable("x1", "new_x1").unwrap();
        let new_x1 = p.name_id("new_x1").unwrap();
        assert!(p.name_id("x1").is_none_or(|id| !p.variables.contains_key(&id)));
        assert!(p.variables.contains_key(&new_x1));
        let obj1 = p.name_id("obj1").unwrap();
        assert!(p.objectives[&obj1].coefficients.iter().any(|c| c.name == new_x1));

        p.rename_constraint("c1", "new_c1").unwrap();
        let new_c1 = p.name_id("new_c1").unwrap();
        assert!(p.constraints.contains_key(&new_c1));

        p.rename_objective("obj1", "new_obj1").unwrap();
        let new_obj1 = p.name_id("new_obj1").unwrap();
        assert!(p.objectives.contains_key(&new_obj1));

        assert!(p.rename_variable("nonexistent", "x").is_err());
        assert!(p.rename_variable("new_x1", "x2").is_err());
    }

    /// Renaming keeps the entry where it was, so a written model keeps its
    /// row and column order.
    #[test]
    fn test_rename_preserves_position() {
        let mut p = LpProblem::parse(
            "Minimize\n o1: x + y + z\n o2: x\nSubject To\n c1: x + y >= 1\n c2: y + z >= 1\n c3: x + z >= 1\nLazy Constraints\n l1: x <= \
             5\n l2: y <= 5\nEnd",
        )
        .unwrap();

        p.rename_variable("x", "x_new").unwrap();
        p.rename_constraint("c1", "c1_new").unwrap();
        p.rename_constraint("l1", "l1_new").unwrap();
        p.rename_objective("o1", "o1_new").unwrap();

        assert_eq!(p.variables.get_index_of(&p.name_id("x_new").unwrap()), Some(0));
        assert_eq!(p.constraints.get_index_of(&p.name_id("c1_new").unwrap()), Some(0));
        assert_eq!(p.constraints.get_index_of(&p.name_id("l1_new").unwrap()), Some(3));
        assert_eq!(p.constraint_classes.get_index_of(&p.name_id("l1_new").unwrap()), Some(0));
        assert_eq!(p.objectives.get_index_of(&p.name_id("o1_new").unwrap()), Some(0));
    }

    #[test]
    fn test_remove_operations() {
        let mut p = create_test_problem();

        p.remove_variable("x2").unwrap();
        assert!(p.name_id("x2").is_none_or(|id| !p.variables.contains_key(&id)));
        let obj1 = p.name_id("obj1").unwrap();
        let x2 = p.name_id("x2").unwrap();
        assert!(!p.objectives[&obj1].coefficients.iter().any(|c| c.name == x2));

        p.remove_constraint("c1").unwrap();
        assert!(p.name_id("c1").is_none_or(|id| !p.constraints.contains_key(&id)));

        p.remove_objective("obj1").unwrap();
        assert!(!p.objectives.contains_key(&obj1));

        assert!(p.remove_constraint("c1").is_err());
        assert!(p.remove_objective("obj1").is_err());
    }

    #[test]
    fn test_variable_type_update() {
        let mut p = create_test_problem();
        p.update_variable_type("x1", VariableType::Binary).unwrap();
        let x1 = p.name_id("x1").unwrap();
        assert_eq!(p.variables[&x1].kind, VariableKind::Binary);
    }

    /// A one-sided bound tightens what is already declared, as it does in a
    /// `Bounds` section: the other side and the kind survive.
    #[test]
    fn test_variable_type_update_with_a_bound_keeps_kind_and_other_bound() {
        let mut p = LpProblem::parse("Minimize\n obj: x\nSubject To\n c1: x >= 1\nBounds\n x <= 10\nGenerals\n x\nEnd").unwrap();
        p.update_variable_type("x", VariableType::LowerBound(2.0)).unwrap();
        let x = &p.variables[&p.name_id("x").unwrap()];
        assert_eq!(x.kind, VariableKind::General);
        assert_eq!(x.bounds, VariableBounds::range(2.0, 10.0));

        p.update_variable_type("x", VariableType::UpperBound(8.0)).unwrap();
        let x = &p.variables[&p.name_id("x").unwrap()];
        assert_eq!((x.kind, x.bounds), (VariableKind::General, VariableBounds::range(2.0, 8.0)));

        // `Free` still resets to a continuous (-inf, +inf) variable.
        p.update_variable_type("x", VariableType::Free).unwrap();
        let x = &p.variables[&p.name_id("x").unwrap()];
        assert_eq!((x.kind, x.bounds), (VariableKind::Continuous, VariableBounds::free()));
    }

    #[test]
    fn test_sos_constraint_restrictions() {
        let mut p = LpProblem::new();
        let sos1 = p.intern("sos1");
        let x1 = p.intern("x1");
        p.add_constraint(Constraint::SOS {
            name: sos1,
            sos_type: SOSType::S1,
            weights: vec![Coefficient { name: x1, value: 1.0 }],
            byte_offset: None,
        });

        assert!(p.update_constraint_coefficient("sos1", "x1", 3.0).is_err());
        assert!(p.update_constraint_rhs("sos1", 5.0).is_err());

        p.rename_constraint("sos1", "new_sos").unwrap();
        p.remove_constraint("new_sos").unwrap();
    }

    /// Non-finite numbers and empty names must be rejected by the mutation API
    /// in every build profile, not only where `debug_assert!` is compiled in:
    /// the Python bindings are release builds, and a NaN that got through was
    /// written out as `c1: x >= NaN`, which does not parse back.
    #[test]
    fn test_mutation_api_rejects_invalid_input_without_debug_assertions() {
        let source = "Minimize\n obj: x\nSubject To\n c1: x >= 1\nEnd";
        let mut p = LpProblem::parse(source).expect("fixture must parse");

        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(p.update_constraint_rhs("c1", bad).is_err(), "rhs {bad} must be rejected");
            assert!(p.update_constraint_coefficient("c1", "x", bad).is_err(), "constraint coefficient {bad} must be rejected");
            assert!(p.update_objective_coefficient("obj", "x", bad).is_err(), "objective coefficient {bad} must be rejected");
        }

        assert!(p.rename_variable("x", "").is_err(), "empty new variable name must be rejected");
        assert!(p.rename_constraint("c1", "").is_err(), "empty new constraint name must be rejected");
        assert!(p.rename_objective("obj", "").is_err(), "empty new objective name must be rejected");
        assert!(p.remove_variable("").is_err(), "empty variable name must be rejected");
        assert!(p.remove_constraint("").is_err(), "empty constraint name must be rejected");
        assert!(p.remove_objective("").is_err(), "empty objective name must be rejected");
        assert!(p.update_variable_type("", VariableType::Binary).is_err(), "empty variable name must be rejected");

        // The model is untouched, so it still round-trips.
        let written = crate::writer::write_lp_string(&p).expect("valid names must write");
        assert!(!written.contains("NaN"), "a rejected NaN must never reach the output: {written}");
        LpProblem::parse(&written).expect("the model must still round-trip after the rejected mutations");
    }

    #[test]
    fn removing_the_last_sos_member_removes_the_set() {
        let mut p = LpProblem::parse("Minimize\n obj: x + y\nSubject To\n c1: x + y >= 1\nSOS\n s1: S1:: x:1\nEnd\n").unwrap();
        p.remove_variable("x").unwrap();
        assert!(p.constraints.keys().all(|id| p.resolve(*id) != "s1"));
        LpProblem::parse(&crate::writer::write_lp_string(&p).unwrap()).unwrap();
    }
}
