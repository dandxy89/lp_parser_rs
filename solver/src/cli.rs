//! Human-friendly `lp-highs` subcommands that wrap the protocol and query code,
//! so a person or an agent can work from a file path instead of a hand-built
//! JSON request.
//!
//! Exit codes match the protocol commands: 0 when a result was written (an
//! infeasible or unbounded model included), 2 for usage, input and unsupported
//! model errors, 1 for internal or solver failure, 130 when interrupted.

// Report text is built a line at a time; an allocation per line is irrelevant here.
#![allow(clippy::format_push_string)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use clap::{Args, Parser, Subcommand, ValueEnum};
use lp_highs::protocol::{
    ErrorKind, Format, Infeasibility, Mode, Presolve, ProbeOutcome, SolveOptions, SolveOutcome, SolveRequest, SolveResponse,
};
use lp_highs::{presolve, query, run_request_with};
use lp_parser_rs::problem::LpProblem;
use serde_json::{Value, json};

use crate::exit;

/// Most variables and rows the text report lists before pointing at `--format json`.
const TEXT_LIST_LIMIT: usize = 50;

#[derive(Parser)]
#[command(name = "lp-highs", version, about = "Solve, probe and diagnose LP and MPS models with HiGHS")]
#[command(after_help = "Bare `lp-highs solve` (no arguments) and `lp-highs info` speak the JSON helper protocol used by editors.")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    /// Read no configuration file (`.lp.toml`, the user file and `LP_CONFIG` are all skipped)
    #[arg(long, global = true)]
    pub no_config: bool,
}

#[derive(Subcommand)]
pub enum Command {
    /// Print one JSON object describing the helper (protocol use)
    Info,
    /// Solve a model and report status, objective, solution, duals and any infeasibility diagnosis
    Solve(SolveArgs),
    /// Triage a MIP at its root: relaxation, presolve, cuts, heuristics, and likely causes of a slow solve
    Probe(ProbeArgs),
    /// Explain an infeasible model: the minimal conflicting rows (IIS) or the cheapest rows to relax
    Diagnose(CommonArgs),
    /// Find an irreducible infeasible subsystem (integrality is relaxed)
    Iis(QueryArgs),
    /// Cost and row-activity ranging from the optimal basis (integrality is relaxed)
    Ranging(QueryArgs),
    /// Find the ray along which an unbounded model improves without limit (integrality is relaxed)
    Ray(QueryArgs),
    /// Report what `HiGHS` presolve removes, by name
    Presolve(QueryArgs),
}

#[derive(Clone, Copy, ValueEnum, Default)]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
}

#[derive(Args)]
pub struct QueryArgs {
    /// LP or MPS file (`.mps` extension reads MPS, anything else LP)
    pub file: PathBuf,
    /// Output format
    #[arg(short, long, value_enum, default_value = "text")]
    pub format: OutputFormat,
    /// Pretty-print JSON
    #[arg(long)]
    pub pretty: bool,
}

#[derive(Args)]
pub struct CommonArgs {
    #[command(flatten)]
    pub query: QueryArgs,
    /// Wall-clock limit in seconds (default: `[solver] time_limit` from a configuration file, else none)
    #[arg(long)]
    pub time_limit: Option<f64>,
    /// `HiGHS` options file (`key = value` per line, as `highs.opt`); flags win over the file.
    /// Replaces `[solver] options_file` from a configuration file
    #[arg(long, value_name = "FILE")]
    pub options: Option<PathBuf>,
}

#[derive(Args)]
pub struct SolveArgs {
    #[command(flatten)]
    pub common: CommonArgs,
    /// Relative MIP gap at which to stop
    #[arg(long)]
    pub mip_rel_gap: Option<f64>,
    /// Presolve setting
    #[arg(long, value_enum)]
    pub presolve: Option<Presolve>,
    /// Solver threads
    #[arg(long)]
    pub threads: Option<u32>,
    /// Branch-and-bound node limit
    #[arg(long)]
    pub mip_max_nodes: Option<u32>,
    /// Skip the infeasibility diagnosis normally run on an infeasible model
    #[arg(long)]
    pub no_diagnose: bool,
    /// Include the `HiGHS` log in the result
    #[arg(long)]
    pub log: bool,
}

