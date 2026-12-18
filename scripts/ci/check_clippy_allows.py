#!/usr/bin/env python3
"""Guardrail: prevent regressions on production Clippy suppression attributes.

Enforces two invariants established during the refactoring campaign across
non-test, non-generated Rust production files under `crates/**/src/**/*.rs`:

1. No `#[allow(...clippy::too_many_lines...)]` in production runtime code
   (static SQL DDL in `migrations.rs` and generated `platform_catalog.rs` are
   excluded).
2. No `#[allow(...clippy::too_many_arguments...)]` on private/internal
   functions (`fn`, `async fn`, `pub(crate) fn`, `pub(super) fn`,
   `pub(in ...) fn`). Public API methods/constructors (`pub fn` / `pub async fn`)
   may still carry the attribute for API stability.
"""

from __future__ import annotations

import pathlib
import re
import subprocess
import sys

EXCLUDED_SUBSTRINGS = (
    "platform_catalog",
    "/examples/",
    "/tests/",
    "/testing/",
    "/scenario/",
)

EXCLUDED_SUFFIXES = (
    "/tests.rs",
    "_tests.rs",
    "_test.rs",
    "/testing.rs",
    "/migrations.rs",
)

ALLOW_FORBIDDEN_LINTS_RE = re.compile(
    r"#!?\s*\[\s*allow\s*\([^]]*clippy::("
    r"too_many_lines|cognitive_complexity|type_complexity|large_enum_variant|similar_names|needless_continue"
    r")\b"
)
ALLOW_TOO_MANY_ARGS_RE = re.compile(r"#!?\s*\[\s*allow\s*\([^]]*clippy::too_many_arguments")
CFG_TEST_RE = re.compile(r"^\s*#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")
PUBLIC_FN_RE = re.compile(r"^\s*pub\s+(?:async\s+|unsafe\s+|const\s+)*fn\b")
ANY_FN_RE = re.compile(
    r"^\s*(?:pub(?:\s*\([^)]*\))?\s+)?(?:async\s+|unsafe\s+|const\s+|extern\s+\"[^\"]*\"\s+)*fn\b"
)


def is_excluded(path: str) -> bool:
    if not path.endswith(".rs") or "/src/" not in path:
        return True
    if any(part in path for part in EXCLUDED_SUBSTRINGS):
        return True
    return path.endswith(EXCLUDED_SUFFIXES)


def next_fn_signature(lines: list[str], start_idx: int) -> str | None:
    """Find the function signature line following an attribute at `start_idx`."""
    for idx in range(start_idx + 1, min(len(lines), start_idx + 25)):
        stripped = lines[idx].strip()
        if not stripped or stripped.startswith("//") or stripped.startswith("#["):
            continue
        if ANY_FN_RE.match(lines[idx]):
            return lines[idx]
        # Attribute may span multiple lines (e.g., multiline `#[allow(...)]` or doc attr).
        if stripped.startswith("]") or stripped.endswith(","):
            continue
        return None
    return None


def check_file(path: pathlib.Path) -> tuple[list[str], int]:
    """Return `(violations, public_too_many_args_count)` for one Rust file."""
    text = path.read_text(encoding="utf-8")
    lines = text.splitlines()
    violations: list[str] = []
    public_args_allows = 0

    in_cfg_test = False
    cfg_test_depth = 0
    awaiting_cfg_test_body = False

    for idx, line in enumerate(lines):
        if not in_cfg_test and CFG_TEST_RE.match(line):
            awaiting_cfg_test_body = True
            continue

        if awaiting_cfg_test_body:
            opens = line.count("{")
            closes = line.count("}")
            if opens > 0:
                in_cfg_test = True
                awaiting_cfg_test_body = False
                cfg_test_depth = opens - closes
                if cfg_test_depth <= 0:
                    in_cfg_test = False
            elif line.strip().endswith(";"):
                # e.g., `#[cfg(test)] mod tests;`
                awaiting_cfg_test_body = False
            continue

        if in_cfg_test:
            cfg_test_depth += line.count("{") - line.count("}")
            if cfg_test_depth <= 0:
                in_cfg_test = False
            continue

        lineno = idx + 1
        match = ALLOW_FORBIDDEN_LINTS_RE.search(line)
        if match:
            lint = match.group(1)
            violations.append(
                f"FAIL: {path}:{lineno}: disallowed #[allow(clippy::{lint})] in production code"
            )

        if ALLOW_TOO_MANY_ARGS_RE.search(line):
            sig = next_fn_signature(lines, idx)
            if sig is not None and PUBLIC_FN_RE.match(sig):
                public_args_allows += 1
            else:
                violations.append(
                    f"FAIL: {path}:{lineno}: disallowed #[allow(clippy::too_many_arguments)] on private/internal function"
                )

    return violations, public_args_allows


def main() -> int:
    raw = subprocess.check_output(["git", "ls-files", "-z", "crates"], text=False)
    files = [p.decode("utf-8") for p in raw.split(b"\0") if p]

    all_violations: list[str] = []
    checked = 0
    public_args_allows = 0

    for rel in files:
        if is_excluded(rel):
            continue
        path = pathlib.Path(rel)
        if not path.is_file():
            continue
        checked += 1
        violations, pub_count = check_file(path)
        all_violations.extend(violations)
        public_args_allows += pub_count

    if all_violations:
        for v in all_violations:
            print(v, file=sys.stderr)
        print(
            f"\n{len(all_violations)} disallowed Clippy suppression(s) found. "
            "Decompose long functions or bundle parameters into a context struct.",
            file=sys.stderr,
        )
        return 1

    print(
        f"OK: {checked} production Rust files checked; "
        f"0 forbidden complexity/style allows, 0 private too_many_arguments "
        f"({public_args_allows} public API too_many_arguments allowed)."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
