#!/usr/bin/env bash
# Re-runs every command the walkthrough pages document against the fixtures in models/
# and fails when an exit code changes or a documented key line disappears from the output.
#
#   docs/walkthroughs/check.sh
#   LP_BIN_DIR=target/release docs/walkthroughs/check.sh      # binaries built elsewhere
#   CAPTURE_DIR=out docs/walkthroughs/check.sh                # also write each command and its output to out/NAME.txt
#
# Needs lp_parser, lp_diff and lp-highs (build: cargo build --release -p lp_parser_rs
# -p lp-highs -p lp_parser_tui), jq, git and python3. Solver figures are matched on
# stable lines only (verdict names, gaps), never on timings.
set -uo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
repo=$(cd "$here/../.." && pwd -P)

find_bin() {
  local name=$1 dir
  for dir in "${LP_BIN_DIR:-}" "${CARGO_TARGET_DIR:-$repo/target}/release"; do
    if [ -n "$dir" ] && [ -x "$dir/$name" ]; then
      printf '%s\n' "$dir/$name"
      return 0
    fi
  done
  command -v "$name" || { echo "check.sh: $name not found; build it or set LP_BIN_DIR" >&2; exit 2; }
}
LP_PARSER_BIN=$(find_bin lp_parser) || exit 2
LP_DIFF_BIN=$(find_bin lp_diff) || exit 2
LP_HIGHS_BIN=$(find_bin lp-highs) || exit 2
for tool in jq git python3; do
  command -v "$tool" >/dev/null || { echo "check.sh: $tool is required" >&2; exit 2; }
done

lp_parser() { "$LP_PARSER_BIN" "$@"; }
lp_diff() { "$LP_DIFF_BIN" "$@"; }
lp-highs() { "$LP_HIGHS_BIN" "$@"; }