#[derive(Args)]
pub struct ProbeArgs {
    #[command(flatten)]
    pub common: CommonArgs,
    /// Nodes of branch-and-bound to search after the root (0, the default, probes the root alone)
    #[arg(long)]
    pub max_nodes: Option<u32>,
    /// Presolve setting
    #[arg(long, value_enum)]
    pub presolve: Option<Presolve>,
    /// Solver threads
    #[arg(long)]
    pub threads: Option<u32>,
}

/// A fatal error with the exit code to report it under.
#[derive(Debug)]
struct Failure {
    code: u8,
    message: String,
}

impl Failure {
    fn usage(message: impl Into<String>) -> Self {
        Self { code: exit::USAGE, message: message.into() }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self { code: exit::INTERNAL, message: message.into() }
    }
}

type Outcome = Result<ExitCode, Failure>;

/// Run a parsed command.
pub fn run(cli: Cli) -> ExitCode {
    let cancel = Arc::new(AtomicBool::new(false));
    let no_config = cli.no_config;
    let result = match cli.command {
        // `info` is intercepted before parsing; it is listed only for `--help`.
        Command::Info => Err(Failure::internal("`info` is handled before argument parsing")),
        Command::Solve(args) => {
            install_sigint(&cancel).and_then(|()| solve(&args, &Configured::load(no_config, &args.common.query.file)?, &cancel))
        }
        Command::Probe(args) => {
            install_sigint(&cancel).and_then(|()| probe(&args, &Configured::load(no_config, &args.common.query.file)?, &cancel))
        }
        Command::Diagnose(args) => {
            install_sigint(&cancel).and_then(|()| diagnose(&args, &Configured::load(no_config, &args.query.file)?, &cancel))
        }
        Command::Iis(args) => iis(&args),
        Command::Ranging(args) => ranging(&args),
        Command::Ray(args) => ray(&args),
        Command::Presolve(args) => presolve_report(&args),
    };
    match result {
        Ok(code) => code,
        Err(failure) => {
            eprintln!("lp-highs: {}", failure.message);
            ExitCode::from(failure.code)
        }
    }
}

/// Make the first Ctrl-C set `cancel` so a running solve stops cleanly and
/// still reports, and a second one exit at once: a phase that never polls
/// `cancel` (building, extraction, a long presolve) cannot otherwise be stopped.
#[cfg(unix)]
fn install_sigint(cancel: &Arc<AtomicBool>) -> Result<(), Failure> {
    let failed = |error: std::io::Error| Failure::internal(format!("cannot install the SIGINT handler: {error}"));
    // Registered first, so the first signal still finds the flag clear and only the second one exits.
    signal_hook::flag::register_conditional_shutdown(signal_hook::consts::SIGINT, i32::from(exit::INTERRUPTED), Arc::clone(cancel))
        .map_err(failed)?;
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(cancel)).map(|_| ()).map_err(failed)
}

/// Elsewhere Ctrl-C keeps its default behaviour and ends the process.
#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn install_sigint(_cancel: &Arc<AtomicBool>) -> Result<(), Failure> {
    Ok(())
}

fn interrupted(cancel: &AtomicBool) -> bool {
    cancel.load(Ordering::SeqCst)
}

fn format_of(path: &Path) -> Format {
    if LpProblem::is_mps_path(path) { Format::Mps } else { Format::Lp }
}

fn read_text(path: &Path) -> Result<String, Failure> {
    std::fs::read_to_string(path).map_err(|error| Failure::usage(format!("cannot read {}: {error}", path.display())))
}

fn read_problem(path: &Path) -> Result<LpProblem, Failure> {
    let text = read_text(path)?;
    let problem =
        LpProblem::parse_for_path(&text, path).map_err(|error| Failure::usage(format!("cannot parse {}: {error}", path.display())))?;
    for warning in &problem.parse_warnings {
        eprintln!("Warning: {warning}");
    }
    if problem.variables.is_empty() {
        return Err(Failure::usage("the model has no variables"));
    }
    Ok(problem)
}

fn print_json(value: &Value, pretty: bool) -> Result<(), Failure> {
    let text = if pretty { serde_json::to_string_pretty(value) } else { serde_json::to_string(value) }
        .map_err(|error| Failure::internal(format!("cannot serialise the result: {error}")))?;
    writeln!(std::io::stdout().lock(), "{text}").map_err(|error| Failure::internal(format!("cannot write the result: {error}")))
}

