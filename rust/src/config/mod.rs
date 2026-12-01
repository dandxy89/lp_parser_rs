//! A layered configuration file shared by `lp_parser`, `lp_diff`, `lp-lsp` and
//! `lp-highs`.
//!
//! Settings come from, lowest precedence first:
//!
//! 1. the built-in defaults;
//! 2. the user file, `$XDG_CONFIG_HOME/lp/config.toml` or else
//!    `~/.config/lp/config.toml` (the same path on macOS and Linux; on Windows
//!    `%USERPROFILE%\.config\lp\config.toml` is used when `HOME` is unset, which
//!    is best effort and untested);
//! 3. the repository file, the nearest `.lp.toml` found by walking up from the
//!    model file's directory (the working directory when there is no file) to
//!    the first directory containing `.git`, or the filesystem root;
//! 4. explicit command-line flags (or, for the language server, the client's
//!    `lp.*` settings), applied by the caller on top of [`Config`].
//!
//! `LP_CONFIG=<file>` replaces steps 2 and 3 by exactly one file, which must
//! exist. [`LoadOptions::disabled`] (`--no-config`) skips every file.
//!
//! Files merge key by key: a repository file that sets one key leaves the user
//! file's other keys in force. [`Loaded::sources`] records which file set each
//! key so a tool can say where a value came from.
//!
//! A missing file is fine; an unreadable one is an error. An unknown key is a
//! [`Warning`] naming the key and the file; an invalid value is a
//! [`ConfigError`] naming the file, the key and the value.
//!
//! The file format is TOML with `snake_case` keys; see [`EXAMPLE`].

mod keys;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::{fmt, io};

pub use keys::{KEYS, KeySpec, Kind, OPTIONS_PREFIX, SECTIONS, spec};
use thiserror::Error;
pub use toml::Value;

use crate::analysis::{Certainty, DiagnosticCode, DiagnosticFilter, DiagnosticsConfig, IssueSeverity, ModelDiagnostic};

/// The file name of a repository configuration file.
pub const REPO_FILE_NAME: &str = ".lp.toml";

/// A commented starter file listing every setting with its default. A test
/// keeps it loadable and complete.
pub const EXAMPLE: &str = include_str!("example.toml");

/// Where a setting's value came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The built-in default.
    Default,
    /// The user file.
    User(PathBuf),
    /// A repository `.lp.toml`.
    Repo(PathBuf),
    /// The file named by `LP_CONFIG`.
    Explicit(PathBuf),
    /// A command-line flag or a client setting.
    Flag,
}

impl Source {
    /// A short kind name: `default`, `user`, `repo`, `LP_CONFIG` or `flag`.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::User(_) => "user",
            Self::Repo(_) => "repo",
            Self::Explicit(_) => "LP_CONFIG",
            Self::Flag => "flag",
        }
    }

    /// The file behind the value, if any.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::User(path) | Self::Repo(path) | Self::Explicit(path) => Some(path),
            Self::Default | Self::Flag => None,
        }
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.path() {
            Some(path) => write!(f, "{} {}", self.kind(), path.display()),
            None => f.write_str(self.kind()),
        }
    }
}

/// Which source set each key; keys not listed take their default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sources(BTreeMap<String, Source>);

impl Sources {
    /// The source of `key`.
    #[must_use]
    pub fn get(&self, key: &str) -> &Source {
        const DEFAULT: &Source = &Source::Default;
        self.0.get(key).unwrap_or(DEFAULT)
    }

    /// Record that a command-line flag (or client setting) set `key`.
    pub fn set_flag(&mut self, key: &str) {
        debug_assert!(spec(key).is_some(), "unknown configuration key `{key}`");
        self.0.insert(key.to_owned(), Source::Flag);
    }

    /// Every recorded key and its source.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Source)> {
        self.0.iter().map(|(key, source)| (key.as_str(), source))
    }
}

/// Something wrong in a file that does not stop it loading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    /// The file.
    pub path: PathBuf,
    /// What is wrong, naming the key.
    pub message: String,
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.message)
    }
}

