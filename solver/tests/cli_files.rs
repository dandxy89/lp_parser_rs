//! Black-box tests of the file-based `lp-highs` subcommands.

use std::process::{Command, Output};

use serde_json::Value;

// One copy of this model, shared with the lp_parser CLI tests, lives in the library crate.
const UNIT_COMMITMENT: &str = "../rust/tests/fixtures/cli/unit_commitment.lp";
const INFEASIBLE: &str = "tests/fixtures/cli/infeasible.lp";
const UNBOUNDED: &str = "tests/fixtures/cli/unbounded.lp";
const PRODUCTION: &str = "tests/fixtures/cli/production.lp";

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lp-highs")).current_dir(env!("CARGO_MANIFEST_DIR")).args(args).output().expect("lp-highs starts")
}

fn json(args: &[&str]) -> Value {
    let output = run(args);
    assert_eq!(output.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("stdout is JSON ({error}): {}", String::from_utf8_lossy(&output.stdout)))
}

fn names(value: &Value) -> Vec<&str> {
    value.as_array().expect("array").iter().map(|item| item["name"].as_str().expect("name")).collect()
}

#[test]
fn solve_reports_a_mip_solution_from_a_path() {
    let value = json(&["solve", UNIT_COMMITMENT, "--format", "json"]);
    assert_eq!(value["status"], "Optimal");
    assert_eq!(value["objectiveValue"], 6150.0);
    assert!(value["variables"].as_array().unwrap().iter().any(|v| v["name"] == "u1" && v["value"] == 1.0));
    assert!(value["infeasibility"].is_null());
}

#[test]
fn solve_text_is_readable_and_gives_duals_for_an_lp() {
    let output = run(&["solve", PRODUCTION]);
    assert_eq!(output.status.code(), Some(0));
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("Status: Optimal") && text.contains("Objective: 12") && text.contains("cap activity 4 dual 3"), "{text}");
}

#[test]
fn an_infeasible_solve_carries_the_diagnosis_and_still_exits_zero() {
    let value = json(&["solve", INFEASIBLE, "--format", "json"]);
    assert_eq!(value["status"], "Infeasible");
    assert_eq!(value["infeasibility"]["method"], "iis");
    assert_eq!(names(&value["infeasibility"]["constraints"]), ["c1", "c2"]);
    let skipped = json(&["solve", INFEASIBLE, "--format", "json", "--no-diagnose"]);
    assert!(skipped["infeasibility"].is_null());
}

#[test]
fn diagnose_and_iis_name_the_conflicting_rows() {
    let diagnosis = json(&["diagnose", INFEASIBLE, "--format", "json"]);
    assert_eq!(diagnosis["status"], "Infeasible");
    assert_eq!(names(&diagnosis["infeasibility"]["constraints"]), ["c1", "c2"]);
    let iis = json(&["iis", INFEASIBLE, "--format", "json"]);
    assert_eq!(iis["empty"], false);
    assert_eq!(names(&iis["rows"]), ["c1", "c2"]);
    assert_eq!(json(&["iis", PRODUCTION, "--format", "json"])["empty"], true);
}

#[test]
fn probe_returns_measurements_and_verdicts() {
    let value = json(&["probe", UNIT_COMMITMENT, "--format", "json", "--max-nodes", "10"]);
    assert_eq!(value["measured"]["integerColumns"], 6);
    assert!(value["measured"]["relaxationStatus"].is_string());
    assert!(value["verdicts"].is_array() && value["timings"].is_object());
    assert!(value["measured"]["search"].is_object(), "a node budget runs the search");
}

#[test]
fn ray_ranging_and_presolve_answer_from_the_model() {
    let ray = json(&["ray", UNBOUNDED, "--format", "json"]);
    assert_eq!(ray["unbounded"], true);
    assert_eq!(names(&ray["directions"]), ["x", "y"]);
    assert_eq!(json(&["ray", PRODUCTION, "--format", "json"])["unbounded"], false);

    let ranging = json(&["ranging", PRODUCTION, "--format", "json"]);
    assert_eq!(ranging["objectiveValue"], 12.0);
    assert_eq!(names(&ranging["costs"]), ["x", "y"]);
    assert_eq!(names(&ranging["rows"]), ["cap", "lim"]);

    let presolve = json(&["presolve", UNIT_COMMITMENT, "--format", "json"]);
    assert_eq!(presolve["rowsBefore"], 12);
    assert!(presolve["removedRows"].as_array().unwrap().iter().any(|row| row == "demand1"));
}

#[test]
fn options_flags_and_files_are_applied_and_validated() {
    let path = std::env::temp_dir().join(format!("lp_highs_options_{}.opt", std::process::id()));
    std::fs::write(&path, "# comment\ntime_limit = 5\nmip_rel_gap = 0.5\n").expect("options file written");
    let path_str = path.to_str().expect("UTF-8 temp path");
    let accepted = run(&["solve", UNIT_COMMITMENT, "--format", "json", "--options", path_str]);
    assert_eq!(accepted.status.code(), Some(0), "{}", String::from_utf8_lossy(&accepted.stderr));
    std::fs::write(&path, "no_such_option = 1\n").expect("options file rewritten");
    let rejected = run(&["solve", UNIT_COMMITMENT, "--format", "json", "--options", path_str]);
    let probe = run(&["probe", UNIT_COMMITMENT, "--format", "json", "--options", path_str]);
    std::fs::remove_file(&path).expect("options file removed");
    assert_eq!(rejected.status.code(), Some(1), "HiGHS refuses an unknown option");
    assert_eq!(probe.status.code(), Some(0), "a probe warns about an option it cannot honour and carries on");
    let warning = String::from_utf8_lossy(&probe.stderr);
    assert!(warning.contains("ignores the option(s) no_such_option"), "{warning}");
    assert_eq!(run(&["solve", UNIT_COMMITMENT, "--time-limit", "-1"]).status.code(), Some(2));
}

#[test]
fn a_probe_never_inherits_the_solve_node_limit() {
    let path = std::env::temp_dir().join(format!("lp_highs_probe_nodes_{}.opt", std::process::id()));
    std::fs::write(&path, "mip_max_nodes = 50\n").expect("options file written");
    let path_str = path.to_str().expect("UTF-8 temp path");
    let inherited = run(&["probe", UNIT_COMMITMENT, "--format", "json", "--options", path_str]);
    let explicit_zero = run(&["probe", UNIT_COMMITMENT, "--format", "json", "--options", path_str, "--max-nodes", "0"]);
    let flagged = json(&["probe", UNIT_COMMITMENT, "--format", "json", "--options", path_str, "--max-nodes", "10"]);
    std::fs::remove_file(&path).expect("options file removed");
    for output in [inherited, explicit_zero] {
        assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
        let value: Value = serde_json::from_slice(&output.stdout).expect("JSON");
        assert!(value["measured"]["search"].is_null(), "no --max-nodes means no search");
    }
    assert!(flagged["measured"]["search"].is_object(), "the flag sets the budget");
}

#[test]
fn bad_input_exits_two() {
    assert_eq!(run(&["solve", "tests/fixtures/cli/missing.lp"]).status.code(), Some(2));
    assert_eq!(run(&["probe", PRODUCTION]).status.code(), Some(2), "a probe needs integer columns");
    assert_eq!(run(&["solve"]).status.code(), Some(2), "bare solve reads a protocol request, and stdin here is empty");
}