fn print_text(text: &str) -> Result<(), Failure> {
    write!(std::io::stdout().lock(), "{text}").map_err(|error| Failure::internal(format!("cannot write the result: {error}")))
}

/// The `[solver]` settings from configuration files, with where each option came from.
struct Configured {
    settings: lp_parser_rs::config::SolverSettings,
    /// `(key, value, origin)` for each `[solver.options]` entry.
    options: Vec<(String, String, String)>,
}

impl Configured {
    /// Load the files that apply to a model at `model`, printing warnings to stderr.
    fn load(no_config: bool, model: &Path) -> Result<Self, Failure> {
        let start = lp_parser_rs::config::model_dir(model);
        let loaded = lp_parser_rs::config::load(&lp_parser_rs::config::LoadOptions::from_process(Some(&start), no_config))
            .map_err(|error| Failure::usage(error.to_string()))?;
        for warning in &loaded.warnings {
            eprintln!("lp-highs: warning: {warning}");
        }
        let settings = loaded.config.solver();
        let options = settings
            .options
            .iter()
            .map(|(key, value)| {
                (key.clone(), value.clone(), loaded.sources.get(&format!("{}{key}", lp_parser_rs::config::OPTIONS_PREFIX)).to_string())
            })
            .collect();
        Ok(Self { settings, options })
    }
}

/// Typed options from the flags, with `--options` (or the configured file, then
/// `[solver.options]`) filling what the flags leave unset, in that order of precedence.
/// Returns the typed options and the remaining keys, which only a solve can apply.
fn load_options(common: &CommonArgs, configured: &Configured, probe: bool) -> Result<(SolveOptions, Vec<(String, String)>), Failure> {
    let mut options = SolveOptions { time_limit: common.time_limit, ..SolveOptions::default() };
    let mut extra = Vec::new();

    // `(key, value, origin)`; a later entry replaces an earlier one with the same key.
    let mut pairs: Vec<(String, String, String)> = configured.options.clone();
    // The probe-specific limit beats any configured general one, whichever configured source names it;
    // only the flag and an explicit `--options` file are more specific still.
    let probe_limit_configured = probe && configured.settings.probe_time_limit.is_some();
    if probe_limit_configured {
        pairs.retain(|(key, _, _)| key != "time_limit");
    }
    let file = common.options.as_ref().or(configured.settings.options_file.as_ref());
    let text = file.map(|path| read_text(path)).transpose()?.unwrap_or_default();
    let origin = file.map_or_else(String::new, |path| path.display().to_string());
    for (key, value) in lp_highs::solve::parse_all_options(&text) {
        if probe_limit_configured && common.options.is_none() && key == "time_limit" {
            continue;
        }
        pairs.retain(|(existing, _, _)| existing != key);
        pairs.push((key.to_owned(), value.to_owned(), origin.clone()));
    }
    for (key, value, origin) in &pairs {
        let (key, value) = (key.as_str(), value.as_str());
        // Whatever file or flag named it, a solve never reads or writes a file on an option's say-so.
        if lp_highs::solve::is_reserved_option(key) {
            eprintln!("lp-highs: warning: {origin}: ignoring `{key}`, which names a file or the solver log");
            continue;
        }
        let bad = |what: &str| Failure::usage(format!("{origin}: '{key} = {value}' is not {what}"));
        match key {
            "time_limit" if options.time_limit.is_none() => options.time_limit = Some(value.parse().map_err(|_| bad("a number"))?),
            "mip_rel_gap" => options.mip_rel_gap = Some(value.parse().map_err(|_| bad("a number"))?),
            "threads" => options.threads = Some(value.parse().map_err(|_| bad("a whole number"))?),
            "mip_max_nodes" => options.mip_max_nodes = Some(value.parse().map_err(|_| bad("a whole number"))?),
            "presolve" => {
                options.presolve = Some(match value {
                    "on" => Presolve::On,
                    "off" => Presolve::Off,
                    "choose" => Presolve::Choose,
                    _ => return Err(bad("on, off or choose")),
                });
            }
            "time_limit" => {}
            _ => extra.push((key.to_owned(), value.to_owned())),
        }
    }
    if options.time_limit.is_none() {
        let configured_limit =
            if probe { configured.settings.probe_time_limit.or(configured.settings.time_limit) } else { configured.settings.time_limit };
        options.time_limit = configured_limit;
    }
    Ok((options, extra))
}

