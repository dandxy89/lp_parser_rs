#!/usr/bin/env bash
# Write a copy of a model with every big-m-loose suggestion applied.
# Usage: apply-suggestions.sh IN.lp OUT.lp      (needs lp_parser, jq and a sed with -E)
# It edits rows written as "- 2000 u_1" (a space after the sign). The language server's
# "Tighten M" quick fix handles every spelling; use this for scripts and agents.
set -euo pipefail

if [ "$#" -ne 2 ]; then
  echo "usage: $0 IN.lp OUT.lp" >&2
  exit 2
fi
in=$1
out=$2
lp_parser=${LP_PARSER:-lp_parser}

script=$(mktemp)
trap 'rm -f "$script"' EXIT
"$lp_parser" diagnostics "$in" --format json --code big-m-loose |
  jq -r 'def esc: gsub("(?<c>[][\\\\.*^$+?(){}|/])"; "\\\(.c)");   # for the pattern
         def resc: gsub("(?<c>[\\\\&/])"; "\\\(.c)");                  # for the replacement
         .diagnostics[] | select(.suggestion != null) | .suggestion as $s
         | "/^ *\(.subject.name | esc):/ s/([ +-]) \($s.current | fabs | tostring | esc) \($s.coefficientOf | esc)( |$)/\\1 \($s.proposed | fabs | tostring | resc) \($s.coefficientOf | resc)\\2/"' > "$script"
sed -E -f "$script" "$in" > "$out"
echo "applied $(wc -l < "$script" | tr -d ' ') suggestion(s): $in -> $out"
