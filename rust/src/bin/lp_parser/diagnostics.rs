//! `lp_parser diagnostics`: every coded model diagnostic plus the MIP
//! structure census, filterable and machine-readable.

use std::io::Write;
use std::process::ExitCode;

use lp_parser_rs::analysis::{
    Certainty, DiagnosticCategory, DiagnosticCode, DiagnosticFilter, DiagnosticsConfig, IssueSeverity, MipStructure, ModelDiagnostic,
    ModelDiagnostics,
};
use lp_parser_rs::config::DiagnosticsSettings;

use super::cli::{CategoryArg, CertaintyArg, DiagnosticsArgs, OutputFormat, SeverityArg};
use super::settings::{self, Options};
use super::{BoxError, OutputWriter, read_problem};

/// The library severity a `--min-severity` value names; [`IssueSeverity`] orders `Info < Warning < Error`.
const fn severity_of(arg: SeverityArg) -> IssueSeverity {
    match arg {
        SeverityArg::Info => IssueSeverity::Info,
        SeverityArg::Warning => IssueSeverity::Warning,
        SeverityArg::Error => IssueSeverity::Error,
    }
}

const fn certainty_of(arg: CertaintyArg) -> Certainty {
    match arg {
        CertaintyArg::Proven => Certainty::Proven,
        CertaintyArg::Heuristic => Certainty::Heuristic,
    }
}

const fn category_of(arg: CategoryArg) -> DiagnosticCategory {
    match arg {
        CategoryArg::Structural => DiagnosticCategory::Structural,
        CategoryArg::Numerical => DiagnosticCategory::Numerical,
        CategoryArg::Mathematical => DiagnosticCategory::Mathematical,
        CategoryArg::Performance => DiagnosticCategory::Performance,
    }
}

/// Lay the command-line flags over the configuration from files.
fn build_config(args: &DiagnosticsArgs, mut config: DiagnosticsConfig) -> Result<DiagnosticsConfig, BoxError> {
    let thresholds = &mut config.thresholds;
    thresholds.large_coefficient_threshold = args.large_coeff_threshold.unwrap_or(thresholds.large_coefficient_threshold);
    thresholds.small_coefficient_threshold = args.small_coeff_threshold.unwrap_or(thresholds.small_coefficient_threshold);
    thresholds.large_rhs_threshold = args.large_rhs_threshold.unwrap_or(thresholds.large_rhs_threshold);
    thresholds.coefficient_ratio_threshold = args.ratio_threshold.unwrap_or(thresholds.coefficient_ratio_threshold);
    config.feasibility_tolerance = args.feasibility_tolerance.unwrap_or(config.feasibility_tolerance);
    config.big_m_min_ratio = args.big_m_ratio.unwrap_or(config.big_m_min_ratio);
    config.integrality_tolerance = args.integrality_tolerance.unwrap_or(config.integrality_tolerance);
    config.propagation_rounds = args.propagation_rounds.unwrap_or(config.propagation_rounds);
    config.max_per_code = args.max_per_code.unwrap_or(config.max_per_code);
    // Also rejects a small coefficient threshold above the large one.
    config.validate()?;
    Ok(config)
}

/// Which findings are reported: the flags where given, else the configuration files.
fn build_filter(args: &DiagnosticsArgs, settings: &DiagnosticsSettings) -> Result<DiagnosticFilter, BoxError> {
    let configured = settings.filter();
    Ok(DiagnosticFilter {
        min_severity: args.min_severity.map(severity_of).or(configured.min_severity),
        certainty: args.certainty.map(certainty_of).or(configured.certainty),
        category: args.category.map(category_of),
        codes: parse_codes(&args.codes)?,
        disabled: configured.disabled,
    })
}

/// Parse the repeated `--code` values, rejecting unknown names.
fn parse_codes(raw: &[String]) -> Result<Vec<DiagnosticCode>, BoxError> {
    raw.iter()
        .map(|text| {
            text.parse::<DiagnosticCode>().map_err(|_| {
                let known: Vec<&str> = DiagnosticCode::ALL.iter().map(|code| code.as_str()).collect();
                BoxError::from(format!("unknown diagnostic code '{text}'; known codes: {}", known.join(", ")))
            })
        })
        .collect()
}

/// Counts of the reported findings by severity.
struct Counts {
    error: usize,
    warning: usize,
    info: usize,
}

impl Counts {
    fn of(diagnostics: &[&ModelDiagnostic]) -> Self {
        let count = |severity| diagnostics.iter().filter(|d| d.severity == severity).count();
        Self { error: count(IssueSeverity::Error), warning: count(IssueSeverity::Warning), info: count(IssueSeverity::Info) }
    }
}