/// The exit code a failed response maps to.
fn failure_of(response: &SolveResponse) -> Failure {
    let error = response.error.as_ref();
    let message = error.map_or_else(|| "the solver returned neither a result nor an error".to_owned(), |error| error.message.clone());
    match error.map(|error| error.kind) {
        Some(ErrorKind::SolverFailed) | None => Failure::internal(message),
        Some(ErrorKind::ParseError | ErrorKind::UnsupportedModel | ErrorKind::Protocol) => Failure::usage(message),
    }
}

fn run_model(
    common: &CommonArgs,
    options: SolveOptions,
    extra: &[(String, String)],
    mode: Mode,
    diagnose: bool,
    include_log: bool,
    cancel: &AtomicBool,
) -> Result<SolveResponse, Failure> {
    let path = &common.query.file;
    let mut request = SolveRequest::new(format_of(path), read_text(path)?);
    request.mode = mode;
    request.options = options;
    request.diagnose = if diagnose { lp_highs::protocol::Diagnose::Auto } else { lp_highs::protocol::Diagnose::Never };
    request.include_log = include_log;
    // Progress is for editors; a file-based run reports only its result.
    let response = run_request_with(&request, extra, cancel, |_| {});
    if response.ok {
        return Ok(response);
    }
    // A probe stopped by Ctrl-C comes back as a failure; it is an interruption, not a solver fault.
    if interrupted(cancel) {
        return Err(Failure { code: exit::INTERRUPTED, message: "interrupted".to_owned() });
    }
    Err(failure_of(&response))
}

fn finish(cancel: &AtomicBool) -> ExitCode {
    if interrupted(cancel) { ExitCode::from(exit::INTERRUPTED) } else { ExitCode::SUCCESS }
}

fn solve(args: &SolveArgs, configured: &Configured, cancel: &AtomicBool) -> Outcome {
    let (mut options, extra) = load_options(&args.common, configured, false)?;
    options.mip_rel_gap = args.mip_rel_gap.or(options.mip_rel_gap);
    options.presolve = args.presolve.or(options.presolve);
    options.threads = args.threads.or(options.threads);
    options.mip_max_nodes = args.mip_max_nodes.or(options.mip_max_nodes);
    let response = run_model(&args.common, options, &extra, Mode::Solve, !args.no_diagnose, args.log, cancel)?;
    let outcome = response.result.ok_or_else(|| Failure::internal("the response carried no solve result"))?;
    match args.common.query.format {
        OutputFormat::Json => print_json(&to_value(&outcome)?, args.common.query.pretty)?,
        OutputFormat::Text => print_text(&solve_text(&outcome))?,
    }
    Ok(finish(cancel))
}

fn probe(args: &ProbeArgs, configured: &Configured, cancel: &AtomicBool) -> Outcome {
    let (mut options, extra) = load_options(&args.common, configured, true)?;
    // A probe honours only the typed options below; say what it drops rather than fail or ignore it silently.
    if !extra.is_empty() {
        let keys: Vec<&str> = extra.iter().map(|(key, _)| key.as_str()).collect();
        eprintln!("lp-highs: warning: a probe ignores the option(s) {}", keys.join(", "));
    }
    if options.mip_rel_gap.take().is_some() {
        eprintln!("lp-highs: warning: a probe ignores mip_rel_gap");
    }
    // The search budget is the probe's own flag: a solve's `mip_max_nodes` is not inherited.
    if options.mip_max_nodes.is_some() {
        eprintln!("lp-highs: warning: a probe ignores mip_max_nodes; use --max-nodes");
    }
    options.mip_max_nodes = Some(args.max_nodes.unwrap_or(0));
    options.presolve = args.presolve.or(options.presolve);
    options.threads = args.threads.or(options.threads);
    let response = run_model(&args.common, options, &[], Mode::Probe, false, false, cancel)?;
    let outcome = response.probe.ok_or_else(|| Failure::internal("the response carried no probe result"))?;
    match args.common.query.format {
        OutputFormat::Json => print_json(&to_value(&outcome)?, args.common.query.pretty)?,
        OutputFormat::Text => print_text(&probe_text(&outcome))?,
    }
    Ok(finish(cancel))
}

