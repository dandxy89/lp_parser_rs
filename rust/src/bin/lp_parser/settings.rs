//! Configuration files for `lp_parser`: loading them for a command and the
//! `config` subcommand.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use lp_parser_rs::config::{self, Config, Entry, LoadOptions, Loaded, Source, Sources, Value};
use serde_json::{Map, Number, json};

use super::cli::{ConfigAction, ConfigArgs, InitArgs, OutputFormat};
use super::{BoxError, OutputWriter};

/// What the global flags say about configuration.
#[derive(Clone, Copy)]
pub struct Options {
    /// `--no-config`.
    pub disabled: bool,
    /// `--quiet`: no warnings.
    pub quiet: bool,
}

/// Load the files that apply to a command working on `model` (or the working
/// directory), printing warnings to stderr unless `--quiet`.
pub fn load(options: Options, model: Option<&Path>) -> Result<Loaded, BoxError> {
    let start = model.map_or_else(|| PathBuf::from("."), config::model_dir);
    let loaded = config::load(&LoadOptions::from_process(Some(&start), options.disabled))?;
    if !options.quiet {
        for warning in &loaded.warnings {
            eprintln!("Warning: {warning}");
        }
    }
    Ok(loaded)
}

/// One line per setting that is not at its default, for `--verbose`.
pub fn describe_active(config: &Config, sources: &Sources) -> Vec<String> {
    config
        .entries(sources)
        .into_iter()
        .filter(|entry| entry.source != Source::Default)
        .map(|entry| {
            format!("{} = {} ({})", entry.key, entry.value.as_ref().map_or_else(|| "unset".to_owned(), config::render), entry.source)
        })
        .collect()
}

fn to_json(value: &Value) -> serde_json::Value {
    match value {
        Value::String(text) => json!(text),
        Value::Integer(number) => json!(number),
        Value::Float(number) => Number::from_f64(*number).map_or(serde_json::Value::Null, serde_json::Value::Number),
        Value::Boolean(flag) => json!(flag),
        Value::Datetime(moment) => json!(moment.to_string()),
        Value::Array(items) => serde_json::Value::Array(items.iter().map(to_json).collect()),
        Value::Table(table) => {
            serde_json::Value::Object(table.iter().map(|(key, value)| (key.clone(), to_json(value))).collect::<Map<_, _>>())
        }
    }
}

fn source_json(source: &Source) -> serde_json::Value {
    match source.path() {
        Some(path) => json!({"kind": source.kind(), "path": path.display().to_string()}),
        None => json!({"kind": source.kind()}),
    }
}

fn setting_json(entry: &Entry) -> serde_json::Value {
    json!({
        "key": entry.key,
        "value": entry.value.as_ref().map(to_json),
        "source": source_json(&entry.source),
        "description": entry.doc,
    })
}

fn emit(args: &ConfigArgs, value: &serde_json::Value) -> Result<(), BoxError> {
    let mut writer = OutputWriter::new(None)?;
    match args.format {
        OutputFormat::Json if args.pretty => serde_json::to_writer_pretty(&mut writer, value)?,
        OutputFormat::Json => serde_json::to_writer(&mut writer, value)?,
        OutputFormat::Yaml => serde_norway::to_writer(&mut writer, value)?,
        OutputFormat::Text => unreachable!("text output is written by the caller"),
    }
    if matches!(args.format, OutputFormat::Json) {
        writeln!(writer)?;
    }
    writer.finish()?;
    Ok(())
}

/// `lp_parser config`: show the effective settings, `path` or `init`.
pub fn cmd_config(args: &ConfigArgs, options: Options) -> Result<ExitCode, BoxError> {
    match &args.action {
        None => show(args, options)?,
        Some(ConfigAction::Path) => paths(args, options)?,
        Some(ConfigAction::Init(init)) => initialise(args, init)?,
    }
    Ok(ExitCode::SUCCESS)
}

fn show(args: &ConfigArgs, options: Options) -> Result<(), BoxError> {
    let loaded = load(options, args.model.as_deref())?;
    let entries = loaded.config.entries(&loaded.sources);
    if matches!(args.format, OutputFormat::Text) {
        let mut writer = OutputWriter::new(None)?;
        if loaded.files.is_empty() {
            writeln!(writer, "# no configuration file applies; showing built-in defaults")?;
        }
        for file in &loaded.files {
            writeln!(writer, "# read {}", file.display())?;
        }
        let mut section = "";
        for entry in &entries {
            let (head, name) = entry.key.split_once('.').unwrap_or((&entry.key, ""));
            if head != section {
                writeln!(writer, "\n[{head}]")?;
                section = head;
            }
            let value = entry.value.as_ref().map_or_else(|| "(unset)".to_owned(), config::render);
            writeln!(writer, "{name:<32} = {value:<24} # {}", entry.source)?;
        }
        writer.finish()?;
        return Ok(());
    }
    let value = json!({
        "files": loaded.files.iter().map(|path| path.display().to_string()).collect::<Vec<_>>(),
        "warnings": loaded.warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "settings": entries.iter().map(setting_json).collect::<Vec<_>>(),
    });
    emit(args, &value)
}

fn paths(args: &ConfigArgs, options: Options) -> Result<(), BoxError> {
    let start = args.model.as_deref().map_or_else(|| PathBuf::from("."), config::model_dir);
    let locations = config::locate(&LoadOptions::from_process(Some(&start), options.disabled))?;
    let describe = |path: &Path| if path.is_file() { "found" } else { "missing" };
    if matches!(args.format, OutputFormat::Text) {
        let mut writer = OutputWriter::new(None)?;
        if options.disabled {
            writeln!(writer, "--no-config: no file is read")?;
        }
        if let Some(path) = &locations.explicit {
            writeln!(writer, "LP_CONFIG: {} ({}); the user and repo files are not read", path.display(), describe(path))?;
        } else {
            match &locations.user {
                Some(path) => writeln!(writer, "user: {} ({})", path.display(), describe(path))?,
                None => writeln!(writer, "user: (no XDG_CONFIG_HOME or HOME set)")?,
            }
            match &locations.repo {
                Some(path) => writeln!(writer, "repo: {} (found)", path.display())?,
                None => writeln!(writer, "repo: (no {} found searching up from {})", config::REPO_FILE_NAME, start.display())?,
            }
        }
        writer.finish()?;
        return Ok(());
    }
    let file = |path: &Option<PathBuf>| path.as_ref().map(|path| json!({"path": path.display().to_string(), "exists": path.is_file()}));
    emit(
        args,
        &json!({"disabled": options.disabled, "explicit": file(&locations.explicit), "user": file(&locations.user), "repo": file(&locations.repo)}),
    )
}

fn initialise(args: &ConfigArgs, init: &InitArgs) -> Result<(), BoxError> {
    let target = if init.repo {
        let start = args.model.as_deref().map_or_else(|| PathBuf::from("."), config::model_dir);
        config::repo_root(&start)?.join(config::REPO_FILE_NAME)
    } else {
        config::Env::from_process().user_file().ok_or(config::ConfigError::NoHome)?
    };
    config::write_starter(&target)?;
    eprintln!("Wrote {}", target.display());
    Ok(())
}