/// A configuration file that cannot be used.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// A file exists (or was named) but cannot be read.
    #[error("cannot read {}: {source}", path.display())]
    Read {
        /// The file.
        path: PathBuf,
        /// The cause.
        source: io::Error,
    },
    /// The file is not valid TOML.
    #[error("{}: {message}", path.display())]
    Parse {
        /// The file.
        path: PathBuf,
        /// The parser's message, with line and column.
        message: String,
    },
    /// A setting has the wrong type or an out-of-range value.
    #[error("{}: invalid value for `{key}` = {value}: {reason}", path.display())]
    Invalid {
        /// The file.
        path: PathBuf,
        /// `section.key`.
        key: String,
        /// The value as written.
        value: String,
        /// What is wrong with it.
        reason: String,
    },
    /// Two valid settings contradict each other.
    #[error("{0}")]
    Conflict(String),
    /// The target of `init` exists already.
    #[error("{} already exists; not overwriting it", .0.display())]
    Exists(PathBuf),
    /// No home directory is known, so there is no user file location.
    #[error("cannot find a user configuration directory: set XDG_CONFIG_HOME or HOME")]
    NoHome,
}

/// The environment that decides where files live. Tests build one by hand; real
/// callers use [`Env::from_process`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Env {
    /// `LP_CONFIG`.
    pub lp_config: Option<PathBuf>,
    /// `XDG_CONFIG_HOME`.
    pub xdg_config_home: Option<PathBuf>,
    /// `HOME`, or `USERPROFILE` where `HOME` is unset.
    pub home: Option<PathBuf>,
}

impl Env {
    /// Read the process environment. Empty values count as unset.
    #[must_use]
    pub fn from_process() -> Self {
        let var = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
        Self { lp_config: var("LP_CONFIG"), xdg_config_home: var("XDG_CONFIG_HOME"), home: var("HOME").or_else(|| var("USERPROFILE")) }
    }

    /// The user file: `$XDG_CONFIG_HOME/lp/config.toml` (when that is an
    /// absolute path, as the XDG specification requires), else
    /// `~/.config/lp/config.toml`.
    #[must_use]
    pub fn user_file(&self) -> Option<PathBuf> {
        let base = self
            .xdg_config_home
            .clone()
            .filter(|path| path.is_absolute())
            .or_else(|| self.home.as_ref().map(|home| home.join(".config")))?;
        Some(base.join("lp").join("config.toml"))
    }
}

/// What to load.
#[derive(Debug, Clone)]
pub struct LoadOptions<'a> {
    /// Where files live.
    pub env: Env,
    /// The directory to start the repository search from: a model file's
    /// directory, or the working directory. `None` skips the repository file,
    /// for a process (the language server's start-up) that has no such place.
    pub start_dir: Option<&'a Path>,
    /// `--no-config`: load nothing.
    pub disabled: bool,
}

impl<'a> LoadOptions<'a> {
    /// Options for the real process environment.
    #[must_use]
    pub fn from_process(start_dir: Option<&'a Path>, disabled: bool) -> Self {
        Self { env: Env::from_process(), start_dir, disabled }
    }
}

/// The directory a model file's repository search starts from: its parent, or
/// the working directory for a bare file name.
#[must_use]
pub fn model_dir(file: &Path) -> PathBuf {
    file.parent().filter(|parent| !parent.as_os_str().is_empty()).map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// The files a load would consult.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Locations {
    /// The file named by `LP_CONFIG`, which replaces the next two.
    pub explicit: Option<PathBuf>,
    /// Where the user file lives (it may not exist).
    pub user: Option<PathBuf>,
    /// The nearest `.lp.toml`, when one exists.
    pub repo: Option<PathBuf>,
}

/// Work out which files apply, without reading them.
///
/// # Errors
/// A directory on the way up cannot be inspected.
pub fn locate(options: &LoadOptions<'_>) -> Result<Locations, ConfigError> {
    if let Some(explicit) = &options.env.lp_config {
        return Ok(Locations { explicit: Some(explicit.clone()), user: None, repo: None });
    }
    let repo = options.start_dir.map(find_repo_file).transpose()?.flatten();
    Ok(Locations { explicit: None, user: options.env.user_file(), repo })
}