fn diagnose(args: &CommonArgs, configured: &Configured, cancel: &AtomicBool) -> Outcome {
    let (options, extra) = load_options(args, configured, false)?;
    let response = run_model(args, options, &extra, Mode::Solve, true, false, cancel)?;
    let outcome = response.result.ok_or_else(|| Failure::internal("the response carried no solve result"))?;
    match args.query.format {
        OutputFormat::Json => {
            let value = json!({
                "status": outcome.status,
                "infeasibility": to_value(&outcome.infeasibility)?,
            });
            print_json(&value, args.query.pretty)?;
        }
        OutputFormat::Text => {
            let mut text = format!("Status: {}\n", outcome.status);
            match &outcome.infeasibility {
                Some(infeasibility) => text.push_str(&infeasibility_text(infeasibility)),
                None => text.push_str("No infeasibility diagnosis: the model did not solve to Infeasible.\n"),
            }
            print_text(&text)?;
        }
    }
    Ok(finish(cancel))
}

fn to_value<T: serde::Serialize>(value: &T) -> Result<Value, Failure> {
    serde_json::to_value(value).map_err(|error| Failure::internal(format!("cannot serialise the result: {error}")))
}

/// A float for JSON, with an infinite bound as `null`.
fn number(value: f64) -> Value {
    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
}

