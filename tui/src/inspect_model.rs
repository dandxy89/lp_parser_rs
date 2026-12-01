//! Single-file inspect model.
//!
//! Inspect mode (`lp_diff model.lp`, one positional file) reuses the diff
//! report machinery so navigation, search, and the detail panel work unchanged:
//! the model's section lists are built by diffing the parsed problem against an
//! empty problem, which yields exactly one `Added` entry per variable,
//! constraint, and objective. The presentation layer keys off
//! [`AppMode::Inspect`](crate::state::AppMode) to drop the diff badges/colours so
//! the result reads as a plain single-model explorer, not a diff.

use std::collections::HashMap;

use lp_parser_rs::analysis::ProblemAnalysis;
use lp_parser_rs::interner::NameId;
use lp_parser_rs::problem::LpProblem;

use crate::diff_model::{DiffInput, DiffOptions, LpDiffReport, build_diff_report};

/// Build the inspect report for a single parsed problem.
///
/// The problem is diffed against an empty problem so every entry surfaces as
/// `Added`; the diff kinds are ignored by the inspect presentation, which lists
/// entries plainly. Both stored analyses are set to the single file's analysis
/// so the Summary/Numerics inspect views render the file's own conditioning.
///
/// `line_map` is the constraint→line-number map for the file, threaded through
/// so the detail panel can show source locations.
#[must_use]
pub fn build_inspect_report(file: &str, problem: &LpProblem, line_map: &HashMap<NameId, usize>, analysis: ProblemAnalysis) -> LpDiffReport {
    debug_assert!(!file.is_empty(), "inspect file label must not be empty");

    let empty = LpProblem::default();
    let empty_line_map: HashMap<NameId, usize> = HashMap::new();

    build_diff_report(&DiffInput {
        // Both labels are the single file: nothing in the report ever reads as
        // "vs file2", and any shared rendering falls back to the real filename.
        file1: file,
        file2: file,
        // Empty base vs the real problem → every entry is Added.
        p1: &empty,
        p2: problem,
        line_map1: &empty_line_map,
        line_map2: line_map,
        analysis1: analysis.clone(),
        analysis2: analysis,
        // Inspect never applies tolerances or rename rules — it is not a comparison.
        options: DiffOptions::default(),
    })
}

/// Most constraints (and objectives) a variable's detail lists by name.
pub const MAX_USAGE_ROWS: usize = 100;

/// Which constraints and objectives each variable appears in, read off an
/// inspect report. Built on first use: it holds an entry per coefficient of the
/// model, which is memory a user who never opens a variable should not pay.
#[derive(Debug, Default)]
pub struct VariableUsage {
    /// Per variable, `(constraint entry index, coefficient)` in report order.
    constraints: HashMap<NameId, Vec<(u32, f64)>>,
    /// Per variable, `(objective entry index, coefficient)` in report order.
    objectives: HashMap<NameId, Vec<(u32, f64)>>,
}

