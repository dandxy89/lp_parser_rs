#!/usr/bin/env bash
# Fail when NEW is looser than BASE: more findings of a performance code, or any new
# warning or error. Usage: regression-check.sh BASE.lp NEW.lp
# Needs lp_parser (override with LP_PARSER) and jq.
set -euo pipefail

if [ "$#" -ne 2 ]; then
  echo "usage: $0 BASE.lp NEW.lp" >&2
  exit 2
fi
base=$1
new=$2
lp_parser=${LP_PARSER:-lp_parser}

die() {
  echo "regression-check.sh: $*" >&2
  exit 2
}

command -v "$lp_parser" >/dev/null 2>&1 || die "cannot run '$lp_parser'; build lp_parser or set LP_PARSER"
command -v jq >/dev/null 2>&1 || die "jq is required"

# diagnostics FILE ARGS... prints the JSON report. lp_parser exits 1 when the model has error
# findings, which is data here; any other non-zero exit (2: the model does not parse) fails the check.
diagnostics() {
  local file=$1 out rc=0
  shift
  out=$("$lp_parser" diagnostics "$file" --format json "$@") || rc=$?
  if [ "$rc" -gt 1 ]; then
    die "lp_parser could not read $file (exit $rc)"
  fi
  printf '%s\n' "$out"
}

# "code count" lines, performance findings only; the census (mip-structure-summary) is not a defect
counts() {
  diagnostics "$1" --category performance |
    jq -r '[.diagnostics[] | select(.code != "mip-structure-summary") | .code]
           | group_by(.) | map("\(.[0]) \(length)") | .[]' || die "cannot read the findings of $1"
}
# warnings and errors over the whole model; never empty
serious() {
  local n
  n=$(diagnostics "$1" | jq -r '.summary.warning + .summary.error') || die "cannot read the summary of $1"
  case $n in
    '' | *[!0-9]*) die "no finding count for $1" ;;
  esac
  printf '%s\n' "$n"
}

status=0
base_counts=$(counts "$base")
new_counts=$(counts "$new")
codes=$(printf '%s\n%s\n' "$base_counts" "$new_counts" | awk 'NF {print $1}' | sort -u)

printf '%-34s %6s %6s\n' code base new
for code in $codes; do
  before=$(printf '%s\n' "$base_counts" | awk -v c="$code" '$1 == c {print $2}')
  after=$(printf '%s\n' "$new_counts" | awk -v c="$code" '$1 == c {print $2}')
  before=${before:-0}
  after=${after:-0}
  mark=""
  if [ "$after" -gt "$before" ]; then
    mark="  <- more"
    status=1
  fi
  printf '%-34s %6s %6s%s\n' "$code" "$before" "$after" "$mark"
done

serious_before=$(serious "$base")
serious_after=$(serious "$new")
printf '%-34s %6s %6s\n' "warnings + errors" "$serious_before" "$serious_after"
if [ "$serious_after" -gt "$serious_before" ]; then
  status=1
fi

if [ "$status" -ne 0 ]; then
  echo "regression: $new is looser than $base" >&2
fi
exit "$status"
