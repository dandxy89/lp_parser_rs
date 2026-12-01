use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

/// Parse, analyse, compare, convert and solve LP and MPS optimisation models
#[derive(Parser)]
#[command(name = "lp_parser")]
#[command(author, version, about, long_about = None)]
#[command(propagate_version = true)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,

    /// Print progress details to stderr
    #[arg(short, long, global = true)]
    pub verbose: bool,

    /// Suppress warnings and status messages on stderr
    #[arg(short, long, global = true, conflicts_with = "verbose")]
    pub quiet: bool,

    /// Read no configuration file (`.lp.toml`, the user file and `LP_CONFIG` are all skipped)
    #[arg(long, global = true)]
    pub no_config: bool,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Parse an LP or MPS file and display its structure
    Parse(ParseArgs),

    /// Show counts of objectives, constraints and variables by type
    Info(InfoArgs),

    /// Report problem statistics and likely modelling issues (invalid bounds,
    /// poor numerical scaling, empty or singleton constraints, unused variables).
    /// Exits 1 when any error-severity issue is found, 2 on failure.
    Analyze(AnalyzeArgs),

    /// List every coded model diagnostic (bounds, rows, numerics, MIP big-M and
    /// propagation findings with suggestions) and the MIP structure census.
    /// Exits 1 when any error-severity finding is reported, 2 on failure.
    Diagnostics(DiagnosticsArgs),

    /// Show the effective configuration and the file each setting came from, find
    /// the configuration files, or write a starter file.
    Config(ConfigArgs),

    /// Compare two LP or MPS files.
    /// Exits 0 when the problems match, 1 when they differ, 2 on failure.
    #[cfg(feature = "diff")]
    Diff(DiffArgs),

    /// Convert an LP or MPS file to another format
    Convert(ConvertArgs),

    /// Solve a problem with an external solver (CBC or GLPK) via lp-solvers
    #[cfg(feature = "lp-solvers")]
    Solve(SolveArgs),
}

#[derive(ValueEnum, Clone, Debug, Default)]
pub enum OutputFormat {
    /// Plain text output
    #[default]
    Text,
    /// JSON output
    #[cfg(feature = "serde")]
    Json,
    /// YAML output
    #[cfg(feature = "serde")]
    Yaml,
}

#[derive(clap::Args)]
pub struct ParseArgs {
    /// Path to the LP or MPS file (`.mps` extension reads MPS)
    pub file: PathBuf,

    /// Write output to file instead of stdout
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Output format
    #[arg(short, long, value_enum, default_value = "text")]
    pub format: OutputFormat,

    /// Pretty-print structured output (JSON only; YAML is unaffected)
    #[arg(long)]
    pub pretty: bool,
}

#[derive(clap::Args)]
#[allow(clippy::struct_excessive_bools)]
pub struct AnalyzeArgs {
    /// Path to the LP or MPS file (`.mps` extension reads MPS)
    pub file: PathBuf,

    /// Write output to file instead of stdout
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Output format
    #[arg(short, long, value_enum, default_value = "text")]
    pub format: OutputFormat,

    /// Pretty-print structured output (JSON only; YAML is unaffected)
    #[arg(long)]
    pub pretty: bool,

    /// Show only issues/warnings (skip full analysis output)
    #[arg(long)]
    pub issues_only: bool,

    /// Warn about coefficients whose magnitude exceeds this [default: 1e9]
    #[arg(long, value_parser = positive_finite)]
    pub large_coeff_threshold: Option<f64>,

    /// Warn about non-zero coefficients whose magnitude is below this [default: 1e-9]
    #[arg(long, value_parser = positive_finite)]
    pub small_coeff_threshold: Option<f64>,

    /// Warn when a right-hand side's magnitude exceeds this [default: 1e9]
    #[arg(long, value_parser = positive_finite)]
    pub large_rhs_threshold: Option<f64>,

    /// Warn when the largest over the smallest non-zero coefficient magnitude exceeds this [default: 1e6]
    #[arg(long, value_parser = positive_finite)]
    pub ratio_threshold: Option<f64>,
}

/// Minimum severity of a diagnostic to report.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeverityArg {
    /// Everything
    Info,
    /// Warnings and errors
    Warning,
    /// Errors only
    Error,
}

/// How sure a diagnostic is.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertaintyArg {
    /// A proof from the model as written
    Proven,
    /// A smell that may be intentional
    Heuristic,
}

/// Broad grouping of a diagnostic.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum CategoryArg {
    /// How the model is put together
    Structural,
    /// Magnitudes that strain floating point
    Numerical,
    /// Feasibility, redundancy, convexity
    Mathematical,
    /// Cost of analysis or solving (MIP big-M, propagation)
    Performance,
}