fn read_error(path: &Path, source: io::Error) -> ConfigError {
    ConfigError::Read { path: path.to_path_buf(), source }
}

/// Whether `path` is a file; a missing one is not an error.
fn is_file(path: &Path) -> Result<bool, ConfigError> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => Ok(false),
        Err(error) => Err(read_error(path, error)),
    }
}

/// The nearest `.lp.toml` at or above `start`, stopping after the first
/// directory that contains `.git` (a file there counts, as in a worktree).
///
/// # Errors
/// A directory on the way up cannot be inspected.
pub fn find_repo_file(start: &Path) -> Result<Option<PathBuf>, ConfigError> {
    let start = std::path::absolute(start).map_err(|error| read_error(start, error))?;
    for dir in start.ancestors() {
        let candidate = dir.join(REPO_FILE_NAME);
        if is_file(&candidate)? {
            return Ok(Some(candidate));
        }
        let git = dir.join(".git");
        if git.try_exists().map_err(|error| read_error(&git, error))? {
            break;
        }
    }
    Ok(None)
}

/// The directory a repository file would be created in: the nearest ancestor
/// of `start` containing `.git`, else `start` itself.
///
/// # Errors
/// A directory on the way up cannot be inspected.
pub fn repo_root(start: &Path) -> Result<PathBuf, ConfigError> {
    let start = std::path::absolute(start).map_err(|error| read_error(start, error))?;
    for dir in start.ancestors() {
        let git = dir.join(".git");
        if git.try_exists().map_err(|error| read_error(&git, error))? {
            return Ok(dir.to_path_buf());
        }
    }
    Ok(start)
}

/// Write [`EXAMPLE`] to `path`, creating parent directories. Never overwrites.
///
/// # Errors
/// [`ConfigError::Exists`] when the file exists; otherwise the I/O failure.
pub fn write_starter(path: &Path) -> Result<(), ConfigError> {
    use std::io::Write;

    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|error| read_error(parent, error))?;
    }
    let mut file = match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Err(ConfigError::Exists(path.to_path_buf())),
        Err(error) => return Err(read_error(path, error)),
    };
    file.write_all(EXAMPLE.as_bytes()).map_err(|error| read_error(path, error))
}

/// The merged settings of every file loaded. Holds only what files set; the
/// typed accessors fill in the defaults.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Config {
    values: BTreeMap<String, Value>,
}

/// The `[diagnostics]` section with defaults applied.
#[derive(Debug, Clone, PartialEq)]
pub struct DiagnosticsSettings {
    /// Thresholds and tolerances for the analysis.
    pub config: DiagnosticsConfig,
    /// Report only findings at or above this severity.
    pub min_severity: Option<IssueSeverity>,
    /// Codes to hide.
    pub disabled: Vec<DiagnosticCode>,
    /// Report heuristic findings.
    pub heuristics: bool,
}

impl DiagnosticsSettings {
    /// Whether `diagnostic` is reported: at or above `min_severity`, not
    /// `disabled`, and proven unless `heuristics` is on.
    #[must_use]
    pub fn keeps(&self, diagnostic: &ModelDiagnostic) -> bool {
        self.filter().keeps(diagnostic)
    }

    /// The filter these settings describe: at or above `min_severity`, not
    /// `disabled`, and proven unless `heuristics` is on.
    #[must_use]
    pub fn filter(&self) -> DiagnosticFilter {
        DiagnosticFilter {
            min_severity: self.min_severity,
            certainty: (!self.heuristics).then_some(Certainty::Proven),
            category: None,
            codes: Vec::new(),
            disabled: self.disabled.clone(),
        }
    }
}

/// The `[solver]` section.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SolverSettings {
    /// The helper the language server runs.
    pub helper_path: Option<PathBuf>,
    /// Solve time limit in seconds.
    pub time_limit: Option<f64>,
    /// Probe time limit in seconds.
    pub probe_time_limit: Option<f64>,
    /// A `HiGHS` options file.
    pub options_file: Option<PathBuf>,
    /// `[solver.options]`, as an options file would hold them.
    pub options: Vec<(String, String)>,
}