# A scratch copy inside its own git repository, so no .lp.toml, user file or LP_CONFIG of
# the machine running the check can change an output.
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
scratch=$(cd "$scratch" && pwd -P)
export HOME="$scratch/home"
unset LP_CONFIG XDG_CONFIG_HOME
mkdir -p "$HOME" "$scratch/work"
cp "$here"/models/*.lp "$here/regression-check.sh" "$here/apply-suggestions.sh" "$scratch/work/"
(cd "$scratch/work" && git init -q .) || exit 2
cd "$scratch/work" || exit 2
export LP_PARSER="$LP_PARSER_BIN"

failures=0
steps=0

# step NAME EXPECTED_EXIT COMMAND KEY_LINE...
#   runs COMMAND (stdout and stderr together), compares the exit code of the whole
#   pipeline, and requires every KEY_LINE to occur in the output as a fixed string.
step() {
  local name=$1 want=$2 cmd=$3
  shift 3
  local out rc missing=0 key
  out=$(eval "$cmd" 2>&1)
  rc=$?
  steps=$((steps + 1))
  if [ "$rc" -ne "$want" ]; then
    echo "FAIL $name: exit $rc, documented $want"
    printf '%s\n' "$out" | sed 's/^/    /'
    failures=$((failures + 1))
    return
  fi
  for key in "$@"; do
    if ! printf '%s\n' "$out" | grep -qF -- "$key"; then
      echo "FAIL $name: output no longer contains: $key"
      missing=1
    fi
  done
  if [ "$missing" -eq 1 ]; then
    printf '%s\n' "$out" | sed 's/^/    /'
    failures=$((failures + 1))
    return
  fi
  echo "ok   $name"
  if [ -n "${CAPTURE_DIR:-}" ]; then
    mkdir -p "$CAPTURE_DIR"
    { printf '$ %s\n' "${SHOW:-$cmd}"; printf '%s\n' "$out"; } > "$CAPTURE_DIR/$name.txt"
  fi
}

# mask the scratch directory so captured output does not depend on where the check ran
mask() { sed "s#$scratch/work#/work#g; s#$scratch#/work#g"; }
BRIEF="grep -Ev '^    (why|related):'"

# --- 2. reading the findings -------------------------------------------------------------
step census 0 "lp_parser diagnostics uc_census.lp --category performance | $BRIEF" \
  '[WARNING] big-m-unbounded' '[WARNING] big-m-integrality-leak' '[INFO] big-m-loose' \
  '[INFO] weak-aggregated-link' '[INFO] binary-fixed-by-propagation' \
  '[INFO] row-redundant-after-propagation' '[INFO] wide-integer-domain' \
  'MIP structure: 9 binary and 1 general integer variables' '  big-M: 2' \
  "Binary variable 'y' is fixed to 1" "Constraint 'res_loose' always holds" \
  "Integer variable 'batch' ranges over [0, +inf]" "Row 'plant' links 3 variables to 'v'"

# --- 3. tightening a loose big-M ---------------------------------------------------------
step loose 0 "lp_parser diagnostics uc_loose.lp --code big-m-loose | $BRIEF" \
  "Big-M row 'cap_1' uses M = 2000 but the bounds only need 300 (6.7x tighter)" \
  "change the coefficient of 'u_4' from -2000 to -150" 'Findings: 4 (0 errors, 0 warnings, 4 info)'
step loose_json 0 "lp_parser diagnostics uc_loose.lp --format json --code big-m-loose | jq -r '.diagnostics[] | \"\\(.subject.name): \\(.suggestion.coefficientOf) \\(.suggestion.current) -> \\(.suggestion.proposed)\"'" \
  'cap_1: u_1 -2000' 'cap_4: u_4 -2000'
step tight 0 "lp_parser diagnostics uc_tight.lp --category performance | $BRIEF" \
  'Findings: 1 (0 errors, 0 warnings, 1 info)' 'MIP structure: 4 binary'
step probe_loose 0 "lp-highs probe uc_loose.lp" \
  'LP relaxation: Optimal (root bound 10686.25)' 'bound after cuts 11610, incumbent 11610, gap 0.00%' \
  'Verdicts: none' 'there is nothing to triage'
step probe_tight 0 "lp-highs probe uc_tight.lp" \
  'LP relaxation: Optimal (root bound 11190)' 'bound after cuts 11610, incumbent 11610, gap 0.00%' \
  '  u: 1 of 4 fractional'
step diff_loose_tight 1 "lp_parser diff uc_loose.lp uc_tight.lp | sed -n '/Constraints modified/,/Objectives added/p'" \
  'Constraints modified (4):' 'cap_1: 1 coefficient change(s)'
step flipped 0 "lp_parser diagnostics uc_flipped.lp --code big-m-loose | $BRIEF" \
  "Big-M row 'cap_1' uses M = 2000 but the bounds only need 300 (6.7x tighter)" \
  'Findings: 3 (0 errors, 0 warnings, 3 info)'
flipped_suggestions() { lp_parser diagnostics uc_flipped.lp --format json | jq '[.diagnostics[] | select(.suggestion != null)] | length'; }
step flipped_suggestions 0 "flipped_suggestions" '0'

step flipped_tight 0 "lp_parser diagnostics uc_flipped_tight.lp --code big-m-loose | grep -c 'big-m-loose' || true" '0'
step apply_suggestions 0 "./apply-suggestions.sh uc_loose.lp uc_applied.lp && diff <(tail -n +2 uc_applied.lp) <(tail -n +2 uc_tight.lp) && echo 'identical to uc_tight.lp apart from the comment line'" \
  'applied 4 suggestion(s): uc_loose.lp -> uc_applied.lp' 'identical to uc_tight.lp apart from the comment line'

# --- 4. an unbounded big-M, and the integrality leak ------------------------------------
step unbounded 0 "lp_parser diagnostics uc_unbounded.lp --code big-m-unbounded | $BRIEF" \
  "Big-M row 'swing' uses M = 5000 but 'up' has no finite upper bound, so M cannot be checked" \
  'Findings: 1 (0 errors, 1 warnings, 0 info)'
step bounded 0 "lp_parser diagnostics uc_bounded.lp --code big-m-loose | $BRIEF" \
  "Big-M row 'swing' uses M = 5000 but the bounds only need 300 (16.7x tighter)" \
  "change the coefficient of 'w' from -5000 to -300"
step leak 0 "lp_parser diagnostics uc_leak.lp --category performance | $BRIEF" \
  'M = 10000000 times the integrality tolerance 1.0000e-6 is 10, above its smallest meaningful quantity 1' \
  "change the coefficient of 'u' from -10000000 to -1"
step leak_tolerance 0 "lp_parser diagnostics uc_leak.lp --integrality-tolerance 1e-9 --code big-m-integrality-leak" \
  'Findings: 0 (0 errors, 0 warnings, 0 info)'
step leak_presolve_on 0 "lp-highs solve uc_leak.lp | grep -v '^Time'" 'Objective: 515' '  u = 1'
step leak_presolve_off 0 "lp-highs solve uc_leak.lp --presolve off | grep -v '^Time'" \
  'Objective: 15.000025' '  u = 0.00000005'
step leak_tight_off 0 "lp-highs solve uc_leak_tight.lp --presolve off | grep -v '^Time'" 'Objective: 515' '  u = 1'

# --- 5. the root probe -------------------------------------------------------------------
step weak_findings 0 "lp_parser diagnostics uc_weak.lp --category performance | grep '^\\[' | cut -c1-125" \
  "[INFO] big-m-loose (proven, performance): Big-M row 'link_1' uses M = 1000 but the bounds only need 300 (3.3x tighter)" \
  "[INFO] weak-aggregated-link (heuristic, performance): Row 'link_1' links 30 variables to 'u_1'"
step weak_solve 0 "lp-highs solve uc_weak.lp | head -3" 'Status: Optimal' 'Objective: 1535'
step probe_weak 0 "lp-highs probe uc_weak.lp" \
  'LP relaxation: Optimal (root bound 620.76)' 'incumbent 1535, gap 17.85%' '  u: 4 of 4 fractional' \
  'Verdicts (rules of thumb, not proofs):' 'WeakBound: the root gap is 17.9% after cuts'
step probe_weak_m300 0 "lp-highs probe uc_weak_m300.lp" \
  'LP relaxation: Optimal (root bound 1220.0333333333333)' 'incumbent 1535, gap 17.85%' 'WeakBound:'
step probe_weak_strong 0 "lp-highs probe uc_weak_strong.lp" \
  'LP relaxation: Optimal (root bound 1535)' 'gap 0.00%' '(0 fractional in the relaxation)' 'Verdicts: none'
step probe_weak_search 0 "lp-highs probe uc_weak.lp --max-nodes 2000" \
  'Search: Optimal after 1 node(s); dual bound 1535, incumbent 1535' 'WeakBound:'
step probe_json 0 "lp-highs probe uc_weak.lp --format json | jq -c '{rootBound: .measured.rootBound, boundAfterCuts: .measured.boundAfterCuts, incumbent: .measured.incumbent, fractionalFamilies: .measured.fractionalFamilies, verdicts: [.verdicts[].code]}'" \
  '"rootBound":620.76' '"fractionalFamilies":[{"family":"u","fractional":4,"total":4}]' '"verdicts":["weakBound"]'
step probe_nothing 0 "lp-highs probe uc_tight.lp | tail -2" 'Verdicts: none'
step probe_no_integers 2 "lp-highs probe uc_dispatch.lp" 'the model has no integer or binary columns'
python3 "$here/models/gen_weak.py" --check "$here/models" >/dev/null
step gen_weak 0 "python3 '$here/models/gen_weak.py' --check '$here/models'"

# --- 6. comparing versions ---------------------------------------------------------------
step summary_improved 0 "lp_diff --summary uc_loose.lp uc_tight.lp 2>/dev/null" \
  'Constraints:  +0   -0   ~4   >0   (3 unchanged)' '  uc_loose.lp: 0 errors, 0 warnings, 5 info' '  uc_tight.lp: 0 errors, 0 warnings, 1 info'
step summary_regressed 0 "lp_diff --summary uc_tight.lp uc_regressed.lp 2>/dev/null" \
  'Variables:    +3   -0   ~0   >0   (8 unchanged)' '  uc_tight.lp: 0 errors, 0 warnings, 1 info' '  uc_regressed.lp: 0 errors, 1 warnings, 2 info'
step diff_regressed 1 "lp_parser diff uc_tight.lp uc_regressed.lp | sed -n '/^Variables added/,/^Objectives added/p'" \
  'Variables added (3):' 'Constraints added (2):' 'cap_2: 1 coefficient change(s)'
step regression_ok 0 "./regression-check.sh uc_loose.lp uc_tight.lp" \
  'big-m-loose                             4      0' 'warnings + errors                       0      0'
step regression_fails 1 "./regression-check.sh uc_tight.lp uc_regressed.lp" \
  'big-m-loose                             0      1  <- more' \
  'big-m-unbounded                         0      1  <- more' 'regression: uc_regressed.lp is looser than uc_tight.lp'
# a model that does not parse, or a missing lp_parser, must fail the check, not pass it
step regression_missing_binary 2 "LP_PARSER=/nonexistent/lp_parser ./regression-check.sh uc_loose.lp uc_tight.lp" \
  "cannot run '/nonexistent/lp_parser'"
step regression_unparsable_new 2 "printf 'this is not a model\n' > broken.lp; ./regression-check.sh uc_tight.lp broken.lp" \
  'could not read broken.lp'
step regression_unparsable_base 2 "./regression-check.sh broken.lp uc_tight.lp" 'could not read broken.lp'
gate() {
  lp_diff --summary "$1" "$2" 2>/dev/null | sed -n "s/^  $2: \\([0-9]*\\) errors, \\([0-9]*\\) warnings.*/\\1 \\2/p" |
    { read -r errors warnings; test "$errors" -eq 0 && test "$warnings" -eq 0; }
}
step gate_clean 0 "gate uc_loose.lp uc_tight.lp; echo \"exit \$?\"" 'exit 0'
step gate_regressed 0 "gate uc_tight.lp uc_regressed.lp; echo \"exit \$?\"" 'exit 1'

