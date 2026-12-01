//! `lp_parser` command-line tool: parse, analyse, diagnose, compare, convert and solve
//! LP and MPS files. Input ending in `.mps` is read as MPS, anything else as LP.

mod cli;
mod diagnostics;
mod settings;

use std::fs;
use std::io::{self, Stdout, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
#[cfg(feature = "diff")]
use cli::DiffArgs;
use cli::{AnalyzeArgs, Cli, Commands, ConvertArgs, ConvertFormat, InfoArgs, OutputFormat, ParseArgs};
#[cfg(feature = "lp-solvers")]
use cli::{SolveArgs, Solver};
use lp_parser_rs::analysis::IssueSeverity;
#[cfg(feature = "diff")]
use lp_parser_rs::diff::{DiffOptions, DiffTol, LpDiff};
use lp_parser_rs::model::{Constraint, VariableKind};
use lp_parser_rs::parser::parse_file;
use lp_parser_rs::problem::LpProblem;

type BoxError = Box<dyn std::error::Error>;

fn cmd_parse(args: ParseArgs, verbose: bool) -> Result<(), BoxError> {
    let problem = read_problem(&args.file)?;

    if verbose {
        eprintln!("Parsed file: {}", args.file.display());
        eprintln!(
            "Problem: {} objectives, {} constraints, {} variables",
            problem.objective_count(),
            problem.constraint_count(),
            problem.variable_count()
        );
    }

    let mut writer = OutputWriter::new(args.output)?;

    match args.format {
        OutputFormat::Text => {
            writeln!(writer, "{problem}")?;
        }
        #[cfg(feature = "serde")]
        OutputFormat::Json => {
            if args.pretty {
                serde_json::to_writer_pretty(&mut writer, &problem)?;
            } else {
                serde_json::to_writer(&mut writer, &problem)?;
            }
            writeln!(writer)?;
        }
        #[cfg(feature = "serde")]
        OutputFormat::Yaml => {
            serde_norway::to_writer(&mut writer, &problem)?;
        }
    }

    writer.finish()?;
    Ok(())
}

fn cmd_info(args: &InfoArgs, verbose: bool) -> Result<(), BoxError> {
    let problem = read_problem(&args.file)?;

    if verbose {
        eprintln!("Analyzing file: {}", args.file.display());
    }

    let mut writer = OutputWriter::new(args.output.clone())?;

    match args.format {
        OutputFormat::Text => {
            write_info_text(&mut writer, &problem, args)?;
        }
        #[cfg(feature = "serde")]
        OutputFormat::Json => {
            let info = build_info_value(&problem, args);
            if args.pretty {
                serde_json::to_writer_pretty(&mut writer, &info)?;
            } else {
                serde_json::to_writer(&mut writer, &info)?;
            }
            writeln!(writer)?;
        }
        #[cfg(feature = "serde")]
        OutputFormat::Yaml => {
            let info = build_info_value(&problem, args);
            serde_norway::to_writer(&mut writer, &info)?;
        }
    }

    writer.finish()?;
    Ok(())
}

/// Returns `ExitCode` 1 when any error-severity issue is found (CI gating), 0 otherwise.
fn cmd_analyze(args: AnalyzeArgs, verbose: bool, options: settings::Options) -> Result<ExitCode, BoxError> {
    let loaded = settings::load(options, Some(&args.file))?;
    let problem = read_problem(&args.file)?;

    if verbose {
        eprintln!("Analyzing file: {}", args.file.display());
    }

    let mut config = loaded.config.diagnostics().config.thresholds;
    config.large_coefficient_threshold = args.large_coeff_threshold.unwrap_or(config.large_coefficient_threshold);
    config.small_coefficient_threshold = args.small_coeff_threshold.unwrap_or(config.small_coefficient_threshold);
    config.large_rhs_threshold = args.large_rhs_threshold.unwrap_or(config.large_rhs_threshold);
    config.coefficient_ratio_threshold = args.ratio_threshold.unwrap_or(config.coefficient_ratio_threshold);
    if config.small_coefficient_threshold > config.large_coefficient_threshold {
        return Err(format!(
            "the small coefficient threshold ({}) must not exceed the large one ({})",
            config.small_coefficient_threshold, config.large_coefficient_threshold
        )
        .into());
    }

    let analysis = problem.analyze_with_config(&config);

    let mut writer = OutputWriter::new(args.output)?;

    match args.format {
        OutputFormat::Text => {
            if args.issues_only {
                if analysis.issues.is_empty() {
                    writeln!(writer, "No issues detected.")?;
                } else {
                    writeln!(writer, "Issues Found: {}", analysis.issues.len())?;
                    for issue in &analysis.issues {
                        writeln!(writer, "  {issue}")?;
                    }
                }
            } else {
                write!(writer, "{analysis}")?;
            }
        }
        #[cfg(feature = "serde")]
        OutputFormat::Json => {
            if args.issues_only {
                if args.pretty {
                    serde_json::to_writer_pretty(&mut writer, &analysis.issues)?;
                } else {
                    serde_json::to_writer(&mut writer, &analysis.issues)?;
                }
            } else if args.pretty {
                serde_json::to_writer_pretty(&mut writer, &analysis)?;
            } else {
                serde_json::to_writer(&mut writer, &analysis)?;
            }
            writeln!(writer)?;
        }
        #[cfg(feature = "serde")]
        OutputFormat::Yaml => {
            if args.issues_only {
                serde_norway::to_writer(&mut writer, &analysis.issues)?;
            } else {
                serde_norway::to_writer(&mut writer, &analysis)?;
            }
        }
    }

    writer.finish()?;
    let has_errors = analysis.issues.iter().any(|issue| issue.severity == IssueSeverity::Error);
    Ok(if has_errors { ExitCode::from(1) } else { ExitCode::SUCCESS })
}

/// Count variables by type, returning `(continuous, integer, binary)`.
fn count_variable_types(problem: &LpProblem) -> (usize, usize, usize) {
    let mut continuous = 0;
    let mut integer = 0;
    let mut binary = 0;

    for var in problem.variables.values() {
        match var.kind {
            VariableKind::Binary => binary += 1,
            // General is LP format's other integral declaration; both are
            // integer variables as far as the counts are concerned.
            // A semi-integer variable is integral wherever it is non-zero.
            VariableKind::Integer | VariableKind::General | VariableKind::SemiInteger => integer += 1,
            VariableKind::Continuous | VariableKind::SemiContinuous | VariableKind::Sos => continuous += 1,
        }
    }

    (continuous, integer, binary)
}

fn write_info_text<W: Write>(writer: &mut W, problem: &LpProblem, args: &InfoArgs) -> Result<(), BoxError> {
    writeln!(writer, "=== LP Problem Info ===")?;

    if let Some(name) = problem.name() {
        writeln!(writer, "Name: {name}")?;
    }
    writeln!(writer, "Sense: {}", problem.sense)?;
    writeln!(writer, "Objectives: {}", problem.objective_count())?;
    writeln!(writer, "Constraints: {}", problem.constraint_count())?;
    writeln!(writer, "Variables: {}", problem.variable_count())?;

    let (continuous_count, integer_count, binary_count) = count_variable_types(problem);

    writeln!(writer)?;
    writeln!(writer, "Variable Types:")?;
    writeln!(writer, "  Continuous: {continuous_count}")?;
    writeln!(writer, "  Integer: {integer_count}")?;
    writeln!(writer, "  Binary: {binary_count}")?;

    if args.objectives {
        writeln!(writer)?;
        writeln!(writer, "Objectives:")?;
        for (name_id, obj) in &problem.objectives {
            let name = problem.resolve(*name_id);
            writeln!(writer, "  {name}: {} terms", obj.coefficients.len())?;
        }
    }

    if args.constraints {
        writeln!(writer)?;
        writeln!(writer, "Constraints:")?;
        for (name_id, constr) in &problem.constraints {
            let name = problem.resolve(*name_id);
            match constr {
                Constraint::Standard { coefficients, operator, rhs, .. } => {
                    writeln!(writer, "  {name}: {} terms {operator} {rhs}", coefficients.len())?;
                }
                Constraint::SOS { sos_type, weights, .. } => {
                    writeln!(writer, "  {name}: {sos_type} with {} variables", weights.len())?;
                }
                Constraint::Quadratic { coefficients, quadratic, operator, rhs, .. } => {
                    writeln!(writer, "  {name}: {} terms + {} quadratic terms {operator} {rhs}", coefficients.len(), quadratic.len())?;
                }
                Constraint::General { resultant, function, .. } => {
                    let resultant = problem.resolve(*resultant);
                    writeln!(writer, "  {name}: {resultant} = {} of {} variables", function.keyword(), function.variables().len())?;
                }
                Constraint::Indicator { variable, active_value, coefficients, operator, rhs, .. } => {
                    let indicator = problem.resolve(*variable);
                    let value = u8::from(*active_value);
                    writeln!(writer, "  {name}: {indicator} = {value} -> {} terms {operator} {rhs}", coefficients.len())?;
                }
            }
        }
    }

    if args.variables {
        writeln!(writer)?;
        writeln!(writer, "Variables:")?;
        for (name_id, var) in &problem.variables {
            let name = problem.resolve(*name_id);
            writeln!(writer, "  {name}: {} {}", var.kind, var.bounds)?;
        }
    }

    Ok(())
}

/// Build the structured `info` output as a JSON value (also serialised as YAML).
#[cfg(feature = "serde")]
fn build_info_value(problem: &LpProblem, args: &InfoArgs) -> serde_json::Value {
    let (continuous, integer, binary) = count_variable_types(problem);

    let mut info = serde_json::json!({
        "name": problem.name(),
        "sense": problem.sense.to_string(),
        "objective_count": problem.objective_count(),
        "constraint_count": problem.constraint_count(),
        "variable_count": problem.variable_count(),
        "variable_types": { "continuous": continuous, "integer": integer, "binary": binary },
    });

    if args.objectives {
        info["objectives"] = problem
            .objectives
            .iter()
            .map(|(name_id, obj)| serde_json::json!({ "name": problem.resolve(*name_id), "term_count": obj.coefficients.len() }))
            .collect();
    }

    if args.constraints {
        info["constraints"] = problem
            .constraints
            .iter()
            .map(|(name_id, constr)| {
                let (constraint_type, details) = match constr {
                    Constraint::Standard { coefficients, operator, rhs, .. } => {
                        ("standard", format!("{} terms {operator} {rhs}", coefficients.len()))
                    }
                    Constraint::SOS { sos_type, weights, .. } => ("sos", format!("{sos_type} with {} variables", weights.len())),
                    Constraint::General { resultant, function, .. } => (
                        "general",
                        format!("{} = {} of {} variables", problem.resolve(*resultant), function.keyword(), function.variables().len()),
                    ),
                    Constraint::Quadratic { coefficients, quadratic, operator, rhs, .. } => {
                        ("quadratic", format!("{} terms + {} quadratic terms {operator} {rhs}", coefficients.len(), quadratic.len()))
                    }
                    Constraint::Indicator { variable, active_value, coefficients, operator, rhs, .. } => (
                        "indicator",
                        format!(
                            "{} = {} -> {} terms {operator} {rhs}",
                            problem.resolve(*variable),
                            u8::from(*active_value),
                            coefficients.len()
                        ),
                    ),
                };
                serde_json::json!({ "name": problem.resolve(*name_id), "constraint_type": constraint_type, "details": details })
            })
            .collect();
    }

    if args.variables {
        info["variables"] = problem
            .variables
            .iter()
            // Kind and bounds are emitted separately, matching the Python
            // binding's `variables` shape: the two are independent and no
            // single enum can carry both.
            .map(|(name_id, var)| {
                serde_json::json!({
                    "name": problem.resolve(*name_id),
                    "kind": var.kind.to_string(),
                    "lower": var.bounds.lower,
                    "upper": var.bounds.upper,
                })
            })
            .collect();
    }

    info
}

/// Apply each rename rule in turn, returning the canonical form of `name`.
///
/// This is the CLI's regex-based `--rename` normaliser; it is wrapped in a
/// closure and handed to the library diff engine as a [`lp_parser_rs::diff::Normaliser`],
/// keeping the `regex` dependency out of the core crate.
#[cfg(feature = "diff")]
fn apply_rename_rules(name: &str, rules: &[(regex::Regex, String)]) -> String {
    let mut s = name.to_string();
    for (re, rep) in rules {
        s = re.replace_all(&s, rep.as_str()).into_owned();
    }
    s
}

/// Render the diff in human-readable text form.
#[cfg(feature = "diff")]
fn write_diff_text(
    writer: &mut OutputWriter,
    args: &DiffArgs,
    p1: &LpProblem,
    p2: &LpProblem,
    diff: &LpDiff,
    rule_count: usize,
    tol: DiffTol,
) -> io::Result<()> {
    writeln!(writer, "=== LP Diff ===")?;
    writeln!(writer, "file1: {}", args.file1.display())?;
    writeln!(writer, "file2: {}", args.file2.display())?;
    writeln!(writer, "abs_tol: {}  rel_tol: {}  rename_rules: {rule_count}", tol.abs, tol.rel)?;
    writeln!(writer)?;
    writeln!(writer, "Sense: {:?} -> {:?}", p1.sense, p2.sense)?;
    writeln!(
        writer,
        "Counts: objectives {} -> {}, constraints {} -> {}, variables {} -> {}",
        p1.objective_count(),
        p2.objective_count(),
        p1.constraint_count(),
        p2.constraint_count(),
        p1.variable_count(),
        p2.variable_count()
    )?;
    writeln!(writer)?;

    let limit = 50usize;
    let fmt_list = |w: &mut OutputWriter, label: &str, items: &[String]| -> io::Result<()> {
        writeln!(w, "{label} ({}):", items.len())?;
        for name in items.iter().take(limit) {
            writeln!(w, "  {name}")?;
        }
        if items.len() > limit {
            writeln!(w, "  ... ({} more)", items.len() - limit)?;
        }
        Ok(())
    };

    fmt_list(writer, "Variables added", &diff.vars_added)?;
    fmt_list(writer, "Variables removed", &diff.vars_removed)?;
    writeln!(writer, "Variables with changed type ({}):", diff.vars_type_changed.len())?;
    for (n, a, b) in diff.vars_type_changed.iter().take(limit) {
        writeln!(writer, "  {n}: {a} -> {b}")?;
    }

    fmt_list(writer, "Constraints added", &diff.cons_added)?;
    fmt_list(writer, "Constraints removed", &diff.cons_removed)?;
    writeln!(writer, "Constraints modified ({}):", diff.cons_modified.len())?;
    for (n, changes) in diff.cons_modified.iter().take(limit) {
        writeln!(writer, "  {n}: {}", changes.join("; "))?;
    }
    if diff.cons_modified.len() > limit {
        writeln!(writer, "  ... ({} more)", diff.cons_modified.len() - limit)?;
    }

    fmt_list(writer, "Objectives added", &diff.objs_added)?;
    fmt_list(writer, "Objectives removed", &diff.objs_removed)?;
    writeln!(writer, "Objectives modified ({}):", diff.objs_modified.len())?;
    for (n, changes) in diff.objs_modified.iter().take(limit) {
        writeln!(writer, "  {n}: {}", changes.join("; "))?;
    }

    Ok(())
}

/// Build the JSON/YAML representation of the diff.
#[cfg(all(feature = "diff", feature = "serde"))]
fn build_diff_json(args: &DiffArgs, p1: &LpProblem, p2: &LpProblem, diff: &LpDiff, rule_count: usize, tol: DiffTol) -> serde_json::Value {
    serde_json::json!({
        "file1": args.file1.display().to_string(),
        "file2": args.file2.display().to_string(),
        "abs_tol": tol.abs,
        "rel_tol": tol.rel,
        "rename_rule_count": rule_count,
        "sense_changed": diff.sense_changed,
        "counts": {
            "objectives": [p1.objective_count(), p2.objective_count()],
            "constraints": [p1.constraint_count(), p2.constraint_count()],
            "variables": [p1.variable_count(), p2.variable_count()],
        },
        "variables_added": diff.vars_added,
        "variables_removed": diff.vars_removed,
        "variables_type_changed": diff.vars_type_changed,
        "constraints_added": diff.cons_added,
        "constraints_removed": diff.cons_removed,
        "constraints_modified": diff.cons_modified,
        "objectives_added": diff.objs_added,
        "objectives_removed": diff.objs_removed,
        "objectives_modified": diff.objs_modified,
    })
}

/// Returns `ExitCode` 0 when the problems match, 1 when differences were found
/// (the GNU `diff` convention, so CI can gate on unexpected model changes).
#[cfg(feature = "diff")]
fn cmd_diff(args: &DiffArgs, verbose: bool, options: settings::Options) -> Result<ExitCode, BoxError> {
    let loaded = settings::load(options, Some(&args.file1))?;
    let configured = loaded.config.diff();
    // Rename rules arrive as a flat list of PATTERN REPLACEMENT pairs; any on the
    // command line replace those from a configuration file.
    if !args.rename.len().is_multiple_of(2) {
        return Err("--rename requires pairs of PATTERN REPLACEMENT".into());
    }
    let pairs: Vec<(String, String)> = if args.rename.is_empty() {
        configured.rename
    } else {
        args.rename.as_chunks::<2>().0.iter().map(|pair| (pair[0].clone(), pair[1].clone())).collect()
    };
    let rules: Vec<(regex::Regex, String)> = pairs
        .into_iter()
        .map(|(pattern, replacement)| {
            regex::Regex::new(&pattern)
                .map(|regex| (regex, replacement))
                .map_err(|error| BoxError::from(format!("invalid rename pattern '{pattern}': {error}")))
        })
        .collect::<Result<_, _>>()?;

    let tol = DiffTol::new(args.abs_tol.unwrap_or(configured.abs_tol), args.rel_tol.unwrap_or(configured.rel_tol))?;

    if verbose {
        eprintln!("Diffing {} vs {}", args.file1.display(), args.file2.display());
        eprintln!("abs_tol={} rel_tol={} rename_rules={}", tol.abs, tol.rel, rules.len());
        for line in settings::describe_active(&loaded.config, &loaded.sources) {
            eprintln!("config: {line}");
        }
    }

    let p1 = read_problem(&args.file1)?;
    let p2 = read_problem(&args.file2)?;

    // Hand the CLI's regex rename rules to the library engine as a normaliser
    // closure, keeping `regex` out of the core crate.
    let normalise = |name: &str| apply_rename_rules(name, &rules);
    let options = DiffOptions { tol, normalise: Some(&normalise) };
    let diff = p1.diff(&p2, &options);

    let mut writer = OutputWriter::new(args.output.clone())?;
    match args.format {
        OutputFormat::Text => write_diff_text(&mut writer, args, &p1, &p2, &diff, rules.len(), tol)?,
        #[cfg(feature = "serde")]
        OutputFormat::Json | OutputFormat::Yaml => {
            let summary = build_diff_json(args, &p1, &p2, &diff, rules.len(), tol);
            match args.format {
                OutputFormat::Json => {
                    if args.pretty {
                        serde_json::to_writer_pretty(&mut writer, &summary)?;
                    } else {
                        serde_json::to_writer(&mut writer, &summary)?;
                    }
                    writeln!(writer)?;
                }
                OutputFormat::Yaml => serde_norway::to_writer(&mut writer, &summary)?,
                OutputFormat::Text => unreachable!(),
            }
        }
    }

    writer.finish()?;
    Ok(if diff.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(1) })
}

