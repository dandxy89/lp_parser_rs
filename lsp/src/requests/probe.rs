//! `lp/probe`: root triage of a MIP through the `lp-highs` helper.
//!
//! The same helper process, protocol and cancellation as `lp/solve` (see
//! [`super::solve`]), but the helper is asked for a probe: it solves the LP
//! relaxation and the MIP's root and reports what it measured there, with a
//! few heuristic verdicts. Nothing is stored and no diagnostics change; the
//! result is read once.
//!
//! The input limit is the helper's own [`MAX_REQUEST_BYTES`], the same as a
//! solve: a probe reads the model once and never holds more than a solve.

use lp_highs::protocol::{DEFAULT_PROBE_TIME_LIMIT, Format, MAX_REQUEST_BYTES, Mode, ProbeOutcome, SolveRequest, SolveResponse};
use serde::Deserialize;
use serde_json::{Value, json};

use super::solve::SolverSettings;
use super::{DocumentRef, FailureKind, RequestError, Target};

/// What a client may set on a probe.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Options {
    /// Wall-clock limit in seconds for each solve of the probe.
    pub time_limit: Option<f64>,
    pub threads: Option<u32>,
    /// Nodes to search past the root (none by default).
    pub mip_max_nodes: Option<u32>,
}

/// Params of `lp/probe`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Params {
    /// Document and progress token.
    #[serde(flatten)]
    pub target: Target,
    #[serde(default)]
    pub options: Option<Options>,
}

/// The helper request for `text`. The time limit is the request's, else the
/// configured one capped at [`DEFAULT_PROBE_TIME_LIMIT`]: a probe runs several
/// solves, so the full solve limit would be far too generous.
///
/// # Errors
/// `-32602` for an invalid option, `tooLarge` when the text is over the protocol limit.
pub fn build_request(text: &str, params: &Params, settings: &SolverSettings) -> Result<SolveRequest, RequestError> {
    if text.len() > MAX_REQUEST_BYTES {
        return Err(RequestError::failed(
            FailureKind::TooLarge,
            format!("the model is {} bytes; the solver limit is {MAX_REQUEST_BYTES}", text.len()),
        ));
    }
    let options = params.options.clone().unwrap_or_default();
    if options.threads == Some(0) {
        return Err(RequestError::invalid("threads must be at least 1"));
    }
    let mut request = SolveRequest::new(Format::Lp, text);
    request.mode = Mode::Probe;
    request.options.time_limit = Some(options.time_limit.unwrap_or_else(|| settings.time_limit.min(DEFAULT_PROBE_TIME_LIMIT)));
    request.options.threads = options.threads;
    request.options.mip_max_nodes = options.mip_max_nodes;
    request.validate().map_err(|e| RequestError::invalid(e.to_string()))?;
    Ok(request)
}

/// The probe of a helper response, or the error it stands for.
///
/// # Errors
/// As [`super::solve::outcome`], and `solverFailed` when a successful response
/// carries a solve instead of a probe.
pub fn outcome(response: SolveResponse) -> Result<ProbeOutcome, RequestError> {
    if response.ok && response.probe.is_none() && response.result.is_some() {
        // A helper that ignored the mode: protocol 2 forbids it.
        return Err(RequestError::failed(FailureKind::SolverFailed, "the solver helper answered a probe with a solve result"));
    }
    match response.probe {
        Some(probe) if response.ok && response.error.is_none() => Ok(probe),
        _ => super::solve::outcome(response)
            .and_then(|_| Err(RequestError::failed(FailureKind::SolverFailed, "the solver helper sent an empty response"))),
    }
}

/// The `lp/probe` result: the helper's outcome plus `uri` and `version`.
///
/// # Panics
/// Never in practice: a probe outcome always serialises.
#[must_use]
pub fn result_json(document: &DocumentRef, outcome: &ProbeOutcome) -> Value {
    let mut value = serde_json::to_value(outcome).expect("a probe outcome always serialises");
    value["uri"] = json!(document.uri);
    value["version"] = json!(document.version);
    value
}

#[cfg(test)]
mod tests {
    use lp_highs::protocol::{
        Certainty, ErrorKind, PROTOCOL_VERSION, ProbeMeasured, ProbeTimings, ProbeVerdict, ProtocolError, SolverId, VerdictCode,
    };

    use super::super::testing::target;
    use super::*;

