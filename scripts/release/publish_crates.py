#!/usr/bin/env python3
"""Publish all Acteon workspace crates to crates.io in topological order.

Features:
- Computes the exact acyclic dependency order (normal, build, and dev deps)
  directly from `cargo metadata`.
- Checks crates.io before each crate and skips versions already published
  (safe to stop and resume at any time).
- Automatically parses crates.io HTTP 429 retry timestamps
  (`Please try again after ...`) and sleeps until the next publish window.
- Waits for each published crate to appear in the crates.io sparse index
  before moving on to downstream crates that depend on it.

Requires Python 3.9+ standard library only (no third-party packages).
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
from email.utils import parsedate_to_datetime
import heapq
import json
import math
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any


USER_AGENT = "acteon-release-publisher/0.1.0 (+https://github.com/penserai/acteon)"
RETRY_AFTER_RE = re.compile(
    r"Please try again after\s+([A-Za-z]{3},\s+\d{1,2}\s+[A-Za-z]{3}\s+\d{4}\s+\d{2}:\d{2}:\d{2}\s+\w+)",
    re.IGNORECASE,
)


def log(msg: str) -> None:
    ts = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    print(f"[{ts}] {msg}", flush=True)


def load_workspace_packages(repo_root: Path) -> list[dict[str, Any]]:
    raw = subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--no-deps"],
        cwd=repo_root,
        text=True,
    )
    meta = json.loads(raw)
    member_ids = set(meta["workspace_members"])
    packages = [p for p in meta["packages"] if p["id"] in member_ids]
    return packages


def topological_order(packages: list[dict[str, Any]]) -> list[dict[str, Any]]:
    by_name = {p["name"]: p for p in packages}
    in_degree: dict[str, int] = {name: 0 for name in by_name}
    dependents: dict[str, list[str]] = {name: [] for name in by_name}

    for pkg in packages:
        name = pkg["name"]
        seen_deps: set[str] = set()
        for dep in pkg.get("dependencies", []):
            dep_name = dep["name"]
            if dep_name in by_name and dep_name != name and dep_name not in seen_deps:
                seen_deps.add(dep_name)
                dependents[dep_name].append(name)
                in_degree[name] += 1

    heap = [name for name, deg in in_degree.items() if deg == 0]
    heapq.heapify(heap)
    ordered_names: list[str] = []

    while heap:
        current = heapq.heappop(heap)
        ordered_names.append(current)
        for dep_of_current in sorted(dependents[current]):
            in_degree[dep_of_current] -= 1
            if in_degree[dep_of_current] == 0:
                heapq.heappush(heap, dep_of_current)

    if len(ordered_names) != len(by_name):
        remaining = sorted(set(by_name) - set(ordered_names))
        raise RuntimeError(
            f"Dependency cycle detected among workspace crates: {', '.join(remaining)}"
        )

    return [by_name[name] for name in ordered_names]


def sparse_index_url(crate_name: str) -> str:
    lower = crate_name.lower()
    if len(lower) == 1:
        prefix = "1"
    elif len(lower) == 2:
        prefix = "2"
    elif len(lower) == 3:
        prefix = f"3/{lower[0]}"
    else:
        prefix = f"{lower[0:2]}/{lower[2:4]}"
    return f"https://index.crates.io/{prefix}/{lower}"


def http_get_status(url: str, timeout: int = 20) -> tuple[int, str]:
    req = urllib.request.Request(
        url,
        headers={
            "User-Agent": USER_AGENT,
            "Cache-Control": "no-cache",
            "Pragma": "no-cache",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.status, resp.read().decode("utf-8", errors="replace")
    except urllib.error.HTTPError as err:
        body = err.read().decode("utf-8", errors="replace")
        return err.code, body


def is_version_published(crate_name: str, version: str) -> bool:
    url = f"https://crates.io/api/v1/crates/{crate_name}/{version}"
    for attempt in range(1, 5):
        try:
            status, _ = http_get_status(url)
            if status == 200:
                return True
            if status == 404:
                return False
            log(f"Unexpected HTTP {status} checking {crate_name} {version} (attempt {attempt}/4)")
        except Exception as exc:  # noqa: BLE001
            log(f"Network error checking {crate_name} {version} (attempt {attempt}/4): {exc}")
        time.sleep(min(30, 3 * attempt))
    raise RuntimeError(f"Failed to check crates.io status for {crate_name} {version}")


def is_in_sparse_index(crate_name: str, version: str) -> bool:
    url = sparse_index_url(crate_name)
    try:
        status, body = http_get_status(url)
    except Exception:  # noqa: BLE001
        return False
    if status != 200:
        return False
    for line in body.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            entry = json.loads(line)
        except json.JSONDecodeError:
            continue
        if entry.get("vers") == version:
            return True
    return False


def wait_for_sparse_index(crate_name: str, version: str, timeout_secs: int = 180) -> None:
    deadline = time.monotonic() + timeout_secs
    while time.monotonic() < deadline:
        if is_in_sparse_index(crate_name, version):
            log(f"Sparse index confirmed {crate_name} {version} is live.")
            return
        time.sleep(4)
    raise RuntimeError(
        f"Timed out after {timeout_secs}s waiting for {crate_name} {version} "
        f"to appear in {sparse_index_url(crate_name)}"
    )


def parse_retry_after_seconds(output: str) -> int | None:
    match = RETRY_AFTER_RE.search(output)
    if match:
        date_str = match.group(1)
        try:
            retry_at = parsedate_to_datetime(date_str)
            if retry_at.tzinfo is None:
                retry_at = retry_at.replace(tzinfo=timezone.utc)
            now = datetime.now(timezone.utc)
            delta = (retry_at - now).total_seconds()
            return max(15, math.ceil(delta) + 15)
        except Exception as exc:  # noqa: BLE001
            log(f"Could not parse retry timestamp {date_str!r}: {exc}")

    lower = output.lower()
    if "429" in lower or "too many requests" in lower or "too many new crates" in lower or "rate limit" in lower:
        return 615
    return None


def write_state(
    state_file: Path | None,
    *,
    ordered: list[dict[str, Any]],
    published: set[str],
    current: str | None,
    status: str,
    next_retry_utc: str | None = None,
) -> None:
    if state_file is None:
        return
    state_file.parent.mkdir(parents=True, exist_ok=True)
    payload = {
        "updated_at_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "status": status,
        "total": len(ordered),
        "published_count": len(published),
        "remaining_count": len(ordered) - len(published),
        "current": current,
        "next_retry_utc": next_retry_utc,
        "published": [p["name"] for p in ordered if p["name"] in published],
        "remaining": [p["name"] for p in ordered if p["name"] not in published],
    }
    state_file.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")


def run_cargo_publish(
    repo_root: Path,
    crate_name: str,
    *,
    allow_dirty: bool,
    no_verify: bool,
    dry_run: bool,
) -> tuple[int, str]:
    cmd = ["cargo", "publish", "-p", crate_name]
    if dry_run:
        cmd.append("--dry-run")
    if allow_dirty:
        cmd.append("--allow-dirty")
    if no_verify:
        cmd.append("--no-verify")

    log(f"Running: {' '.join(cmd)}")
    proc = subprocess.Popen(
        cmd,
        cwd=repo_root,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    assert proc.stdout is not None
    lines: list[str] = []
    for line in proc.stdout:
        sys.stdout.write(line)
        sys.stdout.flush()
        lines.append(line)
    proc.wait()
    return proc.returncode, "".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Publish Acteon workspace crates to crates.io in topological order."
    )
    parser.add_argument(
        "--list",
        action="store_true",
        help="Print the topological publish order and exit.",
    )
    parser.add_argument(
        "--status",
        action="store_true",
        help="Query crates.io for all workspace crates and print publish progress.",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Run `cargo publish --workspace --dry-run` instead of publishing.",
    )
    parser.add_argument(
        "--version",
        help="Assert all workspace crates match this exact version before publishing.",
    )
    parser.add_argument(
        "--start-from",
        help="Begin publishing at this crate name (earlier crates are skipped).",
    )
    parser.add_argument(
        "--only",
        help="Comma-separated list of crate names to publish (ordered topologically).",
    )
    parser.add_argument(
        "--max-publishes",
        type=int,
        default=0,
        help="Stop after publishing N new crates (0 = unlimited).",
    )
    parser.add_argument(
        "--allow-dirty",
        action="store_true",
        help="Pass --allow-dirty to `cargo publish`.",
    )
    parser.add_argument(
        "--no-verify",
        action="store_true",
        help="Pass --no-verify to `cargo publish`.",
    )
    parser.add_argument(
        "--delay-seconds",
        type=int,
        default=5,
        help="Seconds to pause after sparse index confirmation (default: 5).",
    )
    parser.add_argument(
        "--state-file",
        type=Path,
        help="Optional JSON file updated with live publish progress.",
    )
    args = parser.parse_args()

    repo_root = Path(__file__).resolve().parents[2]
    packages = load_workspace_packages(repo_root)
    ordered = topological_order(packages)

    if args.version:
        mismatched = [
            f"{p['name']}={p['version']}" for p in ordered if p["version"] != args.version
        ]
        if mismatched:
            log(f"ERROR: Version mismatch (expected {args.version}): {', '.join(mismatched)}")
            return 1

    if args.list:
        for idx, pkg in enumerate(ordered, start=1):
            print(f"{idx:2d}. {pkg['name']} {pkg['version']}")
        return 0

    if args.dry_run:
        cmd = ["cargo", "publish", "--workspace", "--dry-run"]
        if args.allow_dirty:
            cmd.append("--allow-dirty")
        if args.no_verify:
            cmd.append("--no-verify")
        log(f"Running workspace dry-run: {' '.join(cmd)}")
        return subprocess.call(cmd, cwd=repo_root)

    if args.status:
        published_count = 0
        for idx, pkg in enumerate(ordered, start=1):
            live = is_version_published(pkg["name"], pkg["version"])
            marker = "PUBLISHED" if live else "PENDING  "
            if live:
                published_count += 1
            print(f"{idx:2d}. [{marker}] {pkg['name']} {pkg['version']}", flush=True)
            time.sleep(0.25)
        print(f"\nSummary: {published_count}/{len(ordered)} crates published.")
        return 0

    target_list = ordered
    if args.only:
        wanted = {item.strip() for item in args.only.split(",") if item.strip()}
        known = {p["name"] for p in ordered}
        unknown = sorted(wanted - known)
        if unknown:
            log(f"ERROR: Unknown crate(s) in --only: {', '.join(unknown)}")
            return 1
        target_list = [p for p in ordered if p["name"] in wanted]

    if args.start_from:
        names = [p["name"] for p in target_list]
        if args.start_from not in names:
            log(f"ERROR: Crate {args.start_from!r} not found in target publish list.")
            return 1
        target_list = target_list[names.index(args.start_from) :]

    published: set[str] = set()
    newly_published = 0
    log(f"Starting crates.io release for {len(target_list)} crate(s) (total workspace: {len(ordered)}).")
    write_state(
        args.state_file,
        ordered=ordered,
        published=published,
        current=None,
        status="running",
    )

    for idx, pkg in enumerate(target_list, start=1):
        name = pkg["name"]
        version = pkg["version"]
        log(f"=== [{idx}/{len(target_list)}] {name} {version} ===")

        if is_version_published(name, version):
            log(f"Skipping {name} {version}: already published on crates.io.")
            published.add(name)
            write_state(
                args.state_file,
                ordered=ordered,
                published=published,
                current=name,
                status="running",
            )
            continue

        while True:
            write_state(
                args.state_file,
                ordered=ordered,
                published=published,
                current=name,
                status="publishing",
            )
            code, output = run_cargo_publish(
                repo_root,
                name,
                allow_dirty=args.allow_dirty,
                no_verify=args.no_verify,
                dry_run=False,
            )
            if code == 0:
                log(f"Uploaded {name} {version}. Waiting for sparse index visibility...")
                wait_for_sparse_index(name, version)
                published.add(name)
                newly_published += 1
                write_state(
                    args.state_file,
                    ordered=ordered,
                    published=published,
                    current=name,
                    status="running",
                )
                if args.delay_seconds > 0:
                    time.sleep(args.delay_seconds)
                break

            if "already uploaded" in output.lower() or "already exists" in output.lower():
                log(f"{name} {version} reported as already uploaded; verifying sparse index...")
                wait_for_sparse_index(name, version)
                published.add(name)
                write_state(
                    args.state_file,
                    ordered=ordered,
                    published=published,
                    current=name,
                    status="running",
                )
                break

            retry_wait = parse_retry_after_seconds(output)
            if retry_wait is not None:
                wake_utc = datetime.fromtimestamp(
                    time.time() + retry_wait, tz=timezone.utc
                ).strftime("%Y-%m-%dT%H:%M:%SZ")
                log(
                    f"Rate limited by crates.io on {name} {version}. "
                    f"Sleeping {retry_wait}s until {wake_utc}..."
                )
                write_state(
                    args.state_file,
                    ordered=ordered,
                    published=published,
                    current=name,
                    status="rate_limited",
                    next_retry_utc=wake_utc,
                )
                time.sleep(retry_wait)
                continue

            log(f"ERROR: Failed to publish {name} {version} (exit code {code}). Stopping.")
            write_state(
                args.state_file,
                ordered=ordered,
                published=published,
                current=name,
                status="failed",
            )
            return code

        if args.max_publishes > 0 and newly_published >= args.max_publishes:
            log(f"Reached --max-publishes={args.max_publishes}. Stopping cleanly.")
            write_state(
                args.state_file,
                ordered=ordered,
                published=published,
                current=None,
                status="paused",
            )
            return 0

    log(f"Completed! Published {newly_published} new crate(s); {len(published)}/{len(target_list)} verified live.")
    write_state(
        args.state_file,
        ordered=ordered,
        published=published,
        current=None,
        status="completed",
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