/// The `[tui]` section with defaults applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuiSettings {
    /// `auto`, a built-in theme name or a theme file.
    pub theme: String,
    /// ASCII-only drawing.
    pub ascii: bool,
    /// A static spinner.
    pub reduce_motion: bool,
}

/// The `[diff]` section with defaults applied.
#[derive(Debug, Clone, PartialEq)]
pub struct DiffSettings {
    /// Absolute tolerance.
    pub abs_tol: f64,
    /// Relative tolerance.
    pub rel_tol: f64,
    /// `(pattern, replacement)` rewrites, in order.
    pub rename: Vec<(String, String)>,
}

impl Config {
    fn value(&self, key: &str) -> Option<&Value> {
        debug_assert!(spec(key).is_some(), "unknown configuration key `{key}`");
        self.values.get(key)
    }

    /// Whether any file set `key`.
    #[must_use]
    pub fn is_set(&self, key: &str) -> bool {
        self.value(key).is_some()
    }

    /// The numeric value of `key` when a file set it.
    #[must_use]
    pub fn float(&self, key: &str) -> Option<f64> {
        match self.value(key)? {
            Value::Float(number) => Some(*number),
            _ => None,
        }
    }

    /// The whole-number value of `key` when a file set it.
    #[must_use]
    pub fn integer(&self, key: &str) -> Option<usize> {
        match self.value(key)? {
            Value::Integer(number) => usize::try_from(*number).ok(),
            _ => None,
        }
    }

    /// The boolean value of `key` when a file set it.
    #[must_use]
    pub fn boolean(&self, key: &str) -> Option<bool> {
        self.value(key)?.as_bool()
    }

    /// The string value of `key` when a file set it.
    #[must_use]
    pub fn string(&self, key: &str) -> Option<&str> {
        self.value(key)?.as_str()
    }