#[derive(clap::Args)]
pub struct DiagnosticsArgs {
    /// Path to the LP or MPS file (`.mps` extension reads MPS)
    pub file: PathBuf,

    /// Write output to file instead of stdout
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Output format
    #[arg(short, long, value_enum, default_value = "text")]
    pub format: OutputFormat,

    /// Pretty-print structured output (JSON only; YAML is unaffected)
    #[arg(long)]
    pub pretty: bool,

    /// Report only findings at or above this severity
    #[arg(long, value_enum)]
    pub min_severity: Option<SeverityArg>,

    /// Report only proven findings or only heuristic ones
    #[arg(long, value_enum)]
    pub certainty: Option<CertaintyArg>,

    /// Report only this diagnostic code, e.g. `big-m-loose` (repeatable)
    #[arg(long = "code", value_name = "CODE", action = clap::ArgAction::Append)]
    pub codes: Vec<String>,

    /// Report only findings in this category
    #[arg(long, value_enum)]
    pub category: Option<CategoryArg>,

    /// Warn about coefficients whose magnitude exceeds this [default: 1e9]
    #[arg(long, value_parser = positive_finite)]
    pub large_coeff_threshold: Option<f64>,

    /// Warn about non-zero coefficients whose magnitude is below this [default: 1e-9]
    #[arg(long, value_parser = positive_finite)]
    pub small_coeff_threshold: Option<f64>,

    /// Warn when a right-hand side's magnitude exceeds this [default: 1e9]
    #[arg(long, value_parser = positive_finite)]
    pub large_rhs_threshold: Option<f64>,

    /// Warn when the largest over the smallest non-zero coefficient magnitude exceeds this [default: 1e6]
    #[arg(long, value_parser = positive_finite)]
    pub ratio_threshold: Option<f64>,

    /// Slack before a bound or row violation counts as proven [default: 1e-6]
    #[arg(long, value_parser = positive_finite)]
    pub feasibility_tolerance: Option<f64>,

    /// Smallest ratio of a big-M coefficient to its tightest valid value that `big-m-loose` reports (at least 1) [default: 2]
    #[arg(long, value_parser = positive_finite)]
    pub big_m_ratio: Option<f64>,

    /// The solver's integrality tolerance, used by `big-m-integrality-leak` (in (0, 1)) [default: 1e-6]
    #[arg(long, value_parser = positive_finite)]
    pub integrality_tolerance: Option<f64>,

    /// Rounds of bound propagation the MIP checks run (0 uses declared bounds only) [default: 3]
    #[arg(long)]
    pub propagation_rounds: Option<usize>,

    /// Findings kept per code before a `diagnostics-truncated` note [default: 1000]
    #[arg(long)]
    pub max_per_code: Option<usize>,
}

/// Parse a threshold that must be a finite number greater than zero.
fn positive_finite(value: &str) -> Result<f64, String> {
    let parsed: f64 = value.parse().map_err(|err| format!("'{value}' is not a number: {err}"))?;
    if parsed.is_finite() && parsed > 0.0 { Ok(parsed) } else { Err(format!("'{value}' must be a finite number greater than zero")) }
}

#[derive(clap::Args)]
#[expect(clippy::struct_excessive_bools)]
pub struct InfoArgs {
    /// Path to the LP or MPS file (`.mps` extension reads MPS)
    pub file: PathBuf,

    /// Write output to file instead of stdout
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Output format
    #[arg(short, long, value_enum, default_value = "text")]
    pub format: OutputFormat,

    /// Pretty-print structured output (JSON only; YAML is unaffected)
    #[arg(long)]
    pub pretty: bool,

    /// List all variables with their types
    #[arg(long)]
    pub variables: bool,

    /// List all constraints
    #[arg(long)]
    pub constraints: bool,

    /// List all objectives
    #[arg(long)]
    pub objectives: bool,
}

#[cfg(feature = "diff")]
#[derive(clap::Args)]
pub struct DiffArgs {
    /// First LP or MPS file (base)
    pub file1: PathBuf,

    /// Second LP or MPS file (to compare against)
    pub file2: PathBuf,

    /// Write output to file instead of stdout
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Output format
    #[arg(short, long, value_enum, default_value = "text")]
    pub format: OutputFormat,

    /// Pretty-print structured output (JSON only; YAML is unaffected)
    #[arg(long)]
    pub pretty: bool,

    /// Absolute tolerance: numeric differences no larger than this are ignored.
    /// A change is reported only when it exceeds both tolerances [default: 0]
    #[arg(long)]
    pub abs_tol: Option<f64>,

