#!/usr/bin/env bash
# Desensitization check for tracked files.
#
# The repository must never contain the upstream platform's brand names,
# account identifiers, phone numbers, tokens or e-mail addresses. Matching
# lines are reported as file:line only; matched text is deliberately not
# printed so a leak does not get copied into CI logs.
set -euo pipefail

cd "$(dirname "$0")/.."

if ! git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  echo "desensitization scan: not a git repository" >&2
  exit 2
fi

# Brand names (Chinese and romanized), known account markers, mainland mobile
# numbers, JWT-looking strings and e-mail addresses.
PATTERN='超星|学习通|(?i:chaoxing|cxfirefly|xuexitong|ru41|windy664|\btorin\b)|(?<![0-9A-Za-z])1[3-9][0-9]{9}(?![0-9A-Za-z])|eyJ[A-Za-z0-9_-]{10,}|[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}'

SELF=':(exclude)tools/desense_scan.sh'

if git -c core.quotepath=false grep -qIP -- "$PATTERN" -- . "$SELF"; then
  echo "desensitization scan: FAILED" >&2
  echo "remove or replace the following matches (file:line):" >&2
  git -c core.quotepath=false grep -nIP -- "$PATTERN" -- . "$SELF" | cut -d: -f1,2 >&2
  exit 1
fi

# Files that should never be committed even if their contents look harmless.
tracked_bad=$(git ls-files | grep -Ei '(^|/)(\.env|.*cookies?\.json|.*credential.*|.*secret.*)$' || true)
if [ -n "$tracked_bad" ]; then
  echo "desensitization scan: FAILED (sensitive-looking filenames)" >&2
  echo "$tracked_bad" >&2
  exit 1
fi

echo "desensitization scan: OK"