    fn params(options: Option<Options>) -> Params {
        Params { target: target(), options }
    }

    fn sample() -> ProbeOutcome {
        ProbeOutcome {
            solver: SolverId { name: "HiGHS".into(), version: "1.11.0".into(), helper: "lp-highs 0.1.0".into() },
            measured: ProbeMeasured {
                presolve: None,
                relaxation_status: "Optimal".into(),
                root_bound: Some(55.0),
                root_status: "ReachedSolutionLimit".into(),
                bound_after_cuts: Some(100.0),
                incumbent: Some(150.0),
                gap_after_cuts: Some(1.0 / 3.0),
                root_nodes: 1,
                integer_columns: 2,
                fractional_columns: 1,
                fractional_families: Vec::new(),
                families_truncated: false,
                search: None,
            },
            verdicts: vec![ProbeVerdict { code: VerdictCode::WeakBound, certainty: Certainty::Heuristic, message: "weak".into() }],
            timings: ProbeTimings::default(),
            notes: Vec::new(),
        }
    }

    #[test]
    fn a_probe_request_is_a_probe_with_a_capped_default_limit() {
        let request = build_request("min\nend", &params(None), &SolverSettings::default()).expect("valid");
        assert_eq!((request.protocol, request.mode), (PROTOCOL_VERSION, Mode::Probe));
        assert_eq!(request.options.time_limit, Some(DEFAULT_PROBE_TIME_LIMIT), "the 60 s solve limit is capped");
        assert_eq!(request.options.mip_max_nodes, None);

        let short = SolverSettings { time_limit: 5.0, ..SolverSettings::default() };
        assert_eq!(build_request("min\nend", &params(None), &short).expect("valid").options.time_limit, Some(5.0));

        let options = Options { time_limit: Some(2.0), threads: Some(2), mip_max_nodes: Some(500) };
        let request = build_request("min\nend", &params(Some(options)), &SolverSettings::default()).expect("valid");
        assert_eq!((request.options.time_limit, request.options.threads, request.options.mip_max_nodes), (Some(2.0), Some(2), Some(500)));
    }

    #[test]
    fn bad_options_are_invalid_params() {
        let settings = SolverSettings::default();
        for options in [
            Options { time_limit: Some(-1.0), ..Options::default() },
            Options { threads: Some(0), ..Options::default() },
            Options { mip_max_nodes: Some(u32::MAX), ..Options::default() },
        ] {
            assert!(matches!(build_request("min\nend", &params(Some(options)), &settings), Err(RequestError::InvalidParams(_))));
        }
    }

    #[test]
    fn oversized_models_are_too_large() {
        let text = "x".repeat(MAX_REQUEST_BYTES + 1);
        assert!(
            matches!(build_request(&text, &params(None), &SolverSettings::default()), Err(RequestError::Failed(f)) if f.kind == FailureKind::TooLarge)
        );
    }

    #[test]
    fn responses_map_to_probes_and_error_kinds() {
        assert_eq!(outcome(SolveResponse::success_probe(sample())).expect("ok").measured.incumbent, Some(150.0));

        let error = outcome(SolveResponse::failure(ErrorKind::UnsupportedModel, "indicator constraint 'ind' is not supported")).err();
        assert!(
            matches!(error, Some(RequestError::Failed(f)) if f.kind == FailureKind::UnsupportedModel && f.message.contains("indicator"))
        );

        let wrong = SolveResponse {
            protocol: PROTOCOL_VERSION,
            ok: true,
            result: None,
            probe: None,
            error: Some(ProtocolError { kind: ErrorKind::ParseError, message: "x".into() }),
        };
        assert!(matches!(outcome(wrong), Err(RequestError::Failed(f)) if f.kind == FailureKind::SolverFailed));
    }

    #[test]
    fn results_carry_uri_version_and_the_heuristic_label() {
        let document = DocumentRef::new(&"file:///t.lp".parse().expect("uri"), Some(3));
        let value = result_json(&document, &sample());
        assert_eq!((value["uri"].clone(), value["version"].clone()), (json!("file:///t.lp"), json!(3)));
        assert_eq!(value["measured"]["rootBound"], 55.0);
        assert_eq!(value["measured"]["boundAfterCuts"], 100.0);
        assert_eq!(value["verdicts"][0]["code"], "weakBound");
        assert_eq!(value["verdicts"][0]["certainty"], "heuristic");
    }
}
