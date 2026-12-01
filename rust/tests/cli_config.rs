//! Black-box tests of the configuration file in `lp_parser`: layering,
//! precedence against flags, and the `config` subcommand.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::Value;

const FIXTURE: &str = "tests/fixtures/cli/unit_commitment.lp";

/// A scratch home directory and repository, removed on drop.
struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!("lp-cli-config-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(root.join("home")).expect("create home");
        fs::create_dir_all(root.join("repo/.git")).expect("create repo");
        fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE), root.join("repo/model.lp")).expect("copy the model");
        Self { root }
    }

    fn user_file(&self, text: &str) {
        let path = self.root.join("home/.config/lp/config.toml");
        fs::create_dir_all(path.parent().expect("parent")).expect("create the user directory");
        fs::write(path, text).expect("write the user file");
    }

    fn repo_file(&self, text: &str) {
        fs::write(self.root.join("repo/.lp.toml"), text).expect("write the repo file");
    }

    fn model(&self) -> String {
        self.root.join("repo/model.lp").display().to_string()
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_lp_parser"))
            .current_dir(self.root.join("repo"))
            .env("HOME", self.root.join("home"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("LP_CONFIG")
            .args(args)
            .output()
            .expect("lp_parser starts")
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = self.run(args);
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("stdout is JSON ({error}): {}\n{}", String::from_utf8_lossy(&output.stdout), stderr(&output)))
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.root) {
            eprintln!("cannot remove {}: {error}", self.root.display());
        }
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn codes(value: &Value) -> Vec<String> {
    value["diagnostics"].as_array().expect("diagnostics").iter().map(|d| d["code"].as_str().expect("code").to_owned()).collect()
}

#[test]
fn a_repo_file_disables_a_code_and_raises_the_big_m_ratio() {
    let sandbox = Sandbox::new();
    let before = codes(&sandbox.json(&["diagnostics", &sandbox.model(), "--format", "json"]));
    assert!(before.contains(&"big-m-loose".to_owned()) && before.contains(&"singleton-row".to_owned()));

    sandbox.repo_file("[diagnostics]\ndisabled = [\"singleton-row\"]\nbig_m_min_ratio = 3.0\n");
    let after = codes(&sandbox.json(&["diagnostics", &sandbox.model(), "--format", "json"]));
    assert!(!after.contains(&"singleton-row".to_owned()), "disabled by the repo file: {after:?}");
    assert!(!after.contains(&"big-m-loose".to_owned()), "2.5x is under the raised 3x ratio: {after:?}");
    assert!(after.contains(&"big-m-unbounded".to_owned()), "other findings stay");
}

#[test]
fn flags_override_files_and_no_config_ignores_them() {
    let sandbox = Sandbox::new();
    sandbox.repo_file("[diagnostics]\ndisabled = [\"singleton-row\"]\nbig_m_min_ratio = 3.0\n");

    let flag = codes(&sandbox.json(&["diagnostics", &sandbox.model(), "--format", "json", "--big-m-ratio", "2"]));
    assert!(flag.contains(&"big-m-loose".to_owned()), "the flag lowers the ratio again: {flag:?}");
    assert!(!flag.contains(&"singleton-row".to_owned()), "keys the flag leaves alone keep the file value");

    let explicit = codes(&sandbox.json(&["diagnostics", &sandbox.model(), "--format", "json", "--code", "singleton-row"]));
    assert_eq!(explicit, vec!["singleton-row"; 3], "an explicit --code overrides `disabled`");

    let none = codes(&sandbox.json(&["--no-config", "diagnostics", &sandbox.model(), "--format", "json"]));
    assert!(none.contains(&"big-m-loose".to_owned()) && none.contains(&"singleton-row".to_owned()));
}

#[test]
fn the_repo_file_overrides_the_user_file_key_by_key() {
    let sandbox = Sandbox::new();
    sandbox.user_file("[diagnostics]\nbig_m_min_ratio = 3.0\nmin_severity = \"warning\"\n");
    sandbox.repo_file("[diagnostics]\nbig_m_min_ratio = 2.0\n");
    let value = sandbox.json(&["diagnostics", &sandbox.model(), "--format", "json"]);
    let found = codes(&value);
    assert!(!found.contains(&"big-m-loose".to_owned()), "min_severity from the user file hides info findings: {found:?}");
    assert_eq!(found, vec!["big-m-unbounded"]);

    let config = sandbox.json(&["config", "--format", "json", "--model", &sandbox.model()]);
    let ratio = config["settings"].as_array().unwrap().iter().find(|s| s["key"] == "diagnostics.big_m_min_ratio").unwrap().clone();
    assert_eq!(ratio["value"], 2.0);
    assert_eq!(ratio["source"]["kind"], "repo");
    assert!(ratio["source"]["path"].as_str().unwrap().ends_with("repo/.lp.toml"));
    let severity = config["settings"].as_array().unwrap().iter().find(|s| s["key"] == "diagnostics.min_severity").unwrap().clone();
    assert_eq!(severity["source"]["kind"], "user");
}

#[test]
fn a_bad_value_fails_naming_file_key_and_value() {
    let sandbox = Sandbox::new();
    sandbox.repo_file("[diagnostics]\nbig_m_min_ratio = 0.5\n");
    let output = sandbox.run(&["diagnostics", &sandbox.model()]);
    assert_eq!(output.status.code(), Some(2));
    let message = stderr(&output);
    assert!(message.contains(".lp.toml") && message.contains("diagnostics.big_m_min_ratio") && message.contains("0.5"), "{message}");
    assert!(sandbox.run(&["--no-config", "diagnostics", &sandbox.model()]).status.success(), "--no-config skips the bad file");
}

#[test]
fn an_unknown_key_warns_on_stderr_and_still_runs() {
    let sandbox = Sandbox::new();
    sandbox.repo_file("[diagnostics]\nbig_m_ratio = 3.0\n");
    let output = sandbox.run(&["diagnostics", &sandbox.model()]);
    assert!(output.status.success());
    let message = stderr(&output);
    assert!(message.contains("unknown key `diagnostics.big_m_ratio`") && message.contains(".lp.toml"), "{message}");
    assert!(sandbox.run(&["--quiet", "diagnostics", &sandbox.model()]).stderr.is_empty(), "--quiet silences the warning");
}

#[test]
fn analyze_and_diff_read_their_settings() {
    let sandbox = Sandbox::new();
    sandbox.repo_file("[diagnostics]\nlarge_rhs_threshold = 10.0\n[diff]\nabs_tol = 5.0\nrename = [[\"u(\\\\d)\", \"b$1\"]]\n");
    let issues = |extra: &[&str]| {
        let mut args = vec!["analyze", "--issues-only", "--format", "json"];
        args.extend_from_slice(extra);
        let model = sandbox.model();
        args.push(&model);
        sandbox.json(&args).to_string()
    };
    assert!(issues(&[]).contains("Large RHS"), "the repo file lowers the threshold to 10");
    assert!(!issues(&["--large-rhs-threshold", "1e9"]).contains("Large RHS"), "a flag wins over the file");

    let model = sandbox.model();
    let diff = sandbox.json(&["diff", &model, &model, "--format", "json"]);
    assert_eq!(diff["abs_tol"], 5.0);
    assert_eq!(diff["rename_rule_count"], 1);
    let overridden = sandbox.json(&["diff", &model, &model, "--format", "json", "--abs-tol", "0"]);
    assert_eq!(overridden["abs_tol"], 0.0);
}

#[test]
fn lp_config_replaces_the_discovered_files() {
    let sandbox = Sandbox::new();
    sandbox.repo_file("[diagnostics]\nbig_m_min_ratio = 3.0\n");
    let explicit = sandbox.root.join("ci.toml");
    fs::write(&explicit, "[diagnostics]\nmax_per_code = 1\n").expect("write ci.toml");
    let output = Command::new(env!("CARGO_BIN_EXE_lp_parser"))
        .current_dir(sandbox.root.join("repo"))
        .env("HOME", sandbox.root.join("home"))
        .env("LP_CONFIG", &explicit)
        .args(["config", "--format", "json", "--model", &sandbox.model()])
        .output()
        .expect("lp_parser starts");
    let value: Value = serde_json::from_slice(&output.stdout).expect("JSON");
    let setting = |key: &str| value["settings"].as_array().unwrap().iter().find(|s| s["key"] == key).unwrap().clone();
    assert_eq!(setting("diagnostics.max_per_code")["source"]["kind"], "LP_CONFIG");
    assert_eq!(setting("diagnostics.big_m_min_ratio")["source"]["kind"], "default", "the repo file is not read");
}

#[test]
fn the_config_command_prints_text_with_sources() {
    let sandbox = Sandbox::new();
    sandbox.repo_file("[tui]\ntheme = \"mono\"\n");
    let output = sandbox.run(&["config", "--model", &sandbox.model()]);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(text.contains("[tui]") && text.contains("theme") && text.contains("= \"mono\""), "{text}");
    assert!(text.contains("repo ") && text.contains(".lp.toml"), "{text}");
    assert!(text.contains("big_m_min_ratio") && text.contains("= 2.0") && text.contains("# default"), "{text}");
}

#[test]
fn config_path_and_init_never_overwrite() {
    let sandbox = Sandbox::new();
    let path = sandbox.run(&["config", "path", "--model", &sandbox.model()]);
    let text = String::from_utf8_lossy(&path.stdout).into_owned();
    assert!(text.contains("config.toml") && text.contains("(missing)"), "{text}");

    let init = sandbox.run(&["config", "init", "--repo", "--model", &sandbox.model()]);
    assert!(init.status.success(), "{}", stderr(&init));
    let written = sandbox.root.join("repo/.lp.toml");
    assert!(fs::read_to_string(&written).expect("starter").contains("[diagnostics]"));
    fs::write(&written, "[tui]\nascii = true\n").expect("edit");
    let again = sandbox.run(&["config", "init", "--repo", "--model", &sandbox.model()]);
    assert_eq!(again.status.code(), Some(2));
    assert_eq!(fs::read_to_string(&written).expect("kept"), "[tui]\nascii = true\n");

    let user = sandbox.run(&["config", "init", "--user"]);
    assert!(user.status.success(), "{}", stderr(&user));
    assert!(sandbox.root.join("home/.config/lp/config.toml").is_file());
}