/// Read and parse `path`: as MPS if it has a `.mps` extension
/// (case-insensitive), otherwise as LP. Every subcommand reads its input
/// through this, so each accepts either format.
fn read_problem(path: &std::path::Path) -> Result<LpProblem, BoxError> {
    let content = parse_file(path)?;
    let problem = LpProblem::parse_for_path(&content, path)?;
    for warning in &problem.parse_warnings {
        eprintln!("Warning: {warning}");
    }
    Ok(problem)
}

fn cmd_convert(args: ConvertArgs, verbose: bool, quiet: bool) -> Result<(), BoxError> {
    use lp_parser_rs::mps::writer::{MpsWriterOptions, write_mps_string_with_options};
    use lp_parser_rs::writer::{LpWriterOptions, write_lp_string_with_warnings};

    let problem = read_problem(&args.file)?;

    if verbose {
        eprintln!("Converting file: {}", args.file.display());
    }

    match args.format {
        ConvertFormat::Lp => {
            let options = LpWriterOptions {
                include_problem_name: !args.no_problem_name,
                max_line_length: args.max_line_length,
                decimal_precision: args.precision,
                include_section_spacing: !args.compact,
            };
            let (output, warnings) = write_lp_string_with_warnings(&problem, &options)?;
            if !quiet {
                for warning in &warnings {
                    eprintln!("Warning: {warning}");
                }
            }

            let mut writer = OutputWriter::new(args.output)?;
            write!(writer, "{output}")?;
            writer.finish()?;
        }
        ConvertFormat::Mps => {
            let options = MpsWriterOptions { decimal_precision: args.precision, ..MpsWriterOptions::default() };
            let output = write_mps_string_with_options(&problem, &options)?;

            let mut writer = OutputWriter::new(args.output)?;
            write!(writer, "{output}")?;
            writer.finish()?;
        }
        #[cfg(feature = "csv")]
        ConvertFormat::Csv => {
            let dir = args.output.ok_or("CSV output requires --output directory")?;
            if !dir.exists() {
                fs::create_dir_all(&dir)?;
            }
            problem.to_csv(&dir)?;

            if !quiet {
                eprintln!("CSV files written to: {}", dir.display());
            }
        }
        #[cfg(feature = "serde")]
        ConvertFormat::Json => {
            let mut writer = OutputWriter::new(args.output)?;
            if args.pretty {
                serde_json::to_writer_pretty(&mut writer, &problem)?;
            } else {
                serde_json::to_writer(&mut writer, &problem)?;
            }
            writeln!(writer)?;
            writer.finish()?;
        }
        #[cfg(feature = "serde")]
        ConvertFormat::Yaml => {
            let mut writer = OutputWriter::new(args.output)?;
            serde_norway::to_writer(&mut writer, &problem)?;
            writer.finish()?;
        }
    }

    Ok(())
}

