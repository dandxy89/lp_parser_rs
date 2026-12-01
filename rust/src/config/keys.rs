//! The table of every setting a configuration file may carry: its type, its
//! default and whether a repository file may set it.

use std::path::Path;

use toml::Value;

use crate::analysis::{DiagnosticCode, DiagnosticsConfig, IssueSeverity, MAX_PROPAGATION_ROUNDS};

/// The prefix of the free-form `[solver.options]` table: every key below it is
/// a solver option name.
pub const OPTIONS_PREFIX: &str = "solver.options.";

/// What a value must look like.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// `true` or `false`.
    Flag,
    /// A non-empty string.
    Text,
    /// A non-empty path; a relative one is taken from the file's directory.
    FilePath,
    /// A finite number greater than zero.
    Positive,
    /// A finite number of at least zero.
    NonNegative,
    /// A finite number of at least one.
    AtLeastOne,
    /// A number strictly between zero and one.
    OpenUnit,
    /// A whole number in the inclusive range.
    Count(i64, i64),
    /// One of the listed strings.
    Choice(&'static [&'static str]),
    /// An array of diagnostic codes.
    Codes,
    /// An array of `[pattern, replacement]` string pairs.
    Pairs,
    /// A string, number or boolean (a solver option value).
    Scalar,
}

impl Kind {
    /// A short description for error messages and the starter file.
    #[must_use]
    pub fn describe(self) -> String {
        match self {
            Self::Flag => "a boolean".to_owned(),
            Self::Text => "a non-empty string".to_owned(),
            Self::FilePath => "a non-empty path".to_owned(),
            Self::Positive => "a finite number greater than zero".to_owned(),
            Self::NonNegative => "a finite number of at least zero".to_owned(),
            Self::AtLeastOne => "a finite number of at least 1".to_owned(),
            Self::OpenUnit => "a number between 0 and 1 (exclusive)".to_owned(),
            Self::Count(min, max) => format!("a whole number from {min} to {max}"),
            Self::Choice(options) => format!("one of {}", options.join(", ")),
            Self::Codes => "an array of diagnostic codes".to_owned(),
            Self::Pairs => "an array of [pattern, replacement] pairs".to_owned(),
            Self::Scalar => "a string, number or boolean".to_owned(),
        }
    }
}

/// One setting.
#[derive(Debug, Clone, Copy)]
pub struct KeySpec {
    /// `section.key`.
    pub key: &'static str,
    /// What the value must look like.
    pub kind: Kind,
    /// Whether a repository `.lp.toml` may set it. A repository file comes from
    /// whoever owns the repository, so it must not choose which program runs.
    pub repo: bool,
    /// The built-in default; `None` means the consumer picks one.
    pub default: fn() -> Option<Value>,
    /// One line of documentation.
    pub doc: &'static str,
}

fn float(value: f64) -> Value {
    Value::Float(value)
}

fn none() -> Option<Value> {
    None
}

#[expect(clippy::cast_possible_wrap, reason = "the defaults are small")]
fn count(value: usize) -> Value {
    Value::Integer(value as i64)
}

/// The library's cap on propagation rounds, as a `Count` bound.
#[expect(clippy::cast_possible_wrap, reason = "the cap is a small constant")]
const MAX_ROUNDS: i64 = MAX_PROPAGATION_ROUNDS as i64;

/// The severity names, as [`IssueSeverity`] reads them.
const SEVERITIES: &[&str] = &[IssueSeverity::Info.as_str(), IssueSeverity::Warning.as_str(), IssueSeverity::Error.as_str()];

/// The `[solver.options]` names a repository file may set: numeric and enum
/// options that change how hard or how long the solver works, never where it
/// reads or writes. Anything else (an unknown option, a `*_file`, `write_*` or
/// `read_*` option, `log_file`, `output_flag`) needs the user file or `LP_CONFIG`.
pub const REPO_SOLVER_OPTIONS: &[&str] = &[
    "time_limit",
    "mip_rel_gap",
    "mip_abs_gap",
    "mip_max_nodes",
    "mip_max_leaves",
    "mip_feasibility_tolerance",
    "primal_feasibility_tolerance",
    "dual_feasibility_tolerance",
    "threads",
    "presolve",
    "parallel",
    "solver",
    "random_seed",
    "simplex_strategy",
    "run_crossover",
];

