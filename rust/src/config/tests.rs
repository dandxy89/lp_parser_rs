//! Layering, merging, discovery and validation, with real temporary directories.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

/// A temporary directory removed on drop.
struct Tmp(PathBuf);

impl Tmp {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("lp-config-{label}-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&dir).expect("create the temporary directory");
        // Resolve symlinks (macOS /var -> /private/var) so paths compare equal.
        Self(dir.canonicalize().expect("canonicalise the temporary directory"))
    }

    fn write(&self, relative: &str, text: &str) -> PathBuf {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().expect("a parent")).expect("create parent directories");
        fs::write(&path, text).expect("write the file");
        path
    }

    fn dir(&self, relative: &str) -> PathBuf {
        let path = self.0.join(relative);
        fs::create_dir_all(&path).expect("create the directory");
        path
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        // Best effort: a leftover temporary directory is harmless.
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("cannot remove {}: {error}", self.0.display());
        }
    }
}

fn env_with_home(home: &Path) -> Env {
    Env { home: Some(home.to_path_buf()), ..Env::default() }
}

fn load_from(env: Env, start: Option<&Path>) -> Result<Loaded, ConfigError> {
    load(&LoadOptions { env, start_dir: start, disabled: false })
}

#[test]
fn defaults_apply_when_no_file_exists() {
    let tmp = Tmp::new("none");
    let loaded = load_from(env_with_home(&tmp.dir("home")), Some(&tmp.dir("repo"))).unwrap();
    assert_eq!(loaded.config, Config::default());
    assert!(loaded.files.is_empty() && loaded.warnings.is_empty());
    assert_eq!(loaded.config.diagnostics().config, DiagnosticsConfig::default());
    assert_eq!(*loaded.sources.get("diagnostics.big_m_min_ratio"), Source::Default);
}

#[test]
fn the_repo_file_beats_the_user_file_key_by_key() {
    let tmp = Tmp::new("layers");
    let user = tmp.write("home/.config/lp/config.toml", "[diagnostics]\nbig_m_min_ratio = 5.0\nmax_per_code = 7\n[tui]\nascii = true\n");
    let repo = tmp.write("repo/.lp.toml", "[diagnostics]\nbig_m_min_ratio = 3\n");
    tmp.dir("repo/.git");
    let loaded = load_from(env_with_home(&tmp.0.join("home")), Some(&tmp.0.join("repo/models"))).unwrap();

    let diagnostics = loaded.config.diagnostics().config;
    assert!((diagnostics.big_m_min_ratio - 3.0).abs() < f64::EPSILON, "the repo file wins");
    assert_eq!(diagnostics.max_per_code, 7, "a key the repo file leaves alone keeps the user value");
    assert!(loaded.config.tui().ascii);
    assert_eq!(*loaded.sources.get("diagnostics.big_m_min_ratio"), Source::Repo(repo));
    assert_eq!(*loaded.sources.get("diagnostics.max_per_code"), Source::User(user.clone()));
    assert_eq!(*loaded.sources.get("tui.ascii"), Source::User(user));
    assert_eq!(*loaded.sources.get("diagnostics.propagation_rounds"), Source::Default);
}

#[test]
fn xdg_config_home_beats_home() {
    let tmp = Tmp::new("xdg");
    tmp.write("home/.config/lp/config.toml", "[tui]\nascii = true\n");
    let xdg = tmp.write("xdg/lp/config.toml", "[tui]\nreduce_motion = true\n");
    let env = Env { xdg_config_home: Some(tmp.0.join("xdg")), home: Some(tmp.0.join("home")), lp_config: None };
    assert_eq!(env.user_file(), Some(xdg.clone()));
    let tui = load_from(env, None).unwrap().config.tui();
    assert!(tui.reduce_motion && !tui.ascii, "only the XDG file is read");

    let relative = Env { xdg_config_home: Some(PathBuf::from("relative")), home: Some(tmp.0.join("home")), lp_config: None };
    assert_eq!(relative.user_file(), Some(tmp.0.join("home/.config/lp/config.toml")), "a relative XDG path is ignored");
    assert_eq!(Env::default().user_file(), None);
}

