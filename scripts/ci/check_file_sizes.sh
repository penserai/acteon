#!/usr/bin/env bash
set -euo pipefail

# Guardrail: fail if any non-generated production source file exceeds its line limit.
# Prevents monoliths from re-emerging after the workspace refactoring campaign.
MAX_LINES="${MAX_LINES:-1500}"
UI_MAX_LINES="${UI_MAX_LINES:-500}"

violations=0
checked=0

while IFS= read -r -d '' file; do
  # Only check source files in crates/, ui/src/, and clients/.
  case "$file" in
    *.rs|*.ts|*.tsx|*.py|*.go|*.java) ;;
    *) continue ;;
  esac

  # Skip generated files, examples, and test files.
  case "$file" in
    *platform_catalog*|*PlatformCatalog*) continue ;;
    */examples/*) continue ;;
    */tests/*|*/test/*|*/e2e/*) continue ;;
    */tests.rs|*_tests.rs|*_test.rs|*_test.go|*.test.ts|*.spec.ts|*Test.java) continue ;;
    clients/python/tests/*) continue ;;
  esac

  if [[ ! -f "$file" ]]; then
    continue
  fi

  limit="$MAX_LINES"
  case "$file" in
    ui/src/*.ts|ui/src/*.tsx) limit="$UI_MAX_LINES" ;;
  esac

  lines=$(wc -l < "$file" | tr -d ' ')
  checked=$((checked + 1))
  if (( lines > limit )); then
    printf 'FAIL: %s has %d lines (limit: %d)\n' "$file" "$lines" "$limit" >&2
    violations=$((violations + 1))
  fi
done < <(git ls-files -z crates ui/src clients)

if (( violations > 0 )); then
  printf '\n%d production source file(s) exceed their line limit (crates/clients: %d, ui/src: %d). Split them into focused submodules.\n' \
    "$violations" "$MAX_LINES" "$UI_MAX_LINES" >&2
  exit 1
fi

printf 'OK: %d production source files checked; all <= limits (crates/clients: %d, ui/src: %d).\n' \
  "$checked" "$MAX_LINES" "$UI_MAX_LINES"
