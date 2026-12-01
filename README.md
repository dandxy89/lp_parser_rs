# Rust LP File Parser, Writer, and Diff Tool

[![Cargo Test](https://github.com/dandxy89/lp_parser_rs/actions/workflows/cargo_test.yml/badge.svg)](https://github.com/dandxy89/lp_parser_rs/actions/workflows/cargo_test.yml)
[![Crates.io](https://img.shields.io/crates/v/lp_parser_rs.svg)](https://crates.io/crates/lp_parser_rs)
[![Documentation](https://docs.rs/lp_parser_rs/badge.svg)](https://docs.rs/lp_parser_rs/)
[![PyPI version](https://badge.fury.io/py/parse-lp.svg)](https://badge.fury.io/py/parse-lp)
[![PyPI Downloads](https://static.pepy.tech/personalized-badge/parse-lp?period=total&units=NONE&left_color=BLACK&right_color=GREEN&left_text=downloads)](https://pepy.tech/projects/parse-lp)

A Rust library and CLI for parsing, analysing, modifying and writing Linear Programming (LP) and MPS files. The LP reader uses a [Logos](https://github.com/maciejhirsz/logos) lexer and a [LALRPOP](https://github.com/lalrpop/lalrpop) grammar ([`lp.lalrpop`](https://github.com/dandxy89/lp_parser_rs/blob/main/rust/src/lp.lalrpop)).

Supported specifications: [IBM CPLEX v22.1.1](https://www.ibm.com/docs/en/icos/22.1.1?topic=cplex-lp-file-format-algebraic-representation), [FICO Xpress](https://www.fico.com/fico-xpress-optimization/docs/dms2020-03/solver/optimizer/HTML/chapter10_sec_section102.html), [Gurobi](https://www.gurobi.com/documentation/current/refman/lp_format.html), Mosek.

## Features

- Parsing and writing: read LP or MPS, write LP ([`writer`](https://docs.rs/lp_parser_rs/latest/lp_parser_rs/writer/index.html)) or MPS ([`mps::writer`](https://docs.rs/lp_parser_rs/latest/lp_parser_rs/mps/writer/index.html)), so a problem read in one format can be written in either. Parse, modify, write and parse again gives back the modified model.
- Modification: rename, update or remove objectives, constraints, variables, coefficients and RHS values. `ProblemBuilder` builds a problem in code.
- Variable types: continuous, integer, general, binary, semi-continuous and semi-integer, with lower, upper, double or free bounds.
- Analysis: statistics, density, sparsity, coefficient ranges, and issue detection with configurable thresholds.
- Model diagnostics: `LpProblem::diagnostics()` and `diagnostics_with_config()` return coded findings (`ModelDiagnostic`) with a stable `DiagnosticCode`, a severity, a category, and a certainty: *proven* findings are exact, *heuristic* ones are smells that are sometimes intended. The language server, `lp_diff` and `parse_lp` report the same findings.
- Diff (`diff` feature): structural and numeric comparison of two problems, via `LpProblem::diff` or `diff::compare`.
- SOS1/SOS2 sets are read, written, diffed and analysed (LP `SOS` section, MPS `SOS` section); external solver adapters may not support them.
- Python bindings: the `parse_lp` package on PyPI wraps the parser, writers, mutation API, diff, analysis and model diagnostics (`LpParser.diagnostics`); see [`python/README.md`](https://github.com/dandxy89/lp_parser_rs/blob/main/python/README.md).
- Serialisation (`serde` feature): serde support for the model; the CLI uses it for JSON and YAML output.
- CSV export (`csv` feature): `LpProblem::to_csv` writes one file per section.
- Memory-mapped input (`mmap` feature): `parser::MappedFile` maps a file instead of reading it into a `String`.
- External solvers (`lp-solvers` feature): an adapter to the [lp-solvers](https://crates.io/crates/lp-solvers) crate (CBC, Gurobi, CPLEX, GLPK).

### Extended LP syntax

Beyond linear objectives, constraints, bounds and variable-type sections, the parser, both writers, the diff engine and the analysis understand:

| Feature | LP syntax | Model | MPS |
| --- | --- | --- | --- |
| Semi-integer variables | variable listed in both `Generals` (or `Integers`) and `Semi-Continuous` (CPLEX) | `VariableKind::SemiInteger` | `SI` bound (read and written) |
| Lazy constraints / user cuts | `Lazy Constraints` and `User Cuts` sections after `Subject To` (CPLEX) | ordinary constraints tagged in `LpProblem::constraint_classes` (`ConstraintClass::Lazy` / `UserCut`) | `LAZYCONS` / `USERCUTS` sections (read and written) |
| Indicator constraints | `name: b = 1 -> x + y <= 3` (or `b = 0`) in `Subject To` / lazy sections (CPLEX, Gurobi); `<->` and `<-` are not supported | `Constraint::Indicator` | `INDICATORS` section (`IF row column value`, read and written) |
| Quadratic objectives | `obj: 2 x + [ x ^ 2 + 4 x * y ] / 2` (the `/ 2` is mandatory, as in CPLEX and Gurobi) | `Objective::quadratic` (`QuadraticTerm`, stored with the `/ 2` applied) | `QUADOBJ` / `QMATRIX` read, `QUADOBJ` written |
| Quadratic constraints | `c: x + [ x ^ 2 + y ^ 2 ] <= 4` (no `/ 2`) | `Constraint::Quadratic` | `QCMATRIX` (read and written) |
| General constraints | `General Constraints` section (Gurobi; also `General Constrs`, `Gen Cons`, `GenConstrs`): `g: r = MAX ( x1 , x2 , 3 )`, `MIN`, `ABS ( x )`, `AND ( b1 , b2 )`, `OR`; `PWL` is not supported | `Constraint::General` (`GeneralFunction`) | not supported: the writer returns an error, the reader skips `GENCONS` with a warning |
| Multi-objective attributes | `Minimize multi-objectives`, then `OBJ0: Priority=2 Weight=1 AbsTol=0 RelTol=0` before each objective's expression (Gurobi; every attribute optional) | `Objective::attributes` (`ObjectiveAttributes`) | not supported: the writer returns an error unless `allow_multiple_objectives` is set (which already drops all but the first objective) |

A lone `[` or `]` is always a quadratic bracket, so it must be separated from neighbouring names by whitespace (names such as `x[1]` are unaffected). Likewise the parentheses and commas of a general constraint must be separated by whitespace, as Gurobi writes them, since `(`, `)` and `,` are name characters.

The `lp-solvers` adapter refuses models containing indicator, quadratic or general constraints, or a quadratic objective, rather than silently dropping them. The `lp_diff` HiGHS solver refuses indicator, quadratic and general constraints, and passes a quadratic objective to HiGHS as a Hessian (continuous QPs only: HiGHS cannot solve MIQPs, and the IIS/ranging/presolve queries refuse QPs).

## Library Usage

Add to `Cargo.toml`:

```toml
[dependencies]
lp_parser_rs = { version = "5.1.0", features = ["serde", "diff"] } # x-release-please-version
```

Parse and inspect:

```rust
use lp_parser_rs::{parser::parse_file, problem::LpProblem};
use std::path::Path;

let content = parse_file(Path::new("problem.lp"))?;
let problem = LpProblem::parse(&content)?;
println!("{} objectives, {} constraints, {} variables",
    problem.objective_count(), problem.constraint_count(), problem.variable_count());
```

Modify and write:

```rust
use lp_parser_rs::{problem::LpProblem, writer::write_lp_string, model::VariableType};

let mut problem = LpProblem::parse(&std::fs::read_to_string("problem.lp")?)?;

problem.update_objective_coefficient("profit", "x1", 5.0)?;
problem.rename_objective("profit", "total_profit")?;
problem.update_constraint_coefficient("capacity", "x1", 2.0)?;
problem.update_constraint_rhs("capacity", 200.0)?;
problem.rename_variable("x1", "production_a")?;
problem.update_variable_type("production_a", VariableType::Integer)?;

std::fs::write("modified.lp", write_lp_string(&problem)?)?; // errors on names LP cannot represent
```

Available modification methods on `LpProblem`: `update_objective_coefficient`, `rename_objective`, `remove_objective`, `update_constraint_coefficient`, `update_constraint_rhs`, `rename_constraint`, `remove_constraint`, `set_constraint_class`, `rename_variable`, `update_variable_type`, `remove_variable`. The update methods remove a term whose coefficient has magnitude below `1e-10`; the parser itself keeps such coefficients. Also public: `add_variable`, `add_constraint`, `add_objective`, `set_name`. Removing a variable also removes any SOS set it empties.

Writer options: `write_lp_string_with_options(&problem, &LpWriterOptions { include_problem_name, max_line_length, decimal_precision, include_section_spacing })`. `decimal_precision` defaults to `None`, which writes every number in its shortest exact (round-trip) form; `Some(n)` rounds to `n` decimal places.

Model diagnostics report coded findings. Proven findings are exact; heuristic ones can be switched off or tuned through `DiagnosticsConfig`:

```rust
use lp_parser_rs::{analysis::IssueSeverity, problem::LpProblem};

let problem = LpProblem::parse(&std::fs::read_to_string("problem.lp")?)?;
let report = problem.diagnostics(); // or diagnostics_with_config(&DiagnosticsConfig { .. })?
for finding in report.diagnostics.iter().filter(|d| d.severity == IssueSeverity::Error) {
    println!("{} [{:?}] {}", finding.code.as_str(), finding.certainty, finding.message);
}
```

Models with integer variables also get static MIP findings (category `performance`; see [Tuning MIP models](https://dandxy89.github.io/lp_parser_rs/tuning-mip.html) for a worked example): `mip-structure-summary` (a census of row classes, also available as `LpProblem::mip_structure`), `big-m-loose`, `big-m-unbounded`, `big-m-integrality-leak`, `weak-aggregated-link`, `binary-fixed-by-propagation`, `row-redundant-after-propagation` and `wide-integer-domain`. They rest on a few rounds of bound propagation (`analysis::propagate`, also used by the TUI presolve), tuned by `big_m_min_ratio`, `integrality_tolerance` and `propagation_rounds`. A finding that names a coefficient edit, such as the tighter M for `big-m-loose`, carries it as `suggestion { coefficient_of, current, proposed }`. `big-m-integrality-leak`, `weak-aggregated-link` and `wide-integer-domain` are heuristic (a rule of thumb, not a proof); the others are proven. When `max_per_code` truncates a code, the first finding of each generated name family (`cap_1` ... `cap_500`) is still kept, for up to `max_per_code` further findings. These findings say what is loose, not what costs the hour; the solver probe (`lp_diff` `O`, `lp/probe`, VS Code *Probe MIP Root*) measures the root, and its verdicts are heuristic.

## Command-Line Interface (`lp_parser`)

### Install

```bash
cargo install --locked lp_parser_rs --features cli,csv,diff,serde,lp-solvers
# Or from source
git clone https://github.com/dandxy89/lp_parser_rs.git
cd lp_parser_rs/rust && cargo build --release --features cli,csv,diff,serde,lp-solvers
```

Every subcommand reads LP or MPS input, choosing the parser by file extension (`.mps`, case-insensitive, reads MPS; anything else reads LP).

### Global options

| Flag                               | Description                            |
| ---------------------------------- | -------------------------------------- |
| `-v`, `--verbose`                  | Print progress details to stderr       |
| `-q`, `--quiet`                    | Suppress non-essential output          |
| `--no-config`                      | Read no configuration file (see below) |
| `-h`, `--help` / `-V`, `--version` | Print help / version                   |

### Configuration file

`lp_parser`, `lp_diff`, `lp-lsp` and `lp-highs` share one TOML configuration file, so a repository can pin its thresholds once. Settings come from, lowest precedence first:

1. built-in defaults;
2. the user file, `$XDG_CONFIG_HOME/lp/config.toml`, else `~/.config/lp/config.toml` (the same path on macOS and Linux; on Windows `%USERPROFILE%\.config\lp\config.toml` is used when `HOME` is unset, which is best effort and untested);
3. the repository file `.lp.toml`: the nearest one found by walking up from the model file's directory (the working directory when there is no file) to the first directory containing `.git`, or the filesystem root. Only the nearest file is read;
4. command-line flags (the language server: the client's `lp.*` settings).

Files merge key by key, so a `.lp.toml` that sets one key leaves the user file's other keys in force. `LP_CONFIG=/path/to/file.toml` loads exactly that file in place of 2 and 3 (it must exist), and `--no-config` (also on `lp_diff` and `lp-highs`) reads none. A missing file is fine; an unreadable one, invalid TOML or an invalid value is an error naming the file, the key and the value. An unknown key is a warning on stderr (silenced by `--quiet`) naming the key and the file. `lp_parser analyze`, `diagnostics`, `diff` and `config` read configuration; `parse`, `info`, `convert` and `solve` do not.

```toml
# .lp.toml at the repository root
[diagnostics]
disabled = ["singleton-row"]   # hide a code
big_m_min_ratio = 3.0          # only report big-M values 3x looser than needed

[diff]
abs_tol = 1e-9
rename = [["\\[\\d+\\]", "[i]"]]
```

| Section | Keys |
| --- | --- |
| `[diagnostics]` | `min_severity`, `disabled`, `heuristics`, `large_coefficient_threshold`, `small_coefficient_threshold`, `large_rhs_threshold`, `coefficient_ratio_threshold`, `rhs_coefficient_ratio_threshold`, `feasibility_tolerance`, `equality_tolerance`, `big_m_min_ratio`, `integrality_tolerance`, `propagation_rounds`, `max_per_code` |
| `[solver]` | `helper_path`, `time_limit`, `probe_time_limit`, `options_file`, and a `[solver.options]` table of HiGHS options |
| `[tui]` | `theme`, `ascii`, `reduce_motion` |
| `[diff]` | `abs_tol`, `rel_tol`, `rename` (a list of `[pattern, replacement]` pairs; a later layer's list replaces an earlier one's) |

Keys are `snake_case` in TOML. The diagnostics keys are the language server's `lp.analysis.*` settings in `camelCase` (`big_m_min_ratio` is `bigMMinRatio`), and `heuristics`, `disabled` (as `severityOverrides` entries set to `off`) and `helper_path` / `time_limit` (as `lp.solver.path` / `timeLimit`) map the same way. `min_severity` applies to `lp_parser diagnostics` and to the counts in `lp_diff --summary`: the server publishes every severity. A flag always beats a file, but a boolean switch such as `--ascii` can only turn a setting on; `--no-config` is the way back. `helper_path` and `options_file` are read from the user file or `LP_CONFIG` only: a `.lp.toml` that named a program to run, or a file for the solver to read, would let a cloned repository choose it, so there they are ignored with a warning. A `.lp.toml` may set only plain numeric and enum `[solver.options]` (`time_limit`, `mip_rel_gap`, `mip_abs_gap`, `mip_max_nodes`, `threads`, `presolve`, `random_seed` and similar); any other option in a repository file is ignored with a warning. `lp-highs` also never applies an option that names a file or the solver log (`*_file`, `write_*`, `read_*`, `log_file`, `output_flag`), whichever file or flag supplies it, and warns. A repository can still set `time_limit`, so a model checked out from an untrusted repository can ask for a long solve: pass `--time-limit` to override it, or `--no-config`. `probe_time_limit` is read by `lp-highs` only; the language server's `lp/probe` caps `lp.solver.timeLimit` at 30 s. Relative `options_file` and `helper_path` values are resolved against the file that holds them. A fully commented starter file with every key and its default is [`rust/src/config/example.toml`](rust/src/config/example.toml); a test keeps it loadable and complete.

```bash
lp_parser config --model model.lp           # effective settings, and the file each came from
lp_parser config --format json --pretty     # the same, for scripts
lp_parser config path --model model.lp      # which files would be read, and whether they exist
lp_parser config init --repo                # write a commented .lp.toml at the repository root
lp_parser config init --user                # write the user file; neither form overwrites a file
```

### `parse`: display file structure

| Option                | Default | Description                            |
| --------------------- | ------- | -------------------------------------- |
| `<FILE>`              | —       | Path to the LP or MPS file (required)  |
| `-o, --output <PATH>` | stdout  | Write output to file                   |
| `-f, --format <FMT>`  | `text`  | `text`, `json` (serde), `yaml` (serde) |
| `--pretty`            | off     | Pretty-print JSON (YAML is unaffected) |

```bash
lp_parser parse problem.lp
lp_parser parse problem.lp --format yaml -o problem.yaml
```

### `info`: summary statistics

Adds to the `parse` options:

| Option          | Description                         |
| --------------- | ----------------------------------- |
| `--variables`   | List all variables with their types |
| `--constraints` | List all constraints                |
| `--objectives`  | List all objectives                 |

```bash
lp_parser info problem.lp
lp_parser info problem.lp --variables --constraints --objectives
lp_parser info problem.lp --format json --pretty
```

### `analyze`: structural analysis and issue detection

Adds to the `parse` options:

| Option                        | Default | Description                                   |
| ----------------------------- | ------- | --------------------------------------------- |
| `--issues-only`               | off     | Skip full analysis; show warnings/errors only |
| `--large-coeff-threshold <F>` | `1e9`   | Warn on coefficients larger than this         |
| `--small-coeff-threshold <F>` | `1e-9`  | Warn on non-zero coefficients smaller than this |
| `--large-rhs-threshold <F>`   | `1e9`   | Warn on RHS values larger than this in magnitude |
| `--ratio-threshold <F>`       | `1e6`   | Warn on coefficient scaling ratios above this |

Thresholds must be finite and greater than zero.

```bash
lp_parser analyze problem.lp
lp_parser analyze problem.lp --issues-only
lp_parser analyze problem.lp --large-coeff-threshold 1e8 --ratio-threshold 1e5
lp_parser analyze problem.lp --format yaml -o analysis.yaml
```

<details>
<summary>Example output (abridged)</summary>

```yaml
summary: { name: diet, sense: Minimize, objective_count: 1, constraint_count: 7, variable_count: 16, density: 0.571 }
variables: { type_distribution: { upper_bounded: 9, double_bounded: 7 }, discrete_variable_count: 0 }
constraints: { type_distribution: { equality: 7 }, rhs_range: { min: 30.0, max: 50000.0 } }
coefficients: { constraint_coeff_range: { min: 0.1, max: 3055.2 }, coefficient_ratio: 101840.0 }
issues: []
```
</details>

### `diagnostics`: every coded finding and the MIP census

Lists all model diagnostics (the coded findings described under Library Usage, MIP big-M and propagation findings with their suggestions included) and the MIP structure census. Adds to the `parse` options:

| Option                          | Default | Description                                                              |
| ------------------------------- | ------- | ------------------------------------------------------------------------ |
| `--min-severity <S>`            | all     | `info`, `warning` or `error`: report only findings at or above this      |
| `--certainty <C>`               | all     | `proven` or `heuristic`                                                  |
| `--code <CODE>`                 | all     | Report only this code, e.g. `big-m-loose`; repeatable                    |
| `--category <C>`                | all     | `structural`, `numerical`, `mathematical` or `performance`               |
| `--large-coeff-threshold <F>`   | `1e9`   | As `analyze` (also `--small-coeff-threshold`, `--large-rhs-threshold`, `--ratio-threshold`) |
| `--feasibility-tolerance <F>`   | `1e-6`  | Slack before a bound or row violation counts as proven                   |
| `--big-m-ratio <F>`             | `2`     | Smallest M / tightest-M ratio `big-m-loose` reports (at least 1)         |
| `--integrality-tolerance <F>`   | `1e-6`  | The solver's integrality tolerance, for `big-m-integrality-leak` (in 0..1) |
| `--propagation-rounds <N>`      | `3`     | Rounds of bound propagation the MIP checks run (`0` = declared bounds only) |
| `--max-per-code <N>`            | `1000`  | Findings kept per code before a `diagnostics-truncated` note             |

```bash
lp_parser diagnostics model.lp
lp_parser diagnostics model.lp --format json --pretty --min-severity warning
lp_parser diagnostics model.lp --category performance --code big-m-loose --code big-m-unbounded
lp_parser diagnostics model.lp --propagation-rounds 0 --big-m-ratio 5
```

```text
$ lp_parser diagnostics model.lp --category performance
[WARNING] big-m-unbounded (proven, performance): Big-M row 'ramp' uses M = 1000 but 'q' has no finite upper bound, so M cannot be checked
    subject: Constraint 'ramp' (variable 'w')
    related: Variable 'w': switches the row
    why: A big-M value is only valid if it bounds the row's other terms. Give the variable a bound that follows from the model, then size M from it.
[INFO] big-m-loose (proven, performance): Big-M row 'max_2' uses M = 1000 but the bounds only need 400 (2.5x tighter)
    subject: Constraint 'max_2' (variable 'u2')
    related: Variable 'u2': switches the row
    why: A loose M weakens the LP relaxation and slows branching. Use the smallest value the variable bounds allow; the row's right-hand side must stay as written.
    suggest: change the coefficient of 'u2' from -1000 to -400
...
Findings: 4 (0 errors, 1 warnings, 3 info)
MIP structure: 6 binary and 0 general integer variables
  variable upper bound: 6
  big-M: 1
  other: 5
```

The JSON form is one object (see [For agents and scripts](#for-agents-and-scripts) for every field): `file`, `summary { error, warning, info, total }`, `diagnostics[]`, `truncated[]` and `mipStructure` (`null` without integer variables). Filters apply to everything reported, including the exit code.

### `diff`: compare two LP or MPS files (requires `diff` feature)

| Option                      | Default | Description                                                              |
| --------------------------- | ------- | ------------------------------------------------------------------------ |
| `<FILE1> <FILE2>`           | —       | Base and comparison files (LP or MPS)                                    |
| `-o, --output <PATH>`       | stdout  | Write output to file                                                     |
| `-f, --format <FMT>`        | `text`  | `text`, `json`, `yaml`                                                   |
| `--pretty`                  | off     | Pretty-print JSON (YAML is unaffected)                                   |
| `--abs-tol <F>`             | `0.0`   | Absolute tolerance for numeric comparisons                               |
| `--rel-tol <F>`             | `0.0`   | Relative tolerance: `\|a-b\| ≤ rel_tol · max(\|a\|, \|b\|)`                  |
| `--rename <PATTERN> <REPL>` | —       | Regex rewrite applied to names in both files before matching; repeatable |

```bash
lp_parser diff old.lp new.lp
lp_parser diff old.lp new.lp --abs-tol 1e-6 --rel-tol 1e-9
lp_parser diff old.lp new.lp --rename '\[\d+\]$' '[N]' --format json --pretty
```

#### CI usage

`diff`, `analyze` and `diagnostics` follow the GNU `diff` exit-code convention, so a
pipeline can gate on unexpected model changes or structural errors:

- `diff` exits `0` when the problems match, `1` when they differ, `2` on failure.
- `analyze` exits `0` when clean, `1` when any error-severity issue is found, `2` on failure.
- `diagnostics` exits `0` when no reported finding is an error, `1` when one is, `2` on failure (including an unknown `--code` or an out-of-range threshold).

```bash
lp_parser diff baseline.lp candidate.lp --format json > model_diff.json || echo "model changed"
lp_parser analyze candidate.lp --issues-only || exit 1
lp_parser diagnostics candidate.lp --min-severity error || exit 1
```

### `convert`: translate to another format

| Option                  | Default | Description                                 |
| ----------------------- | ------- | ------------------------------------------- |
| `<FILE>`                | —       | Path to the LP or MPS file (`.mps` extension reads MPS) |
| `-o, --output <PATH>`   | stdout  | Output file or directory (required for CSV) |
| `-f, --format <FMT>`    | `lp`    | `lp`, `mps`, `csv`, `json`, `yaml`          |
| `--pretty`              | off     | Pretty-print JSON (YAML is unaffected)      |
| `--precision <N>`       | exact   | Round numbers to N decimal places (default: shortest exact form) |
| `--max-line-length <N>` | `80`    | Line-wrap threshold for LP output            |
| `--no-problem-name`     | off     | Omit problem-name comment in LP output      |
| `--compact`             | off     | No section spacing                          |

```bash
lp_parser convert problem.lp --format lp --precision 4 --compact
lp_parser convert problem.lp --format csv --output ./out     # writes constraints.csv, objectives.csv, variables.csv
lp_parser convert problem.lp --format json --pretty -o problem.json
lp_parser convert problem.lp --format mps -o problem.mps     # LP -> MPS
lp_parser convert problem.mps --format mps -o rewritten.mps  # MPS -> MPS
```

> **Caveat (MPS integer defaults):** an integer variable declared inside
> `'MARKER'` `INTORG`/`INTEND` with no explicit BOUNDS entry defaults to
> `[0, 1]`, following the CPLEX MPS specification. Gurobi instead defaults
> such variables to `[0, +inf)`, so the same file can yield different models
> in different readers. Declare bounds explicitly if the wider range is
> intended.

### `solve`: run an external solver (requires `lp-solvers` feature)

| Option                | Default | Description                      |
| --------------------- | ------- | -------------------------------- |
| `<FILE>`              | —       | Path to the LP or MPS file       |
| `-s, --solver <NAME>` | `cbc`   | `cbc`, `glpk`                    |
| `-o, --output <PATH>` | stdout  | Write solution to file           |
| `-f, --format <FMT>`  | `text`  | `text`, `json`, `yaml`           |
| `--pretty`            | off     | Pretty-print JSON                |

```bash
lp_parser solve problem.lp
lp_parser solve problem.lp --solver glpk
lp_parser solve problem.lp --format json --pretty
```

The selected solver binary must be on your `PATH`. The compatibility layer rejects problems with more than one objective or with strict inequalities (`<`, `>`), ignores SOS constraints with a warning, and treats semi-continuous and semi-integer variables as continuous and integer respectively, also with a warning.

## For agents and scripts

Everything the editor and the TUI report about a model is reachable from the command line, with no LSP, editor or TUI. All commands read LP or MPS (a `.mps` extension reads MPS), write to stdout, and print JSON with `--format json`.

| Capability | Command |
| --- | --- |
| Structure, counts | `lp_parser info FILE --format json` |
| Older structural analysis (scaling, empty rows) | `lp_parser analyze FILE --format json` |
| Coded diagnostics and MIP census | `lp_parser diagnostics FILE --format json` |
| Compare two models | `lp_parser diff OLD NEW --format json` |
| Solve (HiGHS: duals, MIP gap, infeasibility diagnosis) | `lp-highs solve FILE --format json [--time-limit S] [--options highs.opt]` |
| Root probe of a MIP | `lp-highs probe FILE --format json [--max-nodes N]` |
| Why is it infeasible (IIS, else cheapest rows to relax) | `lp-highs diagnose FILE --format json` |
| Minimal conflicting rows and bounds | `lp-highs iis FILE --format json` |
| Sensitivity ranging of costs and rows | `lp-highs ranging FILE --format json` |
| Why is it unbounded (ray) | `lp-highs ray FILE --format json` |
| What presolve removes | `lp-highs presolve FILE --format json` |

Install the solver helper with `cargo install --locked lp-highs`. A typical loop: `diagnostics` to find what is loose, edit the coefficient each `suggestion` names, `diagnostics` again, then `lp-highs probe` to measure the root and `lp-highs solve` to check the answer. [Tuning MIP models](https://dandxy89.github.io/lp_parser_rs/tuning-mip.html) walks one through.

```bash
lp_parser diagnostics model.lp --format json --min-severity warning || echo "errors found"
lp_parser diagnostics model.lp --format json --code big-m-loose | jq '.diagnostics[] | {subject: .subject.name, fix: .suggestion}'
lp-highs probe model.lp --format json --max-nodes 200 --time-limit 60
lp-highs diagnose model.lp --format json
```

### `lp_parser diagnostics --format json` fields

| Field | Meaning |
| --- | --- |
| `file` | The path as given |
| `summary` | `error`, `warning`, `info` and `total`: counts of the reported (filtered) findings |
| `diagnostics[]` | Findings, worst first. Each has `code` (stable kebab-case id), `severity` (`Error`, `Warning` or `Info`, as the library serialises it; `--min-severity` takes them in lower case), `category` (`structural`, `numerical`, `mathematical`, `performance`), `certainty` (`proven` or `heuristic`), `message`, `explanation` (why it matters and how to fix it, or `null`), `subject` (`kind` `Constraint`, `Variable` or `Objective`, `name`, optional `variable` for a coefficient-level finding, `site`), `related[]` (`subject` and `note`) and, when a coefficient edit resolves it, `suggestion` (`coefficientOf`, `current`, `proposed`; absent otherwise) |
| `truncated[]` | `code` and `dropped`: codes that hit `--max-per-code` |
| `mipStructure` | `binaryVariables`, `integerVariables` and `rows[]` (`class`, `count`), or `null` without integer variables |

### `lp-highs` file commands

| Command | Output (JSON) |
| --- | --- |
| `solve` | `status`, `objectiveValue`, `mipGap`, `timings`, `variables[]` (`name`, `value`, `reducedCost` for an LP), `constraints[]` (`name`, `activity`, `dual` for an LP, `slack`, `binding`), `skipped`, `infeasibility`, `log` (with `--log`) |
| `probe` | `measured` (`presolve`, `relaxationStatus`, `rootBound`, `boundAfterCuts`, `incumbent`, `gapAfterCuts`, `integerColumns`, `fractionalColumns`, `fractionalFamilies[]`, `search`), `verdicts[]` (heuristic), `timings`, `notes[]` |
| `diagnose` | `status` and `infeasibility` (`method` `iis` or `elastic`, `constraints[]`, `bounds[]`, `totalViolation`), or `null` when the model is not infeasible |
| `iis` | `status`, `empty`, `rows[]` and `columns[]` (`name`, `bound`) |
| `ranging` | `objectiveValue`, `costs[]` and `rows[]` (`name`, `current`, `down`, `up`, `downObjective`, `upObjective`, `containsCurrent`) |
| `ray` | `status`, `unbounded`, `objectiveRate`, `directions[]` (`name`, `ray`, `cost`, `lower`, `upper`), `suspects[]` |
| `presolve` | `rowsBefore`, `rowsAfter`, `colsBefore`, `colsAfter`, `nnzAfter`, `removedRows[]`, `removedCols[]`, `infeasible` |

An infinite number is `null` in JSON. `iis`, `ranging` and `ray` relax integrality to answer an LP question and say so in `relaxedIntegrality`. `--options FILE` reads `key = value` lines as `highs.opt` does and applies on top of it (flags win); `solve` passes any HiGHS option through and fails with exit 1 when HiGHS rejects one, and `probe` honours only `time_limit`, `threads` and `presolve` (it warns about any other option and drops it; its node budget comes only from `--max-nodes`, never from `mip_max_nodes` in an options file or `[solver.options]`). Ctrl-C (SIGINT) cancels a running `solve`, `probe` or `diagnose` (a second Ctrl-C exits at once); `solve` and `diagnose` still print what they have and then exit 130.

### Exit codes

| Command | 0 | 1 | 2 | 130 |
| --- | --- | --- | --- | --- |
| `lp_parser diagnostics`, `analyze` | no error-severity finding | an error-severity finding was reported | failure: unreadable or unparseable file, bad flag or threshold, unknown `--code` | |
| `lp_parser diff` | models match | models differ | failure | |
| `lp-highs solve/probe/diagnose/iis/ranging/ray/presolve FILE` | a result was written (infeasible or unbounded included) | solver or internal failure | usage, unreadable or unparseable file, unsupported model, bad option value | interrupted |
| `lp-highs info`, bare `lp-highs solve` (stdin protocol) | response written | internal failure | usage or protocol error | |

## LP Model Explorer and Diff Viewer (`lp_diff`)

A terminal UI for exploring a single LP/MPS model or comparing two, with coefficient-level side-by-side diffs, fuzzy search, filtering, and integrated [HiGHS](https://highs.dev) solving. Built with [ratatui](https://ratatui.rs). Pass one file to inspect a model, or two files to diff them.

![lp_diff demo](https://raw.githubusercontent.com/dandxy89/lp_parser_rs/main/tui/assets/demo.gif)

*The demo diffs an MPS file against an LP file: side-by-side constraint diffs, filters, sort and live tolerance cycling, fuzzy search, Numerics, the keybindings pop-up, and a HiGHS solve of both files with a solution diff.*

```bash
cargo install --locked --path tui
lp_diff model.lp                       # inspect a single model
lp_diff base.lp modified.lp            # diff two files
lp_diff model.lp --summary             # non-interactive single-model summary
lp_diff base.lp modified.lp --summary  # non-interactive diff summary
```

#### Tolerance and rename (parity with `lp_parser diff`)

`lp_diff` accepts the same name-rewrite and numeric-tolerance flags as the CLI `diff` command. Active options are shown on the Summary panel (and in `--summary` output) so results are reproducible.

| Option | Default | Description |
|--------|---------|-------------|
| `--abs-tol <F>` | `0.0` | Absolute tolerance for RHS & coefficient comparisons |
| `--rel-tol <F>` | `0.0` | Relative tolerance: `\|a-b\| ≤ rel_tol · max(\|a\|,\|b\|)` |
| `--rename <PATTERN> <REPL>` | — | Regex rewrite applied to names in both files before matching; repeatable |

```bash
# Collapse indexed names (e.g. x[1,2,foo] / x[9,9,baz] → x[idx]) so structural diffs survive renumbering
lp_diff base.lp modified.lp --rename '\[\d+,\d+,[^]]*\]$' '[idx]'

# Hide near-equal RHS/coefficient drift
lp_diff base.lp modified.lp --abs-tol 1e-4 --rel-tol 1e-6

# Combine with --summary for scripting
lp_diff base.lp modified.lp --summary --rename '\[\d+\]$' '[idx]' --abs-tol 1e-6
```

Prebuilt `lp_diff` binaries (six targets, with SHA-256 checksums in `checksums-sha256.txt`) are attached to each `lp_diff-v*` [GitHub release](https://github.com/dandxy89/lp_parser_rs/releases). Also: `--watch` reloads when an input changes and `--theme` picks the colour scheme (built-in names or a theme file; see the [TUI README](tui/README.md#themes)).

Highlights: three-panel layout, five sections (Summary / Variables / Constraints / Objectives / Numerics), filtering (`a`/`+`/`-`/`m`/`=`, plus `o` to ignore coefficient order), sort cycling (`s`), live tolerance cycling (`t`/`T`), telescope-style search (fuzzy, `r:` regex, `s:` substring), HiGHS solve-and-compare with infeasibility diagnosis (`S`), presolve (`P`), diagnostics (`D`), what-if RHS edits (`E`), unbounded / IIS / ranging / benchmark panes (`U` `I` `R` `B`), content search (`c:`), a command palette, vim-style navigation and jumplist, clipboard yank (`y`/`Y`), CSV export (`w`), `?` for full help.

See [`tui/README.md`](https://github.com/dandxy89/lp_parser_rs/blob/main/tui/README.md) for the complete reference.

## Language Server (`lp-lsp`)

A Language Server Protocol implementation for `.lp` files: diagnostics (syntax and model analysis), navigation, rename, hover, completion, inlay hints, code actions, formatting, semantic highlighting and more, for any LSP-capable editor (Neovim, Helix, Zed, VS Code). The VS Code extension adds a Model Explorer, a coefficient matrix, a dependency graph, a mathematical diff, explanations and solving with HiGHS through the `lp-highs` helper.

```bash
cargo install --locked lp-lsp
```

Prebuilt `lp-lsp` archives for Linux, macOS and Windows (x86_64 and aarch64), with SHA-256 checksums, are attached to each [`lp-lsp-v*` GitHub release](https://github.com/dandxy89/lp_parser_rs/releases).

See [`lsp/README.md`](https://github.com/dandxy89/lp_parser_rs/blob/main/lsp/README.md) for the feature list, configuration reference and editor setup.

## Development

```bash
cargo insta test --all-features   # run tests
cargo insta review                # review snapshot changes
git config core.hooksPath .githooks   # once per clone: format, lint and test checks on commit and push
```

Test data sources: [Jplex](https://github.com/asbestian/jplex/blob/main/instances/afiro.lp), [LPWriter.jl](https://github.com/odow/LPWriter.jl/blob/master/test/model2.lp), [Lp-Parser](https://github.com/aphi/Lp-Parser).

## Contributing

Contributions are welcome: please open a pull request.