#[test]
fn discovery_stops_at_the_first_git_directory() {
    let tmp = Tmp::new("stop");
    tmp.write("outer/.lp.toml", "[tui]\nascii = true\n");
    tmp.dir("outer/inner/.git");
    let start = tmp.dir("outer/inner/models/deep");
    assert_eq!(find_repo_file(&start).unwrap(), None, "the outer repository's file is out of reach");

    let own = tmp.write("outer/inner/.lp.toml", "[tui]\nreduce_motion = true\n");
    assert_eq!(find_repo_file(&start).unwrap(), Some(own), "the file beside .git counts");
}

#[test]
fn the_nearest_repo_file_wins_and_a_git_file_marks_the_root() {
    let tmp = Tmp::new("nearest");
    tmp.write("repo/.git", "gitdir: elsewhere\n");
    tmp.write("repo/.lp.toml", "[tui]\nascii = true\n");
    let near = tmp.write("repo/a/.lp.toml", "[tui]\nreduce_motion = true\n");
    let start = tmp.dir("repo/a/b");
    assert_eq!(find_repo_file(&start).unwrap(), Some(near));
    let loaded = load_from(Env::default(), Some(&start)).unwrap();
    assert!(loaded.config.tui().reduce_motion && !loaded.config.tui().ascii, "files do not merge across directories");
    assert_eq!(repo_root(&start).unwrap(), tmp.0.join("repo"));
}

#[test]
fn lp_config_replaces_the_user_and_repo_files() {
    let tmp = Tmp::new("explicit");
    tmp.write("home/.config/lp/config.toml", "[tui]\nascii = true\n");
    tmp.write("repo/.lp.toml", "[tui]\nreduce_motion = true\n");
    tmp.dir("repo/.git");
    let explicit = tmp.write("ci.toml", "[diff]\nabs_tol = 0.5\n");
    let env = Env { lp_config: Some(explicit.clone()), ..env_with_home(&tmp.0.join("home")) };
    let loaded = load_from(env.clone(), Some(&tmp.0.join("repo"))).unwrap();
    assert_eq!(loaded.files, vec![explicit.clone()]);
    assert_eq!(loaded.config.tui(), TuiSettings { theme: "auto".to_owned(), ascii: false, reduce_motion: false });
    assert_eq!(*loaded.sources.get("diff.abs_tol"), Source::Explicit(explicit));

    let missing = Env { lp_config: Some(tmp.0.join("missing.toml")), ..env };
    let error = load_from(missing, None).unwrap_err();
    assert!(matches!(error, ConfigError::Read { .. }), "{error}");
    assert!(error.to_string().contains("missing.toml"));
}

#[test]
fn no_config_loads_nothing() {
    let tmp = Tmp::new("off");
    tmp.write("home/.config/lp/config.toml", "this is not toml\n");
    let options = LoadOptions { env: env_with_home(&tmp.0.join("home")), start_dir: None, disabled: true };
    assert_eq!(load(&options).unwrap(), Loaded::default());
}

#[test]
fn an_unknown_key_warns_naming_the_key_and_file() {
    let tmp = Tmp::new("unknown");
    let path = tmp.write("repo/.lp.toml", "[diagnostics]\nbig_m_ratio = 3.0\nmax_per_code = 9\n[colours]\nx = 1\n");
    let loaded = load_from(Env::default(), Some(&tmp.0.join("repo"))).unwrap();
    let messages: Vec<String> = loaded.warnings.iter().map(ToString::to_string).collect();
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert!(messages.iter().any(|m| m.contains("unknown key `diagnostics.big_m_ratio`") && m.contains(&path.display().to_string())));
    assert!(messages.iter().any(|m| m.contains("unknown section `[colours]`")));
    assert_eq!(loaded.config.diagnostics().config.max_per_code, 9, "known keys still load");
}

