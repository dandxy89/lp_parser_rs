//! `lp_diff` reads `.lp.toml` and lets flags override it.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

struct Repo(PathBuf);

impl Repo {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!("lp-diff-config-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(root.join(".git")).expect("create the repository");
        let model = "Minimize\n obj: x + y\nSubject To\n c1: x + y >= 10\nBounds\n x <= 5\nEnd\n";
        fs::write(root.join("a.lp"), model).expect("write a.lp");
        fs::write(root.join("b.lp"), model.replace(">= 10", ">= 10.5")).expect("write b.lp");
        Self(root)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_lp_diff"))
            .current_dir(&self.0)
            .env("HOME", self.0.join("home"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("LP_CONFIG")
            .args(["--summary", "--theme", "mono"])
            .args(args)
            .args(["a.lp", "b.lp"])
            .output()
            .expect("lp_diff starts")
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("cannot remove {}: {error}", self.0.display());
        }
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn the_repo_file_sets_the_tolerance_and_a_flag_overrides_it() {
    let repo = Repo::new();
    assert!(stdout(&repo.run(&[])).contains("Total: 1 changes"));

    fs::write(repo.0.join(".lp.toml"), "[diff]\nabs_tol = 1.0\n").expect("write .lp.toml");
    let configured = stdout(&repo.run(&[]));
    assert!(configured.contains("Options: abs_tol=1") && configured.contains("Total: 0 changes"), "{configured}");

    assert!(stdout(&repo.run(&["--abs-tol", "0"])).contains("Total: 1 changes"), "the flag wins over the file");
    assert!(stdout(&repo.run(&["--no-config"])).contains("Total: 1 changes"), "--no-config ignores the file");
}

#[test]
fn a_bad_value_names_the_file_key_and_value() {
    let repo = Repo::new();
    fs::write(repo.0.join(".lp.toml"), "[diff]\nrel_tol = -2\n").expect("write .lp.toml");
    let output = repo.run(&[]);
    assert!(!output.status.success());
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(message.contains(".lp.toml") && message.contains("diff.rel_tol") && message.contains("-2"), "{message}");
}

#[test]
fn a_parse_error_is_printed_readably_and_exits_with_one() {
    let repo = Repo::new();
    fs::write(repo.0.join("bad.lp"), "Minimize\n obj: x\nSubject To\n c1: x >= \nEnd\n").expect("write bad.lp");
    let output = Command::new(env!("CARGO_BIN_EXE_lp_diff"))
        .current_dir(&repo.0)
        .env("HOME", repo.0.join("home"))
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("LP_CONFIG")
        .args(["--summary", "--theme", "mono", "bad.lp"])
        .output()
        .expect("lp_diff starts");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("error: failed to parse"), "{stderr}");
    assert!(stderr.contains('\n') && !stderr.contains("\\n"), "line breaks must be real: {stderr}");
    assert!(!stderr.contains("\\\""), "quotes must not be escaped: {stderr}");
}

#[test]
fn a_bad_config_value_is_printed_readably_and_exits_with_one() {
    let repo = Repo::new();
    fs::write(repo.0.join(".lp.toml"), "[tui]\nreduce_motion = \"yes\"\n").expect("write .lp.toml");
    let output = repo.run(&[]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("error: "), "{stderr}");
    assert!(stderr.contains("tui.reduce_motion"), "{stderr}");
    assert!(!stderr.contains("Invalid {"), "the Debug form leaked: {stderr}");
}
