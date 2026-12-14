#!/usr/bin/env bash
# Summarise the tests that skipped in a `cargo test -- --show-output` log,
# as Markdown for a CI job summary: each reason with how many tests gave it.
#
# Usage: ci-skips.sh <test log>
set -euo pipefail

log=$1
skips=$(grep -o 'skipping: .*' "$log" | sed 's/^skipping: //' | sort | uniq -c | sort -rn || true)
echo "### Skipped tests"
echo
if [[ -z $skips ]]; then
  echo "None."
  exit 0
fi
total=$(awk '{n += $1} END {print n}' <<<"$skips")
echo "$total tests skipped (they pass without running):"
echo
echo '| Tests | Reason |'
echo '|---:|---|'
while read -r n reason; do
  echo "| $n | ${reason//|/\\|} |"
done <<<"$skips"