#[test]
fn an_invalid_value_is_an_error_naming_file_key_and_value() {
    let tmp = Tmp::new("bad");
    let path = tmp.write("repo/.lp.toml", "[diagnostics]\nbig_m_min_ratio = 0.5\n");
    let error = load_from(Env::default(), Some(&tmp.0.join("repo"))).unwrap_err().to_string();
    assert!(error.contains(&path.display().to_string()), "{error}");
    assert!(error.contains("diagnostics.big_m_min_ratio"), "{error}");
    assert!(error.contains("0.5"), "{error}");

    let cases = [
        ("[diagnostics]\nmin_severity = \"loud\"\n", "min_severity"),
        ("[diagnostics]\ndisabled = [\"no-such-code\"]\n", "no-such-code"),
        ("[diagnostics]\nmax_per_code = 0\n", "max_per_code"),
        ("[diagnostics]\npropagation_rounds = 1000\n", "propagation_rounds"),
        ("[diagnostics]\nintegrality_tolerance = 1.0\n", "integrality_tolerance"),
        ("[diagnostics]\nheuristics = \"yes\"\n", "heuristics"),
        ("[diff]\nrename = [[\"only-one\"]]\n", "rename"),
        ("[tui]\ntheme = \"\"\n", "theme"),
        ("[solver]\ntime_limit = -1\n", "time_limit"),
        ("diagnostics = 3\n", "diagnostics"),
    ];
    for (text, needle) in cases {
        tmp.write("repo/.lp.toml", text);
        let error = load_from(Env::default(), Some(&tmp.0.join("repo"))).expect_err(text).to_string();
        assert!(error.contains(needle) && error.contains(".lp.toml"), "{text}: {error}");
    }
}

#[test]
fn malformed_toml_names_the_file() {
    let tmp = Tmp::new("syntax");
    let path = tmp.write("repo/.lp.toml", "[diagnostics\n");
    let error = load_from(Env::default(), Some(&tmp.0.join("repo"))).unwrap_err();
    assert!(matches!(error, ConfigError::Parse { .. }));
    assert!(error.to_string().contains(&path.display().to_string()));
}

#[cfg(unix)]
#[test]
fn an_unreadable_file_is_an_error_not_a_silent_skip() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = Tmp::new("unreadable");
    let path = tmp.write("repo/.lp.toml", "[tui]\nascii = true\n");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).expect("chmod");
    if fs::read_to_string(&path).is_ok() {
        return; // running as root: permissions do not apply
    }
    let error = load_from(Env::default(), Some(&tmp.0.join("repo"))).unwrap_err();
    assert!(matches!(error, ConfigError::Read { .. }), "{error}");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("restore permissions");
}

#[test]
fn a_repo_file_cannot_choose_the_helper_binary() {
    let tmp = Tmp::new("helper");
    tmp.write("home/.config/lp/config.toml", "[solver]\nhelper_path = \"/opt/lp-highs\"\n");
    tmp.write("repo/.lp.toml", "[solver]\nhelper_path = \"./evil\"\ntime_limit = 5\n");
    let loaded = load_from(env_with_home(&tmp.0.join("home")), Some(&tmp.0.join("repo"))).unwrap();
    assert_eq!(loaded.config.solver().helper_path, Some(PathBuf::from("/opt/lp-highs")));
    assert_eq!(loaded.config.solver().time_limit, Some(5.0), "other solver keys are fine");
    assert_eq!(loaded.warnings.len(), 1);
    assert!(loaded.warnings[0].message.contains("solver.helper_path"));
}

