//! Wire-format tests: every fixture round-trips through the serde types
//! unchanged, and a foreign protocol version is rejected.

use std::path::PathBuf;

use lp_highs::protocol::{
    Certainty, Diagnose, ErrorKind, Event, Format, Mode, PROTOCOL_VERSION, Phase, Presolve, SolveRequest, SolveResponse, VerdictCode,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/protocol").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
}

/// Deserialise `name` into `T`, serialise it back and require the same JSON value.
fn round_trip<T: DeserializeOwned + Serialize>(name: &str) -> T {
    let text = fixture(name);
    let original: Value = serde_json::from_str(&text).expect("fixture is valid JSON");
    let typed: T = serde_json::from_str(&text).unwrap_or_else(|error| panic!("{name} does not deserialise: {error}"));
    let again = serde_json::to_value(&typed).expect("serialises");
    assert_eq!(again, original, "{name} changed in a round trip");
    typed
}

#[test]
fn requests_round_trip() {
    let minimal: SolveRequest = round_trip("request_minimal.json");
    assert_eq!(minimal.format, Format::Lp);
    assert_eq!(minimal.diagnose, Diagnose::Auto);
    assert!(minimal.validate().is_ok());

    let full: SolveRequest = round_trip("request_full.json");
    assert_eq!(full.format, Format::Mps);
    assert_eq!(full.diagnose, Diagnose::Never);
    assert!(full.include_log);
    assert_eq!(full.options.time_limit, Some(30.0));
    assert_eq!(full.options.presolve, Some(Presolve::Off));
    assert_eq!(full.options.threads, Some(2));
}

#[test]
fn a_probe_request_and_response_round_trip() {
    let request: SolveRequest = round_trip("request_probe.json");
    assert_eq!(request.mode, Mode::Probe);
    assert_eq!(request.options.mip_max_nodes, Some(500));
    assert!(request.validate().is_ok());

    let response: SolveResponse = round_trip("response_probe.json");
    assert!(response.validate().is_ok());
    assert!(response.result.is_none(), "a probe response carries no solve result");
    let probe = response.probe.expect("probe body");
    assert_eq!(probe.measured.fractional_families[0].family, "y");
    assert_eq!(probe.verdicts[0].code, VerdictCode::WeakBound);
    assert_eq!(probe.verdicts[0].certainty, Certainty::Heuristic);
}

#[test]
fn a_response_carries_exactly_one_body() {
    let both = fixture("response_optimal.json").replacen("\"result\"", "\"probe\":null,\"result\"", 1);
    assert!(SolveResponse::from_json(&both).is_ok(), "an explicit null probe is no probe");
    let mut value: Value = serde_json::from_str(&fixture("response_probe.json")).expect("valid");
    let result: Value = serde_json::from_str::<Value>(&fixture("response_optimal.json")).expect("valid")["result"].clone();
    value["result"] = result;
    assert!(SolveResponse::from_json(&value.to_string()).is_err(), "a result and a probe together are inconsistent");
}

#[test]
fn the_protocol_is_version_two_and_still_speaks_version_one() {
    assert_eq!(PROTOCOL_VERSION, 2, "fixtures and the version-1 handling below assume it");
    let solve = r#"{"protocol":1,"format":"lp","text":"x"}"#;
    assert_eq!(SolveRequest::from_json(solve).expect("version 2 only added probing").mode, Mode::Solve);
    let probe = r#"{"protocol":1,"mode":"probe","format":"lp","text":"x"}"#;
    assert!(SolveRequest::from_json(probe).is_err(), "a version-1 request cannot probe");
    let nodes = r#"{"protocol":1,"format":"lp","text":"x","options":{"mipMaxNodes":5}}"#;
    assert!(SolveRequest::from_json(nodes).is_err(), "mipMaxNodes is a version-2 option");
    assert!(SolveRequest::from_json(r#"{"protocol":0,"format":"lp","text":"x"}"#).is_err());
    let optimal = fixture("response_optimal.json").replacen("\"protocol\":2", "\"protocol\":1", 1);
    assert!(SolveResponse::from_json(&optimal).is_ok(), "a version-1 solve response is accepted");
    let probe = fixture("response_probe.json").replacen("\"protocol\":2", "\"protocol\":1", 1);
    assert!(SolveResponse::from_json(&probe).is_err(), "a version-1 response carries no probe");
}

#[test]
fn an_out_of_range_node_limit_is_rejected() {
    let text = r#"{"protocol":2,"mode":"probe","format":"lp","text":"x","options":{"mipMaxNodes":4294967295}}"#;
    assert!(SolveRequest::from_json(text).is_err());
}

#[test]
fn defaults_apply_when_fields_are_missing() {
    let request = SolveRequest::from_json(r#"{"protocol":2,"format":"lp","text":"x"}"#).expect("optional fields default");
    assert_eq!(request.diagnose, Diagnose::Auto);
    assert_eq!(request.mode, Mode::Solve, "a request without a mode is a solve");
    assert!(!request.include_log);
    assert_eq!(request.options, lp_highs::protocol::SolveOptions::default());
}

#[test]
fn responses_round_trip() {
    for name in ["response_optimal.json", "response_mip.json", "response_infeasible_iis.json", "response_infeasible_elastic.json"] {
        let response: SolveResponse = round_trip(name);
        assert!(response.ok, "{name}");
        assert!(response.validate().is_ok(), "{name}");
    }
    let error: SolveResponse = round_trip("response_error.json");
    assert!(!error.ok);
    assert_eq!(error.error.expect("error body").kind, ErrorKind::UnsupportedModel);
}

#[test]
fn mip_responses_omit_duals() {
    let response: SolveResponse = round_trip("response_mip.json");
    let result = response.result.expect("result");
    assert!(result.variables.iter().all(|variable| variable.reduced_cost.is_none()));
    assert!(result.constraints.iter().all(|constraint| constraint.dual.is_none()));
}

#[test]
fn events_round_trip() {
    let event: Event = round_trip("event_phase.json");
    assert_eq!(event, Event::Phase { phase: Phase::Building, elapsed_ms: 12 });
    assert_eq!(Event::from_line(&event.to_line()), Some(event));
    assert_eq!(Event::from_line("warning: something else"), None, "non-event stderr is not an event");
}

#[test]
fn a_foreign_protocol_version_is_rejected() {
    let error = SolveRequest::from_json(&fixture("request_wrong_protocol.json")).expect_err("protocol 3 must be refused");
    assert!(error.to_string().contains("unsupported protocol 3"), "{error}");
    let error = SolveResponse::from_json(&fixture("response_wrong_protocol.json")).expect_err("protocol 3 must be refused");
    assert!(error.to_string().contains("unsupported protocol 3"), "{error}");
}

#[test]
fn malformed_and_inconsistent_messages_are_rejected() {
    assert!(SolveRequest::from_json("not json").is_err());
    assert!(SolveRequest::from_json(r#"{"protocol":2,"format":"xml","text":""}"#).is_err(), "unknown format");
    assert!(SolveRequest::from_json(r#"{"protocol":2,"format":"lp","text":"","options":{"timeLimit":-1}}"#).is_err(), "negative limit");
    assert!(SolveResponse::from_json(r#"{"protocol":2,"ok":true}"#).is_err(), "ok without a result");
    assert!(SolveResponse::from_json(r#"{"protocol":2,"ok":false}"#).is_err(), "failure without an error");
}