    fn pairs(&self, key: &str) -> Vec<(String, String)> {
        let Some(Value::Array(items)) = self.value(key) else { return Vec::new() };
        items
            .iter()
            .filter_map(|item| match item {
                Value::Array(pair) => match pair.as_slice() {
                    [Value::String(first), Value::String(second)] => Some((first.clone(), second.clone())),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    /// The `[diagnostics]` section.
    #[must_use]
    pub fn diagnostics(&self) -> DiagnosticsSettings {
        let mut config = DiagnosticsConfig::default();
        let set = |key: &str, target: &mut f64| {
            if let Some(value) = self.float(key) {
                *target = value;
            }
        };
        set("diagnostics.large_coefficient_threshold", &mut config.thresholds.large_coefficient_threshold);
        set("diagnostics.small_coefficient_threshold", &mut config.thresholds.small_coefficient_threshold);
        set("diagnostics.large_rhs_threshold", &mut config.thresholds.large_rhs_threshold);
        set("diagnostics.coefficient_ratio_threshold", &mut config.thresholds.coefficient_ratio_threshold);
        set("diagnostics.rhs_coefficient_ratio_threshold", &mut config.rhs_coefficient_ratio_threshold);
        set("diagnostics.feasibility_tolerance", &mut config.feasibility_tolerance);
        set("diagnostics.equality_tolerance", &mut config.equality_tolerance);
        set("diagnostics.big_m_min_ratio", &mut config.big_m_min_ratio);
        set("diagnostics.integrality_tolerance", &mut config.integrality_tolerance);
        if let Some(rounds) = self.integer("diagnostics.propagation_rounds") {
            config.propagation_rounds = rounds;
        }
        if let Some(limit) = self.integer("diagnostics.max_per_code") {
            config.max_per_code = limit;
        }
        let min_severity = self.string("diagnostics.min_severity").and_then(|name| match name.parse::<IssueSeverity>() {
            Ok(severity) => Some(severity),
            // `load` validated the name; only a hand-built `Config` could get here.
            Err(error) => {
                debug_assert!(false, "unvalidated severity `{name}`: {error}");
                None
            }
        });
        let mut disabled = Vec::new();
        if let Some(Value::Array(items)) = self.value("diagnostics.disabled") {
            for text in items.iter().filter_map(Value::as_str) {
                match text.parse::<DiagnosticCode>() {
                    Ok(code) => disabled.push(code),
                    // `load` validated every code; only a hand-built `Config` could get here.
                    Err(error) => debug_assert!(false, "unvalidated diagnostic code `{text}`: {error}"),
                }
            }
        }
        DiagnosticsSettings { config, min_severity, disabled, heuristics: self.boolean("diagnostics.heuristics").unwrap_or(true) }
    }

    /// The `[solver]` section.
    #[must_use]
    pub fn solver(&self) -> SolverSettings {
        let options = self
            .values
            .iter()
            .filter_map(|(key, value)| {
                let name = key.strip_prefix(OPTIONS_PREFIX)?;
                Some((name.to_owned(), scalar_text(value)))
            })
            .collect();
        SolverSettings {
            helper_path: self.string("solver.helper_path").map(PathBuf::from),
            time_limit: self.float("solver.time_limit"),
            probe_time_limit: self.float("solver.probe_time_limit"),
            options_file: self.string("solver.options_file").map(PathBuf::from),
            options,
        }
    }

    /// The `[tui]` section.
    #[must_use]
    pub fn tui(&self) -> TuiSettings {
        TuiSettings {
            theme: self.string("tui.theme").unwrap_or("auto").to_owned(),
            ascii: self.boolean("tui.ascii").unwrap_or(false),
            reduce_motion: self.boolean("tui.reduce_motion").unwrap_or(false),
        }
    }

    /// The `[diff]` section.
    #[must_use]
    pub fn diff(&self) -> DiffSettings {
        DiffSettings {
            abs_tol: self.float("diff.abs_tol").unwrap_or(0.0),
            rel_tol: self.float("diff.rel_tol").unwrap_or(0.0),
            rename: self.pairs("diff.rename"),
        }
    }

    /// Every setting with its effective value and where it came from, in
    /// documentation order. `solver.options.*` entries follow the static keys.
    #[must_use]
    pub fn entries(&self, sources: &Sources) -> Vec<Entry> {
        let mut entries: Vec<Entry> = KEYS
            .iter()
            .map(|spec| Entry {
                key: spec.key.to_owned(),
                value: self.values.get(spec.key).cloned().or_else(spec.default),
                source: sources.get(spec.key).clone(),
                doc: spec.doc,
            })
            .collect();
        for (key, value) in &self.values {
            if key.starts_with(OPTIONS_PREFIX) {
                entries.push(Entry {
                    key: key.clone(),
                    value: Some(value.clone()),
                    source: sources.get(key).clone(),
                    doc: "A solver option, as in an options file.",
                });
            }
        }
        entries
    }
}

/// One line of the effective configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// `section.key`.
    pub key: String,
    /// The effective value; `None` when nothing is set and there is no default.
    pub value: Option<Value>,
    /// Where it came from.
    pub source: Source,
    /// One line of documentation.
    pub doc: &'static str,
}

/// A TOML-style rendering of `value` for text output.
#[must_use]
pub fn render(value: &Value) -> String {
    match value {
        Value::String(text) => format!("{text:?}"),
        Value::Float(number) => format!("{number:?}"),
        Value::Array(items) => format!("[{}]", items.iter().map(render).collect::<Vec<_>>().join(", ")),
        Value::Integer(number) => number.to_string(),
        Value::Boolean(flag) => flag.to_string(),
        Value::Datetime(moment) => moment.to_string(),
        Value::Table(_) => "{...}".to_owned(),
    }
}

/// `value` as an options file would write it: strings unquoted.
fn scalar_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => render(other),
    }
}

/// The result of a load.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Loaded {
    /// The merged settings.
    pub config: Config,
    /// Which file set each key.
    pub sources: Sources,
    /// Problems that did not stop the load (unknown keys, ignored keys).
    pub warnings: Vec<Warning>,
    /// The files that were read, lowest precedence first.
    pub files: Vec<PathBuf>,
}