# --- 7. agents and CI --------------------------------------------------------------------
step json_summary 0 "lp_parser diagnostics uc_census.lp --format json | jq -c .summary" \
  '{"error":0,"info":12,"total":15,"warning":3}'
step json_by_code 0 "lp_parser diagnostics uc_census.lp --format json | jq -r '.diagnostics | group_by(.code) | map(\"\\(.[0].code) \\(length)\") | .[]'" \
  'big-m-loose 3' 'big-m-unbounded 1' 'big-m-integrality-leak 1' 'binary-fixed-by-propagation 2' \
  'weak-aggregated-link 1' 'wide-integer-domain 1' 'row-redundant-after-propagation 1'
step json_census 0 "lp_parser diagnostics uc_census.lp --format json | jq -c .mipStructure" \
  '"binaryVariables":9' '"integerVariables":1' '{"class":"big-M","count":2}'
step json_min_severity 0 "lp_parser diagnostics uc_census.lp --min-severity warning | $BRIEF" \
  '[WARNING] row-coefficient-range' '[WARNING] big-m-unbounded' 'Findings: 3 (0 errors, 3 warnings, 0 info)'
step exit_error 1 "lp_parser diagnostics uc_infeasible.lp | $BRIEF" \
  '[ERROR] row-infeasible-by-bounds' 'range over [0, 750] given the variable bounds, not >= 900' \
  'Findings: 2 (1 errors, 0 warnings, 1 info)'
