#!/usr/bin/env python3
"""Validate the complete cross-language wire-contract inventory."""

import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = ROOT / "clients/contract-fixtures"
INVENTORY = FIXTURES / "wire-contracts.json"


def main() -> None:
    inventory = json.loads(INVENTORY.read_text())
    fixtures = {
        path.name
        for path in FIXTURES.glob("*.json")
        if path.name != INVENTORY.name
    }
    assert set(inventory) == fixtures, (
        f"wire inventory drift: missing={sorted(fixtures - set(inventory))}, "
        f"stale={sorted(set(inventory) - fixtures)}"
    )
    for fixture, contract in inventory.items():
        json.loads((FIXTURES / fixture).read_text())
        assert contract["canonical"]
        assert contract["mode"] in {
            "generated",
            "generated_schema_plus_fixture",
            "shared_fixture",
        }
        assert contract["consumers"], f"{fixture} has no checked consumer"
        for consumer in contract["consumers"]:
            assert (ROOT / consumer).is_file(), f"missing {fixture} consumer: {consumer}"

    quota_schema = json.loads((FIXTURES / "quota-schema.json").read_text())
    assert quota_schema["roots"] == [
        "CreateQuotaRequest",
        "UpdateQuotaRequest",
        "QuotaResponse",
        "QuotaUsageResponse",
        "ListQuotasResponse",
        "ErrorResponse",
    ]
    encoded = json.dumps(quota_schema)
    for forbidden in ("history_retention", "CallerIdentity", "ApprovalKey", "permit_secret"):
        assert forbidden not in encoded, f"internal authority leaked into quota schema: {forbidden}"
    print(f"Wire contracts verified: {len(inventory)} inventoried families")


if __name__ == "__main__":
    main()