/// Load and merge every applicable file.
///
/// # Errors
/// A file is unreadable (a missing user or repository file is not an error; a
/// missing `LP_CONFIG` file is), is not valid TOML, or holds an invalid value.
pub fn load(options: &LoadOptions<'_>) -> Result<Loaded, ConfigError> {
    let mut loaded = Loaded::default();
    if options.disabled {
        return Ok(loaded);
    }
    let locations = locate(options)?;
    if let Some(path) = locations.explicit {
        let Some(text) = read_optional(&path)? else { return Err(read_error(&path, io::Error::from(io::ErrorKind::NotFound))) };
        loaded.apply(&path, &text, &Source::Explicit(path.clone()), true)?;
    } else {
        if let Some(path) = locations.user
            && let Some(text) = read_optional(&path)?
        {
            loaded.apply(&path, &text, &Source::User(path.clone()), true)?;
        }
        if let Some(path) = locations.repo
            && let Some(text) = read_optional(&path)?
        {
            loaded.apply(&path, &text, &Source::Repo(path.clone()), false)?;
        }
    }
    loaded.check_combinations()?;
    Ok(loaded)
}

fn read_optional(path: &Path) -> Result<Option<String>, ConfigError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => Ok(None),
        Err(error) => Err(read_error(path, error)),
    }
}

impl Loaded {
    /// Parse `text` (the contents of `path`) and merge it over what is loaded.
    /// `trusted` is false for a repository file, which may not set every key.
    ///
    /// # Errors
    /// The text is not valid TOML or holds an invalid value.
    pub fn apply(&mut self, path: &Path, text: &str, source: &Source, trusted: bool) -> Result<(), ConfigError> {
        let base = path.parent().unwrap_or_else(|| Path::new("."));
        let table: toml::Table = toml::from_str(text)
            .map_err(|error| ConfigError::Parse { path: path.to_path_buf(), message: error.to_string().trim_end().to_owned() })?;
        let warn = |warnings: &mut Vec<Warning>, message: String| warnings.push(Warning { path: path.to_path_buf(), message });
        let invalid = |key: &str, value: &Value, reason: String| ConfigError::Invalid {
            path: path.to_path_buf(),
            key: key.to_owned(),
            value: render(value),
            reason,
        };
        let mut found: Vec<(String, Value)> = Vec::new();
        for (section, body) in &table {
            if !SECTIONS.contains(&section.as_str()) {
                warn(&mut self.warnings, format!("unknown section `[{section}]`"));
                continue;
            }
            let Value::Table(body) = body else {
                return Err(invalid(section, body, format!("`{section}` must be a table")));
            };
            for (name, value) in body {
                let key = format!("{section}.{name}");
                if key == "solver.options" {
                    let Value::Table(options) = value else {
                        return Err(invalid(&key, value, "`solver.options` must be a table".to_owned()));
                    };
                    found.extend(options.iter().map(|(option, value)| (format!("{OPTIONS_PREFIX}{option}"), value.clone())));
                } else {
                    found.push((key, value.clone()));
                }
            }
        }
        for (key, value) in found {
            let Some(spec) = spec(&key) else {
                warn(&mut self.warnings, format!("unknown key `{key}`"));
                continue;
            };
            if !trusted && !spec.repo {
                warn(&mut self.warnings, format!("`{key}` is ignored in a repository file; set it in the user file or LP_CONFIG"));
                continue;
            }
            let stored = keys::normalise(spec.kind, &value, base).map_err(|reason| invalid(&key, &value, reason))?;
            self.config.values.insert(key.clone(), stored);
            self.sources.0.insert(key, source.clone());
        }
        self.files.push(path.to_path_buf());
        Ok(())
    }

    /// Reject settings that are valid alone but contradict each other.
    ///
    /// # Errors
    /// [`ConfigError::Conflict`] naming both keys and the files that set them.
    pub fn check_combinations(&self) -> Result<(), ConfigError> {
        let diagnostics = self.config.diagnostics();
        // The library owns the rule; this adds which files set the clashing keys.
        diagnostics.config.validate().map_err(|error| {
            let (small, large) = ("diagnostics.small_coefficient_threshold", "diagnostics.large_coefficient_threshold");
            let mut message = error.to_string();
            if message.contains("small_coefficient_threshold") {
                message = format!("{message} (`{small}` from {}, `{large}` from {})", self.sources.get(small), self.sources.get(large));
            }
            ConfigError::Conflict(message)
        })
    }
}

#[cfg(test)]
mod tests;