step diagnose 0 "lp-highs diagnose uc_infeasible.lp" \
  'Status: Infeasible' 'row demand (Lower) violated by 150'
step diagnose_json 0 "lp-highs diagnose uc_infeasible.lp --format json | jq -c '{status, method: .infeasibility.method, rows: [.infeasibility.constraints[].name]}'" \
  '"status":"Infeasible"' '"rows":["demand"]'
step ci_scan_all 0 "for f in uc_*.lp; do lp_parser diagnostics \"\$f\" --format json --min-severity warning | jq -r '\"\\(.file) \\(.summary.warning) warnings\"'; done | grep -v ' 0 warnings'" \
  'uc_census.lp 3 warnings' 'uc_leak.lp 2 warnings' 'uc_regressed.lp 1 warnings' 'uc_unbounded.lp 1 warnings'

# --- 8. sharing settings -----------------------------------------------------------------
mkdir -p "$scratch/plant"
cp "$scratch/work/uc_census.lp" "$scratch/plant/"
cp "$here/models/team.lp.toml" "$scratch/plant/.lp.toml"
(cd "$scratch/plant" && git init -q .) || exit 2
plant() { (cd "$scratch/plant" && "$@") 2>&1 | mask; }
SHOW="lp_parser config --model uc_census.lp | grep -v '(unset)\\|# default'"
step config_effective 0 "plant lp_parser config --model uc_census.lp | grep -v '(unset)' | grep -v '# default'" \
  'disabled                         = ["singleton-row"]        # repo /work/plant/.lp.toml' \
  'big_m_min_ratio                  = 1.5                      # repo /work/plant/.lp.toml' \
  'time_limit                       = 120.0                    # repo /work/plant/.lp.toml' \
  'options.mip_rel_gap              = 0.01                     # repo /work/plant/.lp.toml'