/// Every setting except the dynamic `solver.options.*` entries.
pub static KEYS: &[KeySpec] = &[
    KeySpec {
        key: "diagnostics.min_severity",
        kind: Kind::Choice(SEVERITIES),
        repo: true,
        default: none,
        doc: "Report only findings at or above this severity (info, warning or error).",
    },
    KeySpec {
        key: "diagnostics.disabled",
        kind: Kind::Codes,
        repo: true,
        default: || Some(Value::Array(Vec::new())),
        doc: "Diagnostic codes to hide, e.g. [\"big-m-loose\"].",
    },
    KeySpec {
        key: "diagnostics.heuristics",
        kind: Kind::Flag,
        repo: true,
        default: || Some(Value::Boolean(true)),
        doc: "Report heuristic findings (smells that may be intended). false keeps proven findings only.",
    },
    KeySpec {
        key: "diagnostics.large_coefficient_threshold",
        kind: Kind::Positive,
        repo: true,
        default: || Some(float(DiagnosticsConfig::default().thresholds.large_coefficient_threshold)),
        doc: "Warn about coefficients whose magnitude exceeds this.",
    },
    KeySpec {
        key: "diagnostics.small_coefficient_threshold",
        kind: Kind::Positive,
        repo: true,
        default: || Some(float(DiagnosticsConfig::default().thresholds.small_coefficient_threshold)),
        doc: "Warn about non-zero coefficients whose magnitude is below this.",
    },
    KeySpec {
        key: "diagnostics.large_rhs_threshold",
        kind: Kind::Positive,
        repo: true,
        default: || Some(float(DiagnosticsConfig::default().thresholds.large_rhs_threshold)),
        doc: "Warn when a right-hand side's magnitude exceeds this.",
    },
    KeySpec {
        key: "diagnostics.coefficient_ratio_threshold",
        kind: Kind::Positive,
        repo: true,
        default: || Some(float(DiagnosticsConfig::default().thresholds.coefficient_ratio_threshold)),
        doc: "Warn when the largest over the smallest non-zero coefficient magnitude exceeds this.",
    },
    KeySpec {
        key: "diagnostics.rhs_coefficient_ratio_threshold",
        kind: Kind::NonNegative,
        repo: true,
        default: || Some(float(DiagnosticsConfig::default().rhs_coefficient_ratio_threshold)),
        doc: "Report a row whose |rhs| over its largest |coefficient| exceeds this.",
    },
    KeySpec {
        key: "diagnostics.feasibility_tolerance",
        kind: Kind::NonNegative,
        repo: true,
        default: || Some(float(DiagnosticsConfig::default().feasibility_tolerance)),
        doc: "Slack before a bound or row violation counts as proven.",
    },
    KeySpec {
        key: "diagnostics.equality_tolerance",
        kind: Kind::NonNegative,
        repo: true,
        default: || Some(float(DiagnosticsConfig::default().equality_tolerance)),
        doc: "Relative tolerance for two normalised coefficients being equal.",
    },
    KeySpec {
        key: "diagnostics.big_m_min_ratio",
        kind: Kind::AtLeastOne,
        repo: true,
        default: || Some(float(DiagnosticsConfig::default().big_m_min_ratio)),
        doc: "Smallest ratio of a big-M coefficient to its tightest valid value that big-m-loose reports.",
    },
    KeySpec {
        key: "diagnostics.integrality_tolerance",
        kind: Kind::OpenUnit,
        repo: true,
        default: || Some(float(DiagnosticsConfig::default().integrality_tolerance)),
        doc: "The solver's integrality tolerance, used by big-m-integrality-leak.",
    },
    KeySpec {
        key: "diagnostics.propagation_rounds",
        kind: Kind::Count(0, MAX_ROUNDS),
        repo: true,
        default: || Some(count(DiagnosticsConfig::default().propagation_rounds)),
        doc: "Rounds of bound propagation the MIP checks run (0 uses declared bounds only).",
    },
    KeySpec {
        key: "diagnostics.max_per_code",
        kind: Kind::Count(1, 1_000_000_000),
        repo: true,
        default: || Some(count(DiagnosticsConfig::default().max_per_code)),
        doc: "Findings kept per code before a diagnostics-truncated note.",
    },
    KeySpec {
        key: "solver.helper_path",
        kind: Kind::FilePath,
        repo: false,
        default: none,
        doc: "The lp-highs helper the language server runs. Read from the user file or LP_CONFIG only.",
    },
    KeySpec { key: "solver.time_limit", kind: Kind::Positive, repo: true, default: none, doc: "Wall-clock limit in seconds for a solve." },
    KeySpec {
        key: "solver.probe_time_limit",
        kind: Kind::Positive,
        repo: true,
        default: none,
        doc: "Wall-clock limit in seconds for a root probe (falls back to time_limit). lp-highs reads it; the language server caps lp.solver.timeLimit at 30 s for lp/probe instead.",
    },
    KeySpec {
        key: "solver.options_file",
        kind: Kind::FilePath,
        repo: false,
        default: none,
        doc: "A HiGHS options file (key = value per line), applied under [solver.options]. Read from the user file or LP_CONFIG only.",
    },
    KeySpec {
        key: "tui.theme",
        kind: Kind::Text,
        repo: true,
        default: || Some(Value::String("auto".to_owned())),
        doc: "Colour palette: auto, a built-in name or the path of a theme file.",
    },
    KeySpec { key: "tui.ascii", kind: Kind::Flag, repo: true, default: || Some(Value::Boolean(false)), doc: "Draw with ASCII only." },
    KeySpec {
        key: "tui.reduce_motion",
        kind: Kind::Flag,
        repo: true,
        default: || Some(Value::Boolean(false)),
        doc: "Replace the spinner with a static marker.",
    },
    KeySpec {
        key: "diff.abs_tol",
        kind: Kind::NonNegative,
        repo: true,
        default: || Some(float(0.0)),
        doc: "Numeric differences no larger than this are ignored.",
    },
    KeySpec {
        key: "diff.rel_tol",
        kind: Kind::NonNegative,
        repo: true,
        default: || Some(float(0.0)),
        doc: "Differences no larger than this times max(|a|, |b|) are ignored.",
    },
    KeySpec {
        key: "diff.rename",
        kind: Kind::Pairs,
        repo: true,
        default: || Some(Value::Array(Vec::new())),
        doc: "Regex rewrites [[pattern, replacement], ...] applied to names in both files, in order.",
    },
];

