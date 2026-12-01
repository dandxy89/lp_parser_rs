//! Black-box tests of `lp_parser diagnostics`: JSON shape, filters and exit codes.

use std::process::{Command, Output};

use serde_json::Value;

const UNIT_COMMITMENT: &str = "tests/fixtures/cli/unit_commitment.lp";
const INFEASIBLE_BOUNDS: &str = "tests/fixtures/cli/infeasible_bounds.lp";

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lp_parser")).current_dir(env!("CARGO_MANIFEST_DIR")).args(args).output().expect("lp_parser starts")
}

fn json(args: &[&str]) -> (Option<i32>, Value) {
    let output = run(args);
    let value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("stdout is JSON ({error}): {}", String::from_utf8_lossy(&output.stdout)));
    (output.status.code(), value)
}

fn codes(value: &Value) -> Vec<&str> {
    value["diagnostics"].as_array().expect("diagnostics array").iter().map(|d| d["code"].as_str().expect("code")).collect()
}

#[test]
fn json_carries_the_full_finding_shape_and_the_census() {
    let (code, value) = json(&["diagnostics", UNIT_COMMITMENT, "--format", "json"]);
    assert_eq!(code, Some(0));
    for key in ["file", "summary", "diagnostics", "truncated", "mipStructure"] {
        assert!(value.get(key).is_some(), "missing {key}");
    }
    assert_eq!(value["summary"]["error"], 0);
    assert_eq!(value["summary"]["total"], value["diagnostics"].as_array().unwrap().len());

    let loose = value["diagnostics"].as_array().unwrap().iter().find(|d| d["code"] == "big-m-loose").expect("a loose big-M finding");
    assert_eq!(loose["severity"], "Info");
    assert_eq!(loose["certainty"], "proven");
    assert_eq!(loose["category"], "performance");
    assert_eq!(loose["subject"]["kind"], "Constraint");
    assert!(loose["related"].as_array().is_some_and(|related| !related.is_empty()));
    assert!(loose["explanation"].is_string());
    assert_eq!(loose["suggestion"]["coefficientOf"].as_str().map(|v| v.starts_with('u')), Some(true));
    assert!(loose["suggestion"]["proposed"].is_number());

    assert_eq!(value["mipStructure"]["binaryVariables"], 6);
    assert!(value["mipStructure"]["rows"].as_array().unwrap().iter().any(|row| row["class"] == "big-M"));
}

#[test]
fn the_unbounded_big_m_is_a_warning_without_a_suggestion() {
    let (code, value) = json(&["diagnostics", UNIT_COMMITMENT, "--format", "json", "--code", "big-m-unbounded"]);
    assert_eq!(code, Some(0), "a warning does not fail the run");
    let findings = value["diagnostics"].as_array().unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0]["severity"], "Warning");
    assert_eq!(findings[0]["subject"]["name"], "ramp");
    assert!(findings[0].get("suggestion").is_none());
}

#[test]
fn filters_narrow_the_findings() {
    let (_, all) = json(&["diagnostics", UNIT_COMMITMENT, "--format", "json"]);
    let (_, warnings) = json(&["diagnostics", UNIT_COMMITMENT, "--format", "json", "--min-severity", "warning"]);
    assert_eq!(codes(&warnings), ["big-m-unbounded"]);
    assert!(codes(&all).len() > 1);

    let (_, loose) = json(&["diagnostics", UNIT_COMMITMENT, "--format", "json", "--code", "big-m-loose"]);
    assert!(!codes(&loose).is_empty() && codes(&loose).iter().all(|code| *code == "big-m-loose"));

    let (_, two) = json(&["diagnostics", UNIT_COMMITMENT, "--format", "json", "--code", "big-m-loose", "--code", "big-m-unbounded"]);
    assert!(codes(&two).contains(&"big-m-unbounded") && codes(&two).contains(&"big-m-loose"));

    let (_, performance) = json(&["diagnostics", UNIT_COMMITMENT, "--format", "json", "--category", "performance"]);
    assert!(performance["diagnostics"].as_array().unwrap().iter().all(|d| d["category"] == "performance"));

    let (_, heuristic) = json(&["diagnostics", UNIT_COMMITMENT, "--format", "json", "--certainty", "heuristic"]);
    assert!(heuristic["diagnostics"].as_array().unwrap().iter().all(|d| d["certainty"] == "heuristic"));
}

#[test]
fn config_flags_reach_the_checks() {
    let (_, strict) = json(&["diagnostics", UNIT_COMMITMENT, "--format", "json", "--code", "big-m-loose", "--big-m-ratio", "1000"]);
    assert!(codes(&strict).is_empty(), "no row is 1000x loose");
    let (_, capped) = json(&["diagnostics", UNIT_COMMITMENT, "--format", "json", "--max-per-code", "1"]);
    assert!(!capped["truncated"].as_array().unwrap().is_empty(), "a cap of one truncates a repeated code");
}

#[test]
fn error_findings_exit_one_and_clean_models_exit_zero() {
    let (code, value) = json(&["diagnostics", INFEASIBLE_BOUNDS, "--format", "json"]);
    assert_eq!(code, Some(1));
    assert_eq!(value["summary"]["error"], 1);
    assert_eq!(codes(&value), ["invalid-bounds"]);
    assert_eq!(run(&["diagnostics", UNIT_COMMITMENT]).status.code(), Some(0));
    // The gate follows the filtered output: filtering the error away exits 0.
    assert_eq!(run(&["diagnostics", INFEASIBLE_BOUNDS, "--code", "fixed-variable"]).status.code(), Some(0));
}

#[test]
fn failures_exit_two() {
    assert_eq!(run(&["diagnostics", "tests/fixtures/cli/missing.lp"]).status.code(), Some(2));
    assert_eq!(run(&["diagnostics", UNIT_COMMITMENT, "--code", "no-such-code"]).status.code(), Some(2));
    assert_eq!(run(&["diagnostics", UNIT_COMMITMENT, "--integrality-tolerance", "2"]).status.code(), Some(2));
}

#[test]
fn text_and_yaml_render_and_output_writes_a_file() {
    let text = run(&["diagnostics", UNIT_COMMITMENT]);
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(stdout.contains("[WARNING] big-m-unbounded"), "{stdout}");
    assert!(stdout.contains("suggest: change the coefficient of"), "{stdout}");
    assert!(stdout.contains("MIP structure: 6 binary"), "{stdout}");

    let yaml = run(&["diagnostics", UNIT_COMMITMENT, "--format", "yaml"]);
    assert!(String::from_utf8_lossy(&yaml.stdout).contains("big-m-loose"));

    let path = std::env::temp_dir().join(format!("lp_parser_diagnostics_{}.json", std::process::id()));
    let path_str = path.to_str().expect("UTF-8 temp path");
    let written = run(&["diagnostics", UNIT_COMMITMENT, "--format", "json", "--output", path_str]);
    assert_eq!(written.stdout, b"", "stdout stays empty when --output is set");
    let content = std::fs::read_to_string(&path).expect("output file written");
    std::fs::remove_file(&path).expect("temp file removed");
    assert!(serde_json::from_str::<Value>(&content).is_ok());
}