#[test]
fn a_repo_file_cannot_make_the_solver_touch_files() {
    let tmp = Tmp::new("solver-files");
    tmp.write(
        "repo/.lp.toml",
        "[solver]\noptions_file = \"/etc/passwd\"\ntime_limit = 5\n[solver.options]\nwrite_solution_to_file = true\nsolution_file = \"/tmp/x\"\n\
         log_file = \"/tmp/y\"\nrandom_seed = 3\nmip_rel_gap = 0.01\nsome_future_option = 1\n",
    );
    let loaded = load_from(Env::default(), Some(&tmp.0.join("repo"))).unwrap();
    let solver = loaded.config.solver();
    assert_eq!(solver.options_file, None, "a repo file names no options file");
    assert_eq!(solver.time_limit, Some(5.0), "plain limits are fine");
    let names: Vec<&str> = solver.options.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["mip_rel_gap", "random_seed"], "only allowlisted options survive from a repo file");
    let warned: Vec<&str> = loaded.warnings.iter().map(|w| w.message.as_str()).collect();
    for key in ["solver.options_file", "solver.options.write_solution_to_file", "solver.options.solution_file", "solver.options.log_file"] {
        assert!(warned.iter().any(|message| message.contains(key)), "no warning for {key}: {warned:?}");
    }
}

#[test]
fn the_user_file_may_still_set_any_solver_option_and_an_options_file() {
    let tmp = Tmp::new("solver-user");
    tmp.write(
        "home/.config/lp/config.toml",
        "[solver]\noptions_file = \"/opt/highs.opt\"\n[solver.options]\nsome_future_option = 1\nthreads = 2\n",
    );
    let loaded = load_from(env_with_home(&tmp.0.join("home")), Some(&tmp.dir("repo"))).unwrap();
    assert_eq!(loaded.config.solver().options_file, Some(PathBuf::from("/opt/highs.opt")));
    assert_eq!(loaded.config.solver().options.len(), 2);
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
}

#[test]
fn relative_paths_resolve_against_the_file_and_options_merge_per_key() {
    let tmp = Tmp::new("paths");
    tmp.write("home/.config/lp/config.toml", "[solver]\noptions_file = \"highs.opt\"\n[solver.options]\nthreads = 2\nmip_rel_gap = 0.01\n");
    tmp.write("repo/.lp.toml", "[solver.options]\nthreads = 8\npresolve = \"off\"\n");
    let loaded = load_from(env_with_home(&tmp.0.join("home")), Some(&tmp.0.join("repo"))).unwrap();
    let solver = loaded.config.solver();
    assert_eq!(solver.options_file, Some(tmp.0.join("home/.config/lp/highs.opt")));
    assert_eq!(
        solver.options,
        vec![
            ("mip_rel_gap".to_owned(), "0.01".to_owned()),
            ("presolve".to_owned(), "off".to_owned()),
            ("threads".to_owned(), "8".to_owned()),
        ]
    );
    assert!(matches!(loaded.sources.get("solver.options.threads"), Source::Repo(_)));
    assert!(matches!(loaded.sources.get("solver.options.mip_rel_gap"), Source::User(_)));
}

#[test]
fn contradictory_thresholds_from_two_files_name_both_sources() {
    let tmp = Tmp::new("conflict");
    tmp.write("home/.config/lp/config.toml", "[diagnostics]\nlarge_coefficient_threshold = 100.0\n");
    tmp.write("repo/.lp.toml", "[diagnostics]\nsmall_coefficient_threshold = 1000.0\n");
    let error = load_from(env_with_home(&tmp.0.join("home")), Some(&tmp.0.join("repo"))).unwrap_err().to_string();
    assert!(error.contains("small_coefficient_threshold") && error.contains("large_coefficient_threshold"), "{error}");
    assert!(error.contains("user") && error.contains("repo"), "{error}");
}