/// Run the command. Exit 1 when a reported finding has error severity.
pub fn cmd_diagnostics(args: &DiagnosticsArgs, verbose: bool, options: Options) -> Result<ExitCode, BoxError> {
    let loaded = settings::load(options, Some(&args.file))?;
    let problem = read_problem(&args.file)?;
    if verbose {
        eprintln!("Diagnosing file: {}", args.file.display());
        for line in settings::describe_active(&loaded.config, &loaded.sources) {
            eprintln!("config: {line}");
        }
    }
    let settings = loaded.config.diagnostics();
    let config = build_config(args, settings.config.clone())?;
    let filter = build_filter(args, &settings)?;

    let all: ModelDiagnostics = problem.diagnostics_with_config(&config)?;
    let structure = problem.mip_structure(&config)?;
    let kept: Vec<&ModelDiagnostic> = all.diagnostics.iter().filter(|d| filter.keeps(d)).collect();
    let truncated: Vec<(DiagnosticCode, usize)> = all.truncated.iter().copied().filter(|(code, _)| filter.wants(*code)).collect();
    let counts = Counts::of(&kept);

    let mut writer = OutputWriter::new(args.output.clone())?;
    match args.format {
        OutputFormat::Text => write_text(&mut writer, &kept, &truncated, &counts, structure.as_ref())?,
        #[cfg(feature = "serde")]
        OutputFormat::Json => {
            let value = build_value(args, &kept, &truncated, &counts, structure.as_ref())?;
            if args.pretty {
                serde_json::to_writer_pretty(&mut writer, &value)?;
            } else {
                serde_json::to_writer(&mut writer, &value)?;
            }
            writeln!(writer)?;
        }
        #[cfg(feature = "serde")]
        OutputFormat::Yaml => {
            let value = build_value(args, &kept, &truncated, &counts, structure.as_ref())?;
            serde_norway::to_writer(&mut writer, &value)?;
        }
    }
    writer.finish()?;

    Ok(if counts.error > 0 { ExitCode::from(1) } else { ExitCode::SUCCESS })
}

#[cfg(feature = "serde")]
fn build_value(
    args: &DiagnosticsArgs,
    kept: &[&ModelDiagnostic],
    truncated: &[(DiagnosticCode, usize)],
    counts: &Counts,
    structure: Option<&MipStructure>,
) -> Result<serde_json::Value, BoxError> {
    use serde_json::json;

    // Each finding is the library's own serde form, so the output matches `lp/model`, the Python bindings and `LpProblem::diagnostics`.
    let diagnostics = kept.iter().copied().map(serde_json::to_value).collect::<Result<Vec<_>, _>>()?;
    Ok(json!({
        "file": args.file.display().to_string(),
        "summary": {
            "error": counts.error,
            "warning": counts.warning,
            "info": counts.info,
            "total": kept.len(),
        },
        "diagnostics": diagnostics,
        "truncated": truncated.iter().map(|(code, dropped)| json!({"code": code.as_str(), "dropped": dropped})).collect::<Vec<_>>(),
        "mipStructure": structure.map(serde_json::to_value).transpose()?,
    }))
}

fn write_text<W: Write>(
    writer: &mut W,
    kept: &[&ModelDiagnostic],
    truncated: &[(DiagnosticCode, usize)],
    counts: &Counts,
    structure: Option<&MipStructure>,
) -> Result<(), BoxError> {
    if kept.is_empty() {
        writeln!(writer, "No diagnostics.")?;
    }
    for diagnostic in kept {
        writeln!(
            writer,
            "[{}] {} ({}, {}): {}",
            diagnostic.severity,
            diagnostic.code,
            diagnostic.certainty.as_str(),
            diagnostic.category.as_str(),
            diagnostic.message
        )?;
        if let Some(subject) = &diagnostic.subject {
            let variable = subject.variable.as_deref().map_or_else(String::new, |v| format!(" (variable '{v}')"));
            writeln!(writer, "    subject: {} '{}'{variable}", subject.kind, subject.name)?;
        }
        for related in &diagnostic.related {
            writeln!(writer, "    related: {} '{}': {}", related.subject.kind, related.subject.name, related.note)?;
        }
        if let Some(explanation) = &diagnostic.explanation {
            writeln!(writer, "    why: {explanation}")?;
        }
        if let Some(suggestion) = &diagnostic.suggestion {
            writeln!(
                writer,
                "    suggest: change the coefficient of '{}' from {} to {}",
                suggestion.coefficient_of, suggestion.current, suggestion.proposed
            )?;
        }
    }
    for (code, dropped) in truncated {
        writeln!(writer, "Truncated: {dropped} more '{code}' finding(s) dropped (raise --max-per-code)")?;
    }
    writeln!(writer)?;
    writeln!(writer, "Findings: {} ({} errors, {} warnings, {} info)", kept.len(), counts.error, counts.warning, counts.info)?;
    if let Some(structure) = structure {
        writeln!(
            writer,
            "MIP structure: {} binary and {} general integer variables",
            structure.binary_variables, structure.integer_variables
        )?;
        for row in &structure.rows {
            writeln!(writer, "  {}: {}", row.class, row.count)?;
        }
    }
    Ok(())
}