/// One variable's use in the model, ready to draw.
#[derive(Debug, Default, PartialEq)]
pub struct VariableUse<'a> {
    /// The objectives the variable has a coefficient in, with that coefficient.
    pub objectives: Vec<(&'a str, f64)>,
    /// The first [`MAX_USAGE_ROWS`] constraints it appears in, with its coefficient.
    pub constraints: Vec<(&'a str, f64)>,
    /// How many constraints it appears in in all.
    pub constraint_total: usize,
}

impl VariableUsage {
    /// Index `report`, an inspect report whose entries are all `Added`.
    #[must_use]
    pub fn build(report: &LpDiffReport) -> Self {
        let mut usage = Self::default();
        for (index, entry) in report.constraints.entries.iter().enumerate() {
            let crate::diff_model::ConstraintDiffDetail::AddedOrRemoved(crate::diff_model::ResolvedConstraint::Standard {
                coefficients,
                ..
            }) = &entry.detail
            else {
                continue;
            };
            let index = u32::try_from(index).expect("constraint counts fit u32");
            for coefficient in coefficients {
                usage.constraints.entry(coefficient.name).or_default().push((index, coefficient.value));
            }
        }
        for (index, entry) in report.objectives.entries.iter().enumerate() {
            let index = u32::try_from(index).expect("objective counts fit u32");
            for coefficient in &entry.new_coefficients {
                usage.objectives.entry(coefficient.name).or_default().push((index, coefficient.value));
            }
        }
        usage
    }

    /// Where `variable` is used in `report` (the report this was built from).
    #[must_use]
    pub fn of<'a>(&self, report: &'a LpDiffReport, variable: &str) -> VariableUse<'a> {
        let Some(id) = report.interner.get(variable) else {
            return VariableUse::default();
        };
        let constraints = self.constraints.get(&id).map_or(&[][..], Vec::as_slice);
        let objectives = self.objectives.get(&id).map_or(&[][..], Vec::as_slice);
        VariableUse {
            objectives: objectives.iter().map(|&(index, value)| (report.objectives.entries[index as usize].name.as_str(), value)).collect(),
            constraints: constraints
                .iter()
                .take(MAX_USAGE_ROWS)
                .map(|&(index, value)| (report.constraints.entries[index as usize].name.as_str(), value))
                .collect(),
            constraint_total: constraints.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use lp_parser_rs::model::{VariableBounds, VariableKind};
    use lp_parser_rs::problem::LpProblem;

    use super::*;
    use crate::diff_model::{ConstraintDiffDetail, DiffKind, ResolvedConstraint, VarSpec};

    fn analyse(problem: &LpProblem) -> ProblemAnalysis {
        problem.analyze()
    }

    #[test]
    fn a_variable_knows_the_constraints_and_objective_it_appears_in() {
        let source = "min\nobj: 3 x + 2 y\nst\nc1: x + y >= 2\nc2: 4 x <= 8\nc3: y >= 1\nend\n";
        let (problem, analysis, line_map, _) = crate::parse::parse_text(source, false, "m.lp").expect("parses");
        let report = build_inspect_report("m.lp", &problem, &line_map, analysis);
        let usage = VariableUsage::build(&report);
        let x = usage.of(&report, "x");
        assert_eq!(x.objectives, [("obj", 3.0)]);
        assert_eq!(x.constraints, [("c1", 1.0), ("c2", 4.0)]);
        assert_eq!(x.constraint_total, 2);
        assert_eq!(usage.of(&report, "y").constraint_total, 2);
        assert_eq!(usage.of(&report, "nope"), VariableUse::default(), "an unknown name uses nothing");
    }

    #[test]
    fn test_inspect_lists_all_variables_as_added() {
        let problem =
            LpProblem::parse("minimize\nobj: 2 x + 3 y\nsubject to\n c1: x + y <= 10\nbinary\n x\nend").expect("problem should parse");
        let report = build_inspect_report("model.lp", &problem, &HashMap::new(), analyse(&problem));

        // Every variable in the file appears exactly once, all as Added, no removals.
        assert_eq!(report.variables.counts.removed, 0);
        assert_eq!(report.variables.counts.modified, 0);
        assert!(report.variables.entries.iter().all(|e| e.kind == DiffKind::Added));
        assert!(report.variables.entries.iter().any(|e| e.name == "x"));
        assert!(report.variables.entries.iter().any(|e| e.name == "y"));

        let x = report.variables.entries.iter().find(|e| e.name == "x").expect("x present");
        // `binary x` declares a kind, not a bound, so x has no bounds of its own.
        assert_eq!(x.new_type, Some(VarSpec { kind: VariableKind::Binary, bounds: VariableBounds::unspecified() }));
        assert!(x.old_type.is_none(), "inspect entries never carry an old side");
    }

    #[test]
    fn test_inspect_lists_constraints_and_objectives() {
        let problem =
            LpProblem::parse("minimize\nobj: x + y\nsubject to\n c1: x + 2 y <= 5\n c2: x >= 1\nend").expect("problem should parse");
        let report = build_inspect_report("model.lp", &problem, &HashMap::new(), analyse(&problem));

        let names: Vec<&str> = report.constraints.entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"c1"), "c1 listed");
        assert!(names.contains(&"c2"), "c2 listed");
        assert!(report.constraints.entries.iter().all(|e| e.kind == DiffKind::Added));

        // A constraint's detail carries the full single-side data (operator/RHS/coeffs).
        let c1 = report.constraints.entries.iter().find(|e| e.name == "c1").expect("c1 present");
        let ConstraintDiffDetail::AddedOrRemoved(ResolvedConstraint::Standard { coefficients, rhs, .. }) = &c1.detail else {
            panic!("expected an added standard constraint");
        };
        assert!((*rhs - 5.0).abs() < 1e-9, "rhs should be 5.0");
        assert_eq!(coefficients.len(), 2, "x and y coefficients present");

        assert!(report.objectives.entries.iter().any(|e| e.name == "obj"));
        assert!(report.objectives.entries.iter().all(|e| e.kind == DiffKind::Added));
    }

    #[test]
    fn test_inspect_problem_without_constraints_lists_none() {
        // A model with an objective and one variable but no constraints.
        let problem = LpProblem::parse("minimize\nobj: x\nsubject to\nend").expect("problem should parse");
        let report = build_inspect_report("model.lp", &problem, &HashMap::new(), analyse(&problem));
        assert!(report.constraints.entries.is_empty(), "no constraints in the model");
        assert!(report.variables.entries.iter().any(|e| e.name == "x"), "x is listed");
        assert!(report.objectives.entries.iter().any(|e| e.name == "obj"), "obj is listed");
    }
}