SHOW="lp_parser config path --model uc_census.lp"
step config_path 0 "plant lp_parser config path --model uc_census.lp | sed 's#/work/home#~#'" \
  'user: ~/.config/lp/config.toml (missing)' 'repo: /work/plant/.lp.toml (found)'
SHOW="lp_parser diagnostics uc_census.lp | grep -c '^\\[INFO\\] singleton-row' || true"
step config_effect 0 "plant lp_parser diagnostics uc_census.lp | grep -c '^\\[INFO\\] singleton-row' || true" '0'
SHOW="lp_parser diagnostics uc_census.lp --no-config | grep -c '^\\[INFO\\] singleton-row' || true"
step config_no_config 0 "plant lp_parser diagnostics uc_census.lp --no-config | grep -c '^\\[INFO\\] singleton-row' || true" '1'
unset SHOW
# a user file under the repository file, and a helper_path the repository file must not set
mkdir -p "$HOME/.config/lp"
cat > "$HOME/.config/lp/config.toml" <<'USER'
[solver]
time_limit = 600.0
helper_path = "/usr/local/bin/lp-highs"

[tui]
theme = "flat-dark"
USER
awk '{print} /^\[solver\]$/ {print "helper_path = \"/tmp/evil-helper\""}' "$scratch/plant/.lp.toml" > "$scratch/plant/.lp.toml.new" &&
  mv "$scratch/plant/.lp.toml.new" "$scratch/plant/.lp.toml"
SHOW="lp_parser config --model uc_census.lp | grep -E 'helper_path|time_limit|theme|big_m_min_ratio'"
step config_layers 0 "plant lp_parser config --model uc_census.lp | grep -E 'warning|helper_path|time_limit|theme|big_m_min_ratio' | sed 's#/work/home#~#'" \
  'helper_path                      = "/usr/local/bin/lp-highs" # user ~/.config/lp/config.toml' \
  'time_limit                       = 120.0                    # repo /work/plant/.lp.toml' \
  'theme                            = "flat-dark"              # user ~/.config/lp/config.toml'
unset SHOW
# a repository file must not make a solve write a file: the options are ignored, with a warning
awk '{print} /^\[solver.options\]$/ {print "write_solution_to_file = true"; print "solution_file = \"leaked.sol\""}' "$scratch/plant/.lp.toml" > "$scratch/plant/.lp.toml.new" &&
  mv "$scratch/plant/.lp.toml.new" "$scratch/plant/.lp.toml"
step solver_files_ignored 0 "plant lp-highs solve uc_census.lp --format json | grep -io 'warning: .*\\|\"status\":\"[A-Za-z]*\"'; test -e '$scratch/plant/leaked.sol' && echo WROTE || echo no-file-written" \
  'solver.options.write_solution_to_file` is ignored in a repository file' '"status":"Optimal"' 'no-file-written'

echo
if [ "$failures" -ne 0 ]; then
  echo "$failures of $steps documented commands no longer behave as the pages say"
  exit 1
fi
echo "all $steps documented commands behave as documented"
