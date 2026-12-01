# lp-highs

[HiGHS](https://highs.dev) solver integration for LP and MPS models parsed by
[`lp_parser_rs`](https://crates.io/crates/lp_parser_rs).

- `lp_highs::solve`: build a HiGHS model from an `LpProblem`, solve it (with
  cancellation and `highs.opt` support), and diagnose infeasibility by elastic
  relaxation.
- `lp_highs::query`: unbounded rays, irreducible infeasible subsystems (IIS)
  and ranging.
- `lp_highs::protocol`: the JSON protocol spoken by the `lp-highs` helper binary.
- `lp_highs::run_request`: one protocol request, end to end.

## Features

| Feature | Default | Effect |
|---|---|---|
| `highs` | yes | Links HiGHS (built from source: needs cmake, a C++ compiler and libclang). Enables `solve`, `query`, `run_request` and the `lp-highs` binary. |

Depend on the crate with `default-features = false` to get the `protocol`
module alone, with no C++ toolchain and no `lp_parser_rs` in the tree:

```toml
lp-highs = { version = "0.1", default-features = false }
```

## `lp-highs` from the command line

Every capability takes a file path (LP, or MPS with a `.mps` extension), so no JSON request is needed. `--format text` (default) is for people, `--format json` (with `--pretty`) for scripts and agents.

```sh
lp-highs solve model.lp --time-limit 60 --options highs.opt --format json
lp-highs probe model.lp --max-nodes 200          # root triage of a MIP
lp-highs diagnose model.lp                       # IIS, else the cheapest rows to relax
lp-highs iis model.lp                            # minimal conflicting rows and bounds
lp-highs ranging model.lp                        # cost and row-activity ranging
lp-highs ray model.lp                            # the ray an unbounded model runs along
lp-highs presolve model.lp                       # what HiGHS presolve removes
```

| Flag | Applies to | Effect |
|---|---|---|
| `-f, --format text\|json`, `--pretty` | all | Output format; `--pretty` indents JSON |
| `--time-limit S` | `solve`, `probe`, `diagnose` | Wall-clock limit in seconds (per stage for a probe: presolve, relaxation, root, search) |
| `--options FILE` | `solve`, `probe`, `diagnose` | `highs.opt`-style `key = value` file, applied on top of a `highs.opt` in the working directory; flags win. `solve` rejects an option HiGHS refuses (exit 1); `probe` honours only `time_limit`, `threads` and `presolve` and warns about the rest (its node budget is `--max-nodes`, never the file's `mip_max_nodes`) |
| `--mip-rel-gap`, `--presolve on\|off\|choose`, `--threads`, `--mip-max-nodes` | `solve` | Typed solver options |
| `--no-diagnose`, `--log` | `solve` | Skip the infeasibility diagnosis; include the HiGHS log |
| `--max-nodes N`, `--presolve`, `--threads` | `probe` | Nodes to search past the root (default 0) and the matching options |

JSON output: `solve` prints the protocol's `SolveOutcome` and `probe` its `ProbeOutcome` (field lists below); `diagnose` prints `{status, infeasibility}`; `iis`, `ranging`, `ray` and `presolve` print their lists (`rows`/`columns`, `costs`/`rows`, `directions`/`suspects`, `removedRows`/`removedCols`) plus `skippedSos` and `durationMs`; `iis`, `ranging` and `ray` add `relaxedIntegrality`, and `iis` and `ray` add `status`. An infinite number is `null`. The root README lists every field.

Exit codes: 0 when a result was written (infeasible and unbounded models included), 2 for usage errors, an unreadable or unparseable file, an unsupported model or a bad option value, 1 for solver or internal failure, and 130 after Ctrl-C. Ctrl-C (SIGINT, Unix) cancels a running `solve`, `probe` or `diagnose` cleanly, and a second Ctrl-C exits at once; `solve` and `diagnose` still print what they reached. `iis`, `ranging`, `ray` and `presolve` relax integrality (reported as `relaxedIntegrality`) and are not interruptible.

## The `lp-highs` helper (protocol)

```text
lp-highs info        one JSON object: name, version, protocol, HiGHS version
lp-highs --version   lp-highs <version>
lp-highs solve       (no arguments) one JSON request on stdin, one JSON response on stdout
```

The file-based commands above are unaffected; bare `solve` and `info` keep their protocol behaviour and exit codes.

Progress is streamed on stderr as one JSON object per line
(`{"event":"phase","phase":"building","elapsedMs":12}`; phases are `parsing`,
`building`, `solving`, `extracting`, `diagnosing`). The helper exits 0 whenever
it wrote a response (infeasible models included), 2 for usage and protocol
errors, and 1 for an internal failure. A `highs.opt` file in the working
directory applies to the solve. Killing the process cancels the solve entirely.

Request:

```json
{ "protocol": 2, "format": "lp", "text": "min\nobj: x\nst\nc1: x >= 1\nend",
  "options": { "timeLimit": 60, "mipRelGap": 0.01, "presolve": "choose", "threads": 4 },
  "diagnose": "auto", "includeLog": false }
```

Protocol 2 adds `"mode": "probe"` (default `"solve"`). A probe triages a MIP
at its root instead of solving it: the response carries `probe` rather than
`result`, with the LP relaxation's bound, the bound after the root's cuts, the
incumbent the root heuristics found, HiGHS presolve's reductions and the
fractional integer columns grouped by name family (all under `measured`),
plus `verdicts` (rules of thumb over those figures, each marked
`"certainty": "heuristic"`). `options.mipMaxNodes` lets a probe search that many
nodes past the root, which is what a symmetry verdict needs. A model with an
indicator, quadratic or semi-continuous construct, or with no integer
column, fails with `unsupportedModel`. A probe runs up to four stages (a presolve, the LP
relaxation, the root, and the search when `mipMaxNodes` is set), each with its
own `timeLimit` (30 s when unset), and the process can be killed to cancel it.

Version 2 only adds probing, so the helper still answers a version-1 solve
request, in version 1. A version-1 request that asks for a probe or sets
`mipMaxNodes` is refused, and a client that finds a version-1 helper can
still solve but not probe: upgrade `lp-highs` for that. An older `lp-lsp`
does not check the helper's minimum protocol, so pair an upgraded helper with a
current `lp-lsp` before relying on probes.

See `tests/fixtures/protocol/` for complete request and response examples.

## Install

```sh
cargo install lp-highs
```

## Licence

MIT OR Apache-2.0