fn millis(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn iis(args: &QueryArgs) -> Outcome {
    let problem = read_problem(&args.file)?;
    let result = query::iis(&problem).map_err(Failure::usage)?;
    match args.format {
        OutputFormat::Json => {
            let pairs = |items: &[(String, &'static str)]| -> Vec<Value> {
                items.iter().map(|(name, bound)| json!({"name": name, "bound": bound})).collect()
            };
            print_json(
                &json!({
                    "status": result.status,
                    "empty": result.is_empty(),
                    "rows": pairs(&result.rows),
                    "columns": pairs(&result.cols),
                    "relaxedIntegrality": result.relaxed_integrality,
                    "skippedSos": result.skipped_sos,
                    "durationMs": millis(result.duration),
                }),
                args.pretty,
            )?;
        }
        OutputFormat::Text => {
            let mut text = format!("Status: {}\n", result.status);
            if result.is_empty() {
                text.push_str("No irreducible infeasible subsystem found.\n");
            } else {
                text.push_str("Conflicting rows and bounds (no proper subset is infeasible):\n");
                for (name, bound) in &result.rows {
                    text.push_str(&format!("  row {name} ({bound})\n"));
                }
                for (name, bound) in &result.cols {
                    text.push_str(&format!("  bound of {name} ({bound})\n"));
                }
            }
            note_relaxation(&mut text, result.relaxed_integrality, result.skipped_sos);
            print_text(&text)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn note_relaxation(text: &mut String, relaxed: usize, skipped_sos: usize) {
    if relaxed > 0 {
        text.push_str(&format!("Note: integrality of {relaxed} column(s) was dropped to answer this as an LP question.\n"));
    }
    if skipped_sos > 0 {
        text.push_str(&format!("Note: {skipped_sos} SOS set(s) could not be represented and were left out.\n"));
    }
}

fn ranging(args: &QueryArgs) -> Outcome {
    let problem = read_problem(&args.file)?;
    let result = query::ranging(&problem).map_err(Failure::usage)?;
    let entry = |entry: &query::RangeEntry| {
        json!({
            "name": entry.name,
            "current": number(entry.current),
            "down": number(entry.down),
            "downObjective": number(entry.down_objective),
            "up": number(entry.up),
            "upObjective": number(entry.up_objective),
            "containsCurrent": entry.contains_current(),
        })
    };
    match args.format {
        OutputFormat::Json => print_json(
            &json!({
                "objectiveValue": result.objective_value.map(number),
                "costs": result.costs.iter().map(entry).collect::<Vec<_>>(),
                "rows": result.rows.iter().map(entry).collect::<Vec<_>>(),
                "relaxedIntegrality": result.relaxed_integrality,
                "skippedSos": result.skipped_sos,
                "durationMs": millis(result.duration),
            }),
            args.pretty,
        )?,
        OutputFormat::Text => {
            let mut text = String::new();
            if let Some(objective) = result.objective_value {
                text.push_str(&format!("Objective: {objective}\n"));
            }
            text.push_str("Objective coefficient ranges (basis unchanged within [down, up]):\n");
            push_ranges(&mut text, &result.costs);
            text.push_str("Row activity ranges:\n");
            push_ranges(&mut text, &result.rows);
            note_relaxation(&mut text, result.relaxed_integrality, result.skipped_sos);
            print_text(&text)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn push_ranges(text: &mut String, entries: &[query::RangeEntry]) {
    for entry in entries.iter().take(TEXT_LIST_LIMIT) {
        text.push_str(&format!("  {}: current {} in [{}, {}]\n", entry.name, entry.current, entry.down, entry.up));
    }
    if entries.len() > TEXT_LIST_LIMIT {
        text.push_str(&format!("  ... {} more (use --format json)\n", entries.len() - TEXT_LIST_LIMIT));
    }
}

fn ray(args: &QueryArgs) -> Outcome {
    let problem = read_problem(&args.file)?;
    let result = query::unbounded_ray(&problem).map_err(Failure::usage)?;
    match args.format {
        OutputFormat::Json => print_json(
            &json!({
                "status": result.status,
                "unbounded": result.is_unbounded(),
                "objectiveRate": number(result.objective_rate),
                "directions": result.directions.iter().map(|d| json!({
                    "name": d.name, "ray": number(d.ray), "cost": number(d.cost), "lower": number(d.lower), "upper": number(d.upper),
                })).collect::<Vec<_>>(),
                "suspects": result.suspects.iter().map(|s| json!({"name": s.name, "cost": number(s.cost), "direction": s.direction})).collect::<Vec<_>>(),
                "relaxedIntegrality": result.relaxed_integrality,
                "skippedSos": result.skipped_sos,
                "durationMs": millis(result.duration),
            }),
            args.pretty,
        )?,
        OutputFormat::Text => {
            let mut text = format!("Status: {}\n", result.status);
            if result.is_unbounded() {
                text.push_str(&format!("Objective improves by {} per unit along the ray:\n", result.objective_rate));
                for entry in &result.directions {
                    text.push_str(&format!(
                        "  {} moves {} (cost {}, bounds [{}, {}])\n",
                        entry.name, entry.ray, entry.cost, entry.lower, entry.upper
                    ));
                }
                if result.directions.is_empty() && !result.suspects.is_empty() {
                    text.push_str("No ray was returned; candidates by inspection (not a proof):\n");
                    for suspect in &result.suspects {
                        text.push_str(&format!(
                            "  {} (cost {}) is pushed {} without a bound\n",
                            suspect.name, suspect.cost, suspect.direction
                        ));
                    }
                }
            } else {
                text.push_str("The model is not unbounded.\n");
            }
            note_relaxation(&mut text, result.relaxed_integrality, result.skipped_sos);
            print_text(&text)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn presolve_report(args: &QueryArgs) -> Outcome {
    let problem = read_problem(&args.file)?;
    let report = presolve::highs_presolve(&problem).map_err(Failure::usage)?;
    match args.format {
        OutputFormat::Json => print_json(
            &json!({
                "rowsBefore": report.rows_before,
                "rowsAfter": report.rows_after,
                "colsBefore": report.cols_before,
                "colsAfter": report.cols_after,
                "nnzAfter": report.nnz_after,
                "removedRows": report.removed_rows,
                "removedCols": report.removed_cols,
                "infeasible": report.infeasible,
                "skippedSos": report.skipped_sos,
                "durationMs": millis(report.duration),
            }),
            args.pretty,
        )?,
        OutputFormat::Text => {
            let mut text = format!(
                "Rows {} -> {}, columns {} -> {}, non-zeros left {}\n",
                report.rows_before, report.rows_after, report.cols_before, report.cols_after, report.nnz_after
            );
            if report.infeasible {
                text.push_str("Presolve proved the model infeasible.\n");
            } else if report.is_noop() {
                text.push_str("Presolve changed nothing.\n");
            } else if report.reduced_to_empty() {
                text.push_str("Presolve solved the model outright.\n");
            }
            push_names(&mut text, "Removed rows", &report.removed_rows);
            push_names(&mut text, "Removed columns", &report.removed_cols);
            note_relaxation(&mut text, 0, report.skipped_sos);
            print_text(&text)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn push_names(text: &mut String, label: &str, names: &[String]) {
    if names.is_empty() {
        return;
    }
    let shown: Vec<&str> = names.iter().take(TEXT_LIST_LIMIT).map(String::as_str).collect();
    let more = if names.len() > TEXT_LIST_LIMIT {
        format!(" ... {} more (use --format json)", names.len() - TEXT_LIST_LIMIT)
    } else {
        String::new()
    };
    text.push_str(&format!("{label} ({}): {}{more}\n", names.len(), shown.join(", ")));
}

fn solve_text(outcome: &SolveOutcome) -> String {
    let mut text = format!("Status: {}\n", outcome.status);
    if let Some(objective) = outcome.objective_value {
        text.push_str(&format!("Objective: {objective}\n"));
    }
    if let Some(gap) = outcome.mip_gap {
        text.push_str(&format!("MIP gap: {:.4}%\n", gap * 100.0));
    }
    text.push_str(&format!(
        "Time: build {} ms, solve {} ms, extract {} ms\n",
        outcome.timings.build_ms, outcome.timings.solve_ms, outcome.timings.extract_ms
    ));
    let nonzero: Vec<_> = outcome.variables.iter().filter(|v| v.value != 0.0).collect();
    text.push_str(&format!("Non-zero variables ({} of {}):\n", nonzero.len(), outcome.variables.len()));
    for variable in nonzero.iter().take(TEXT_LIST_LIMIT) {
        text.push_str(&format!("  {} = {}\n", variable.name, variable.value));
    }
    if nonzero.len() > TEXT_LIST_LIMIT {
        text.push_str(&format!("  ... {} more (use --format json)\n", nonzero.len() - TEXT_LIST_LIMIT));
    }
    let binding: Vec<_> = outcome.constraints.iter().filter(|c| c.binding).collect();
    text.push_str(&format!("Binding rows ({} of {}):\n", binding.len(), outcome.constraints.len()));
    for row in binding.iter().take(TEXT_LIST_LIMIT) {
        match row.dual {
            Some(dual) => text.push_str(&format!("  {} activity {} dual {dual}\n", row.name, row.activity)),
            None => text.push_str(&format!("  {} activity {}\n", row.name, row.activity)),
        }
    }
    if binding.len() > TEXT_LIST_LIMIT {
        text.push_str(&format!("  ... {} more (use --format json)\n", binding.len() - TEXT_LIST_LIMIT));
    }
    if outcome.skipped.sos > 0 {
        text.push_str(&format!("Note: {} SOS set(s) were left out of the model.\n", outcome.skipped.sos));
    }
    if let Some(infeasibility) = &outcome.infeasibility {
        text.push_str(&infeasibility_text(infeasibility));
    }
    if let Some(log) = &outcome.log {
        text.push_str("\nLog:\n");
        text.push_str(log);
    }
    text
}

fn infeasibility_text(infeasibility: &Infeasibility) -> String {
    use lp_highs::protocol::DiagnosisMethod;
    let mut text = match infeasibility.method {
        DiagnosisMethod::Iis => "Infeasible: minimal conflicting set (IIS), no proper subset is infeasible:\n".to_owned(),
        DiagnosisMethod::Elastic => "Infeasible: cheapest rows to relax (elastic relaxation):\n".to_owned(),
    };
    for row in &infeasibility.constraints {
        match row.violation {
            Some(violation) => text.push_str(&format!("  row {} ({:?}) violated by {violation}\n", row.name, row.side)),
            None => text.push_str(&format!("  row {} ({:?})\n", row.name, row.side)),
        }
    }
    for bound in &infeasibility.bounds {
        match bound.gap {
            Some(gap) => text.push_str(&format!("  bound of {} ({:?}) conflicts by {gap}\n", bound.variable, bound.side)),
            None => text.push_str(&format!("  bound of {} ({:?})\n", bound.variable, bound.side)),
        }
    }
    if let Some(total) = infeasibility.total_violation {
        text.push_str(&format!("  total violation {total}\n"));
    }
    text
}

fn probe_text(outcome: &ProbeOutcome) -> String {
    let measured = &outcome.measured;
    let show = |value: Option<f64>| value.map_or_else(|| "n/a".to_owned(), |v| v.to_string());
    let mut text = String::new();
    if let Some(presolve) = &measured.presolve {
        text.push_str(&format!(
            "Presolve: rows {} -> {}, columns {} -> {}{}\n",
            presolve.rows_before,
            presolve.rows_after,
            presolve.cols_before,
            presolve.cols_after,
            if presolve.infeasible { " (infeasible)" } else { "" }
        ));
    }
    text.push_str(&format!("LP relaxation: {} (root bound {})\n", measured.relaxation_status, show(measured.root_bound)));
    text.push_str(&format!(
        "Root: {} after {} node(s); bound after cuts {}, incumbent {}, gap {}\n",
        measured.root_status,
        measured.root_nodes,
        show(measured.bound_after_cuts),
        show(measured.incumbent),
        measured.gap_after_cuts.map_or_else(|| "n/a".to_owned(), |gap| format!("{:.2}%", gap * 100.0)),
    ));
    text.push_str(&format!(
        "Integer columns: {} ({} fractional in the relaxation)\n",
        measured.integer_columns, measured.fractional_columns
    ));
    for family in measured.fractional_families.iter().take(10) {
        text.push_str(&format!("  {}: {} of {} fractional\n", family.family, family.fractional, family.total));
    }
    if let Some(search) = &measured.search {
        text.push_str(&format!(
            "Search: {} after {} node(s); dual bound {}, incumbent {}\n",
            search.status,
            search.nodes,
            show(search.dual_bound),
            show(search.incumbent)
        ));
    }
    if outcome.verdicts.is_empty() {
        text.push_str("Verdicts: none\n");
    } else {
        text.push_str("Verdicts (rules of thumb, not proofs):\n");
        for verdict in &outcome.verdicts {
            text.push_str(&format!("  {:?}: {}\n", verdict.code, verdict.message));
        }
    }
    for note in &outcome.notes {
        text.push_str(&format!("Note: {note}\n"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNIT_COMMITMENT: &str = "../rust/tests/fixtures/cli/unit_commitment.lp";

    fn common(time_limit: Option<f64>) -> CommonArgs {
        CommonArgs {
            query: QueryArgs { file: PathBuf::from("m.lp"), format: OutputFormat::Text, pretty: false },
            time_limit,
            options: None,
        }
    }

    fn configured() -> Configured {
        let settings = lp_parser_rs::config::SolverSettings {
            time_limit: Some(60.0),
            probe_time_limit: Some(10.0),
            ..lp_parser_rs::config::SolverSettings::default()
        };
        Configured { settings, options: Vec::new() }
    }

    #[test]
    fn a_probe_uses_its_own_limit_and_a_solve_the_general_one() {
        assert_eq!(load_options(&common(None), &configured(), true).unwrap().0.time_limit, Some(10.0));
        assert_eq!(load_options(&common(None), &configured(), false).unwrap().0.time_limit, Some(60.0));
        assert_eq!(load_options(&common(Some(2.0)), &configured(), true).unwrap().0.time_limit, Some(2.0), "the flag wins");
        let mut only_general = configured();
        only_general.settings.probe_time_limit = None;
        assert_eq!(load_options(&common(None), &only_general, true).unwrap().0.time_limit, Some(60.0), "a probe falls back to time_limit");
    }

    #[test]
    fn a_probe_cancelled_by_ctrl_c_exits_130_not_1() {
        let Command::Probe(args) = Cli::try_parse_from(["lp-highs", "probe", UNIT_COMMITMENT]).expect("arguments parse").command else {
            panic!("expected the probe command");
        };
        let failure = probe(&args, &configured(), &AtomicBool::new(true)).expect_err("a cancelled probe fails");
        assert_eq!(failure.code, exit::INTERRUPTED, "{}", failure.message);
    }

    #[test]
    fn a_probe_limit_beats_a_time_limit_in_the_options_table() {
        let mut with_table = configured();
        with_table.options = vec![("time_limit".to_owned(), "99".to_owned(), "config".to_owned())];
        assert_eq!(load_options(&common(None), &with_table, true).unwrap().0.time_limit, Some(10.0), "probe_time_limit wins");
        assert_eq!(load_options(&common(None), &with_table, false).unwrap().0.time_limit, Some(99.0), "a solve keeps the table's limit");
        with_table.settings.probe_time_limit = None;
        assert_eq!(
            load_options(&common(None), &with_table, true).unwrap().0.time_limit,
            Some(99.0),
            "without a probe limit the table applies"
        );
    }
}
