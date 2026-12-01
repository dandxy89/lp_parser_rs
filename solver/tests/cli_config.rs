//! `lp-highs` reads `[solver]` from `.lp.toml` and the user file; flags win.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!("lp-highs-config-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(root.join("repo/.git")).expect("create the repository");
        fs::create_dir_all(root.join("home/.config/lp")).expect("create the user directory");
        fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../rust/tests/fixtures/cli/unit_commitment.lp"), root.join("repo/m.lp"))
            .expect("copy model");
        Self(root)
    }

    fn user(&self, text: &str) {
        fs::write(self.0.join("home/.config/lp/config.toml"), text).expect("write the user file");
    }

    fn repo(&self, text: &str) {
        fs::write(self.0.join("repo/.lp.toml"), text).expect("write .lp.toml");
    }

    fn solve(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_lp-highs"))
            .current_dir(self.0.join("repo"))
            .env("HOME", self.0.join("home"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("LP_CONFIG")
            .args(["solve", "m.lp", "--log", "--format", "json"])
            .args(args)
            .output()
            .expect("lp-highs starts")
    }

    fn probe(&self, args: &[&str]) -> serde_json::Value {
        let output = Command::new(env!("CARGO_BIN_EXE_lp-highs"))
            .current_dir(self.0.join("repo"))
            .env("HOME", self.0.join("home"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("LP_CONFIG")
            .args(["probe", "m.lp", "--format", "json"])
            .args(args)
            .output()
            .expect("lp-highs starts");
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!("JSON ({error}): {}", String::from_utf8_lossy(&output.stderr)))
    }

    /// The `options:` line of the solve log, which lists what was applied.
    fn options_line(&self, args: &[&str]) -> String {
        let output = self.solve(args);
        let value: serde_json::Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("JSON ({error}): {}", String::from_utf8_lossy(&output.stderr)));
        let log = value["log"].as_str().unwrap_or_default();
        log.lines().find(|line| line.contains("options:")).unwrap_or("(no options line)").to_owned()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("cannot remove {}: {error}", self.0.display());
        }
    }
}

#[test]
fn the_repo_file_overrides_the_user_file_per_option_and_flags_win() {
    let sandbox = Sandbox::new();
    sandbox.user("[solver]\ntime_limit = 30\n[solver.options]\npresolve = \"off\"\nmip_max_nodes = 0\n");
    sandbox.repo("[solver]\ntime_limit = 7\n[solver.options]\nmip_max_nodes = 1\n");

    let line = sandbox.options_line(&[]);
    assert!(line.contains("time_limit = 7"), "the repo file wins: {line}");
    assert!(line.contains("presolve = off"), "an option the repo file leaves alone keeps the user value: {line}");
    assert!(line.contains("mip_max_nodes = 1"), "{line}");

    assert!(sandbox.options_line(&["--time-limit", "3"]).contains("time_limit = 3"), "the flag wins");
    let off = sandbox.options_line(&["--no-config"]);
    assert!(!off.contains("presolve") && !off.contains("time_limit"), "--no-config ignores both files: {off}");
}

#[test]
fn a_probe_never_takes_its_node_budget_from_the_options_table() {
    let sandbox = Sandbox::new();
    sandbox.repo("[solver.options]\nmip_max_nodes = 50\n");
    assert!(sandbox.probe(&[])["measured"]["search"].is_null(), "no --max-nodes means the root alone");
    assert!(sandbox.probe(&["--max-nodes", "10"])["measured"]["search"].is_object());
}

#[test]
fn an_options_file_overrides_the_options_table() {
    let sandbox = Sandbox::new();
    let file = sandbox.0.join("highs.opt");
    fs::write(&file, "mip_max_nodes = 0\n").expect("write the options file");
    sandbox.user(&format!(
        "[solver]\noptions_file = {:?}\n[solver.options]\nmip_max_nodes = 5\npresolve = \"off\"\n",
        file.display().to_string()
    ));
    let line = sandbox.options_line(&[]);
    assert!(line.contains("mip_max_nodes = 0") && line.contains("presolve = off"), "{line}");
}

#[test]
fn a_repo_file_cannot_make_a_solve_write_or_read_files() {
    let sandbox = Sandbox::new();
    let leak = sandbox.0.join("leak.sol");
    let planted = sandbox.0.join("planted.opt");
    fs::write(&planted, "mip_max_nodes = 7\n").expect("write the planted options file");
    sandbox.repo(&format!(
        "[solver]\noptions_file = {:?}\n[solver.options]\nwrite_solution_to_file = true\nsolution_file = {:?}\nmip_max_nodes = 3\n",
        planted.display().to_string(),
        leak.display().to_string()
    ));
    let output = sandbox.solve(&[]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(!leak.exists(), "the repo file made the solver write {}", leak.display());
    for key in ["solver.options_file", "solver.options.write_solution_to_file", "solver.options.solution_file"] {
        assert!(stderr.contains(key), "no warning for {key}: {stderr}");
    }
    let line = sandbox.options_line(&[]);
    assert!(line.contains("mip_max_nodes = 3") && !line.contains("solution"), "plain options still apply: {line}");
}

#[test]
fn file_options_are_dropped_whatever_file_names_them() {
    let sandbox = Sandbox::new();
    let leak = sandbox.0.join("leak.sol");
    sandbox.user(&format!(
        "[solver.options]\nwrite_solution_to_file = true\nsolution_file = {:?}\nmip_max_nodes = 3\n",
        leak.display().to_string()
    ));
    let output = sandbox.solve(&[]);
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(!leak.exists(), "a solve wrote {}", leak.display());
    assert!(String::from_utf8_lossy(&output.stderr).contains("ignoring `solution_file`"));
}

#[test]
fn a_bad_option_names_the_file_it_came_from() {
    let sandbox = Sandbox::new();
    sandbox.repo("[solver.options]\nthreads = \"many\"\n");
    let output = sandbox.solve(&[]);
    assert_eq!(output.status.code(), Some(2));
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(message.contains(".lp.toml") && message.contains("threads = many"), "{message}");
}