/// Map a solver [`Status`](lp_solvers::solvers::Status) to its serialised string form.
#[cfg(all(feature = "lp-solvers", feature = "serde"))]
const fn solve_status_str(status: &lp_solvers::solvers::Status) -> &'static str {
    use lp_solvers::solvers::Status;
    match status {
        Status::Optimal => "optimal",
        Status::SubOptimal => "suboptimal",
        Status::Infeasible => "infeasible",
        Status::Unbounded => "unbounded",
        Status::NotSolved => "not_solved",
        Status::TimeLimit => "time_limit",
        Status::MipGap => "mip_gap",
    }
}

#[cfg(feature = "lp-solvers")]
fn cmd_solve(args: SolveArgs, verbose: bool, quiet: bool) -> Result<(), BoxError> {
    use lp_parser_rs::compat::lp_solvers::LpSolversCompat;
    use lp_solvers::solvers::{CbcSolver, GlpkSolver, SolverTrait, Status};

    let problem = read_problem(&args.file)?;

    if verbose {
        eprintln!("Loading problem: {}", args.file.display());
    }

    let compat = LpSolversCompat::try_new(&problem)?;

    // Print warnings
    for warning in compat.warnings() {
        if !quiet {
            eprintln!("Warning: {warning}");
        }
    }

    if verbose {
        eprintln!("Solving with {:?}...", args.solver);
    }

    let solution = match args.solver {
        Solver::Cbc => {
            let solver = CbcSolver::new();
            solver.run(&compat)?
        }
        Solver::Glpk => {
            let solver = GlpkSolver::new();
            solver.run(&compat)?
        }
    };

    let mut writer = OutputWriter::new(args.output)?;

    match args.format {
        OutputFormat::Text => {
            writeln!(writer, "=== Solution ===")?;
            writeln!(writer, "Status: {:?}", solution.status)?;
            match solution.status {
                Status::Optimal | Status::SubOptimal => {
                    writeln!(writer)?;
                    writeln!(writer, "Variables:")?;
                    for (name, value) in &solution.results {
                        writeln!(writer, "  {name} = {value}")?;
                    }
                }
                Status::TimeLimit | Status::MipGap | Status::Infeasible | Status::Unbounded | Status::NotSolved => {}
            }
        }
        #[cfg(feature = "serde")]
        OutputFormat::Json => {
            let solution_json = serde_json::json!({
                "status": solve_status_str(&solution.status),
                "variables": solution.results
            });
            if args.pretty {
                serde_json::to_writer_pretty(&mut writer, &solution_json)?;
            } else {
                serde_json::to_writer(&mut writer, &solution_json)?;
            }
            writeln!(writer)?;
        }
        #[cfg(feature = "serde")]
        OutputFormat::Yaml => {
            let solution_yaml = serde_json::json!({
                "status": solve_status_str(&solution.status),
                "variables": solution.results
            });
            serde_norway::to_writer(&mut writer, &solution_yaml)?;
        }
    }

    writer.finish()?;
    Ok(())
}