    /// Relative tolerance: differences no larger than this times max(|a|, |b|) are ignored [default: 0]
    #[arg(long)]
    pub rel_tol: Option<f64>,

    /// Regex rewrite applied to names in BOTH files before matching.
    /// Takes two values: PATTERN REPLACEMENT. May be repeated; rules apply in order.
    /// Example: `--rename '%>%\[\d+,\d+,[^]]*\]$' '%>%idx'`.
    /// Given at all, replaces the rules from a configuration file
    #[arg(long, num_args = 2, value_names = ["PATTERN", "REPLACEMENT"], action = clap::ArgAction::Append)]
    pub rename: Vec<String>,
}

#[derive(clap::Args)]
pub struct ConfigArgs {
    #[command(subcommand)]
    pub action: Option<ConfigAction>,

    /// A model file: the repository search starts from its directory (default: the working directory)
    #[arg(long, global = true, value_name = "FILE")]
    pub model: Option<PathBuf>,

    /// Output format
    #[arg(short, long, value_enum, default_value = "text", global = true)]
    pub format: OutputFormat,

    /// Pretty-print structured output (JSON only; YAML is unaffected)
    #[arg(long, global = true)]
    pub pretty: bool,
}

#[derive(Subcommand)]
pub enum ConfigAction {
    /// Show where the user and repository files are, and whether they exist
    Path,
    /// Write a commented starter file; never overwrites an existing one
    Init(InitArgs),
}

#[derive(clap::Args)]
pub struct InitArgs {
    /// Write the user file: `$XDG_CONFIG_HOME/lp/config.toml`, else `~/.config/lp/config.toml`
    #[arg(long, conflicts_with = "repo", required_unless_present = "repo")]
    pub user: bool,

    /// Write `.lp.toml` at the repository root (the nearest parent with `.git`)
    #[arg(long)]
    pub repo: bool,
}

#[derive(ValueEnum, Clone, Debug, Default)]
pub enum ConvertFormat {
    /// LP file format
    #[default]
    Lp,
    /// MPS file format
    Mps,
    /// CSV files (constraints.csv, objectives.csv, variables.csv)
    #[cfg(feature = "csv")]
    Csv,
    /// JSON format
    #[cfg(feature = "serde")]
    Json,
    /// YAML format
    #[cfg(feature = "serde")]
    Yaml,
}

#[derive(clap::Args)]
pub struct ConvertArgs {
    /// Path to the LP or MPS file (`.mps` extension reads MPS)
    pub file: PathBuf,

    /// Output file, or directory for CSV (required for CSV, created if missing)
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Target format
    #[arg(short, long, value_enum, default_value = "lp")]
    pub format: ConvertFormat,

    /// Pretty-print output (JSON only; YAML is unaffected)
    #[arg(long)]
    pub pretty: bool,

    /// Round numbers to this many decimal places in LP and MPS output (default: exact, shortest round-trip form)
    #[arg(long)]
    pub precision: Option<usize>,

    /// Line length at which LP expressions wrap (LP output only)
    #[arg(long, default_value = "80")]
    pub max_line_length: usize,

    /// Omit the problem name comment (LP output only)
    #[arg(long)]
    pub no_problem_name: bool,

    /// No blank lines between sections (LP output only)
    #[arg(long)]
    pub compact: bool,
}

#[cfg(feature = "lp-solvers")]
#[derive(ValueEnum, Clone, Debug, Default)]
pub enum Solver {
    /// CBC solver
    #[default]
    Cbc,
    /// GLPK solver
    Glpk,
}

#[cfg(feature = "lp-solvers")]
#[derive(clap::Args)]
pub struct SolveArgs {
    /// Path to the LP or MPS file (`.mps` extension reads MPS)
    pub file: PathBuf,

    /// Solver to use
    #[arg(short, long, value_enum, default_value = "cbc")]
    pub solver: Solver,

    /// Write solution to file instead of stdout
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Output format
    #[arg(short, long, value_enum, default_value = "text")]
    pub format: OutputFormat,

    /// Pretty-print structured output (JSON only; YAML is unaffected)
    #[arg(long)]
    pub pretty: bool,
}

#[cfg(test)]
mod tests {
    use super::positive_finite;

    #[test]
    fn thresholds_must_be_positive_and_finite() {
        assert!(positive_finite("1e9").is_ok());
        assert!(positive_finite("0.5").is_ok());
        for bad in ["0", "-1", "NaN", "inf", "-inf", "abc"] {
            assert!(positive_finite(bad).is_err(), "'{bad}' must be rejected");
        }
    }
}