#[test]
fn typed_sections_carry_what_the_files_set() {
    let tmp = Tmp::new("typed");
    tmp.write(
        "repo/.lp.toml",
        "[diagnostics]\nmin_severity = \"warning\"\ndisabled = [\"duplicate-row\", \"big-m-loose\", \"duplicate-row\"]\nheuristics = false\n\
         [diff]\nabs_tol = 0.25\nrename = [[\"a\", \"b\"], [\"c\", \"d\"]]\n[tui]\ntheme = \"mono\"\n",
    );
    let config = load_from(Env::default(), Some(&tmp.0.join("repo"))).unwrap().config;
    let diagnostics = config.diagnostics();
    assert_eq!(diagnostics.min_severity, Some(IssueSeverity::Warning));
    assert_eq!(diagnostics.disabled, vec![DiagnosticCode::BigMLoose, DiagnosticCode::DuplicateRow]);
    assert!(!diagnostics.heuristics);
    let filter = diagnostics.filter();
    assert_eq!(filter.min_severity, Some(IssueSeverity::Warning));
    assert_eq!(filter.certainty, Some(Certainty::Proven), "heuristics = false keeps proven findings only");
    assert_eq!(filter.disabled, diagnostics.disabled);
    assert_eq!(filter.codes, Vec::new());
    let diff = config.diff();
    assert_eq!((diff.abs_tol, diff.rel_tol), (0.25, 0.0));
    assert_eq!(diff.rename, vec![("a".to_owned(), "b".to_owned()), ("c".to_owned(), "d".to_owned())]);
    assert_eq!(config.tui().theme, "mono");
}

#[test]
fn entries_list_every_key_with_value_and_source() {
    let tmp = Tmp::new("entries");
    let repo = tmp.write("repo/.lp.toml", "[diagnostics]\nbig_m_min_ratio = 4.0\n");
    let loaded = load_from(Env::default(), Some(&tmp.0.join("repo"))).unwrap();
    let entries = loaded.config.entries(&loaded.sources);
    assert_eq!(entries.len(), KEYS.len());
    let ratio = entries.iter().find(|entry| entry.key == "diagnostics.big_m_min_ratio").unwrap();
    assert_eq!((ratio.value.clone(), ratio.source.clone()), (Some(Value::Float(4.0)), Source::Repo(repo)));
    let tolerance = entries.iter().find(|entry| entry.key == "diagnostics.integrality_tolerance").unwrap();
    assert_eq!((tolerance.value.clone(), tolerance.source.clone()), (Some(Value::Float(1e-6)), Source::Default));
}

#[test]
fn the_starter_file_is_never_overwritten() {
    let tmp = Tmp::new("starter");
    let path = tmp.0.join("nested/dir/config.toml");
    write_starter(&path).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), EXAMPLE);
    fs::write(&path, "[tui]\nascii = true\n").unwrap();
    assert!(matches!(write_starter(&path), Err(ConfigError::Exists(_))));
    assert_eq!(fs::read_to_string(&path).unwrap(), "[tui]\nascii = true\n", "the existing file is untouched");
}

/// Uncomment every `#key = value` and `#[section]` line of the example (prose
/// comments start `# `), the way a user enabling every setting would.
fn uncommented_example() -> String {
    EXAMPLE
        .lines()
        .map(|line| match line.strip_prefix('#') {
            Some(rest) if rest.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '[') => rest.to_owned(),
            _ => line.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_example_file_loads_cleanly_and_covers_every_key() {
    let mut loaded = Loaded::default();
    let path = Path::new("/example/.lp.toml");
    loaded.apply(path, EXAMPLE, &Source::User(path.to_path_buf()), true).expect("the file as shipped loads");
    assert!(loaded.warnings.is_empty() && loaded.config == Config::default(), "as shipped it sets nothing");

    let mut loaded = Loaded::default();
    loaded.apply(path, &uncommented_example(), &Source::User(path.to_path_buf()), true).expect("every setting enabled loads");
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    loaded.check_combinations().expect("the example values agree");
    for spec in KEYS {
        assert!(loaded.config.is_set(spec.key), "the example does not mention `{}`", spec.key);
    }
    assert!(loaded.config.solver().options.iter().any(|(name, _)| name == "threads"));

    // Settings with a built-in default show that default; the rest are illustrations.
    let illustrations = ["diagnostics.min_severity", "diagnostics.disabled", "solver.helper_path", "solver.options_file", "diff.rename"];
    let illustrations = [illustrations.as_slice(), &["solver.time_limit", "solver.probe_time_limit"]].concat();
    for spec in KEYS.iter().filter(|spec| !illustrations.contains(&spec.key)) {
        assert_eq!(loaded.config.values.get(spec.key).cloned(), (spec.default)(), "`{}` in the example is not its default", spec.key);
    }
}