enum OutputWriter {
    Stdout(Stdout),
    File(io::BufWriter<fs::File>),
}

impl OutputWriter {
    fn new(path: Option<PathBuf>) -> io::Result<Self> {
        match path {
            Some(p) => Ok(Self::File(io::BufWriter::new(fs::File::create(p)?))),
            None => Ok(Self::Stdout(io::stdout())),
        }
    }

    /// Flush buffered output. Call this once writing is done: dropping a
    /// `BufWriter` flushes too, but silently discards any error.
    fn finish(mut self) -> io::Result<()> {
        self.flush()
    }
}

impl Write for OutputWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Stdout(s) => s.write(buf),
            Self::File(f) => f.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Stdout(s) => s.flush(),
            Self::File(f) => f.flush(),
        }
    }
}

/// Exit codes follow the GNU `diff` convention: 0 success (no differences /
/// no error-severity issues), 1 differences or analysis errors found, 2 failure.
fn main() -> ExitCode {
    let cli = Cli::parse();
    let config = settings::Options { disabled: cli.no_config, quiet: cli.quiet };

    let result = match cli.command {
        Commands::Parse(args) => cmd_parse(args, cli.verbose).map(|()| ExitCode::SUCCESS),
        Commands::Info(args) => cmd_info(&args, cli.verbose).map(|()| ExitCode::SUCCESS),
        Commands::Analyze(args) => cmd_analyze(args, cli.verbose, config),
        Commands::Diagnostics(args) => diagnostics::cmd_diagnostics(&args, cli.verbose, config),
        Commands::Config(args) => settings::cmd_config(&args, config),
        #[cfg(feature = "diff")]
        Commands::Diff(args) => cmd_diff(&args, cli.verbose, config),
        Commands::Convert(args) => cmd_convert(args, cli.verbose, cli.quiet).map(|()| ExitCode::SUCCESS),
        #[cfg(feature = "lp-solvers")]
        Commands::Solve(args) => cmd_solve(args, cli.verbose, cli.quiet).map(|()| ExitCode::SUCCESS),
    };

    result.unwrap_or_else(|error| {
        eprintln!("Error: {error}");
        ExitCode::from(2)
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::read_problem;

    #[test]
    fn read_problem_picks_the_parser_by_extension() {
        let resources = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mps = read_problem(&resources.join("enlight4.mps")).expect("an .mps file must be read as MPS");
        assert_eq!(mps.name(), Some("enlight4"));
        let lp = read_problem(&resources.join("afiro.lp")).expect("an .lp file must be read as LP");
        assert!(lp.constraint_count() > 0);
    }
}
