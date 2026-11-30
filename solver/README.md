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

## The `lp-highs` helper

```text
lp-highs info        one JSON object: name, version, protocol, HiGHS version
lp-highs --version   lp-highs <version>
lp-highs solve       one JSON request on stdin, one JSON response on stdout
```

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