/// The spec for `key`, for both static keys and `solver.options.*`.
#[must_use]
pub fn spec(key: &str) -> Option<KeySpec> {
    if let Some(found) = KEYS.iter().find(|spec| spec.key == key) {
        return Some(*found);
    }
    key.strip_prefix(OPTIONS_PREFIX).filter(|name| !name.is_empty()).map(|name| KeySpec {
        key: "solver.options.*",
        kind: Kind::Scalar,
        repo: REPO_SOLVER_OPTIONS.contains(&name),
        default: none,
        doc: "A solver option, as in an options file. A repository file may set only the numeric and enum ones in REPO_SOLVER_OPTIONS.",
    })
}

/// The section names, in documentation order.
pub const SECTIONS: &[&str] = &["diagnostics", "solver", "tui", "diff"];

#[expect(clippy::cast_precision_loss, reason = "configured magnitudes are far below 2^53")]
fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Float(number) => Some(*number),
        Value::Integer(number) => Some(*number as f64),
        _ => None,
    }
}

/// Check `value` against `kind` and return it in its stored form: numbers as
/// floats where a float is wanted, paths resolved against `base`, codes sorted
/// and de-duplicated.
///
/// # Errors
/// What is wrong with the value, in a sentence.
pub fn normalise(kind: Kind, value: &Value, base: &Path) -> Result<Value, String> {
    let wrong = || Err(format!("expected {}", kind.describe()));
    match kind {
        Kind::Flag => match value {
            Value::Boolean(_) => Ok(value.clone()),
            _ => wrong(),
        },
        Kind::Text => match value {
            Value::String(text) if !text.trim().is_empty() => Ok(value.clone()),
            _ => wrong(),
        },
        Kind::FilePath => match value {
            Value::String(text) if !text.trim().is_empty() => {
                let path = Path::new(text);
                let resolved = if path.is_absolute() { path.to_path_buf() } else { base.join(path) };
                Ok(Value::String(resolved.to_string_lossy().into_owned()))
            }
            _ => wrong(),
        },
        Kind::Positive | Kind::NonNegative | Kind::AtLeastOne | Kind::OpenUnit => {
            let Some(number) = number(value).filter(|number| number.is_finite()) else { return wrong() };
            let ok = match kind {
                Kind::Positive => number > 0.0,
                Kind::NonNegative => number >= 0.0,
                Kind::AtLeastOne => number >= 1.0,
                _ => number > 0.0 && number < 1.0,
            };
            if ok { Ok(Value::Float(number)) } else { wrong() }
        }
        Kind::Count(min, max) => match value {
            Value::Integer(count) if (min..=max).contains(count) => Ok(value.clone()),
            _ => wrong(),
        },
        Kind::Choice(options) => match value {
            Value::String(text) if options.contains(&text.as_str()) => Ok(value.clone()),
            _ => wrong(),
        },
        Kind::Codes => {
            let Value::Array(items) = value else { return wrong() };
            let mut codes = Vec::with_capacity(items.len());
            for item in items {
                let Value::String(text) = item else { return wrong() };
                let code = text.parse::<DiagnosticCode>().map_err(|_| {
                    let known: Vec<&str> = DiagnosticCode::ALL.iter().map(|code| code.as_str()).collect();
                    format!("unknown diagnostic code `{text}`; known codes: {}", known.join(", "))
                })?;
                codes.push(code.as_str());
            }
            codes.sort_unstable();
            codes.dedup();
            Ok(Value::Array(codes.into_iter().map(|code| Value::String(code.to_owned())).collect()))
        }
        Kind::Pairs => {
            let Value::Array(items) = value else { return wrong() };
            for item in items {
                match item {
                    Value::Array(pair) if pair.len() == 2 && pair.iter().all(Value::is_str) => {}
                    _ => return wrong(),
                }
            }
            Ok(value.clone())
        }
        Kind::Scalar => match value {
            Value::String(_) | Value::Integer(_) | Value::Float(_) | Value::Boolean(_) => Ok(value.clone()),
            _ => wrong(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // This restates `lp_highs::solve::is_reserved_option` (the `lp-highs` crate), which this crate cannot
    // depend on. Change one and the other must follow; `no_reserved_option_is_settable_from_a_repository_file` in
    // the `lp-highs` crate pins the pairing from the other side.
    #[test]
    fn no_repo_settable_option_reads_or_writes_a_file() {
        for name in REPO_SOLVER_OPTIONS {
            assert!(!name.ends_with("_file") && !name.starts_with("write_") && !name.starts_with("read_"), "{name}");
            assert!(!matches!(*name, "log_file" | "output_flag"), "{name}");
        }
    }

    #[test]
    fn every_default_satisfies_its_own_kind() {
        for spec in KEYS {
            if let Some(default) = (spec.default)() {
                assert!(normalise(spec.kind, &default, Path::new("/")).is_ok(), "{}", spec.key);
            }
        }
    }
}
