#!/usr/bin/env python3
"""Require a reviewed permission assignment for every registered operation.

No automatic classification: new routes must update the checked inventory.
"""
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts/sdk"))
from platform_catalog import registered_operations  # noqa: E402


def main():
    manifest = json.loads((ROOT / "crates/server/src/api/routes.json").read_text())
    rows = manifest["routes"]
    actual = [
        {k: op[k] for k in ("name", "method", "path")}
        for op in registered_operations()
    ]
    expected = sorted(
        ({k: op[k] for k in ("name", "method", "path")} for op in rows),
        key=lambda op: op["name"],
    )
    assert actual == expected, "Registered routes and permission inventory differ"
    assert len({(r["method"], r["path"]) for r in rows}) == len(rows)
    valid = {"TimelineRead", "TimelineIngest", "TimelineLedgerManage", None, "Dispatch", "Session", "OperationsManage", "AuditRead", "StreamSubscribe", "RulesTest"}
    assert all(row["permission"] in valid for row in rows)
    public_names = {row["name"] for row in rows if row["visibility"] == "public"}
    assert {r["name"] for r in rows if r["permission"] is None} == public_names
    assert all(bool(row["permission"]) == (row["visibility"] == "protected") for row in rows)
    assert all(row["response"] in {"json", "text", "stream"} for row in rows)
    assert all(row.get("body_limit") in {None, "a2a"} for row in rows)
    print(f"Permission inventory verified: {len(rows)} operations; {len(public_names)} public contracts")


if __name__ == "__main__":
    main()
