#!/usr/bin/env python3
"""Validate executable cross-language wire contracts, operation/DTO denominators, and test consumers."""

from __future__ import annotations

import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FORBIDDEN_AUTHORITY = (
    "history_retention",
    "CallerIdentity",
    "ApprovalKey",
    "permit_secret",
)
PLATFORM_TEST_CONSUMERS = (
    "crates/client/src/platform.rs",
    "clients/python/tests/test_platform.py",
    "clients/nodejs/src/platform.test.ts",
    "clients/go/acteon/platform_test.go",
    "clients/java/src/test/java/com/acteon/client/PlatformTest.java",
)

# Regexes to extract concrete executable test identifiers per language.
RUST_TEST_RE = re.compile(
    r"#\[(?:tokio::)?test(?:\([^\]]*\))?\]\s*(?:#\[[^\]]*\]\s*)*(?:pub\s+)?(?:async\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)",
    re.MULTILINE,
)
PY_TEST_RE = re.compile(r"^\s*(?:async\s+)?def\s+(test_[A-Za-z0-9_]+)\s*\(", re.MULTILINE)
TS_TEST_RE = re.compile(
    r"""\b(?:it|test)(?:\.each\([^)]*\))?\s*\(\s*["'`]([^"'`]+)["'`]"""
)
GO_TEST_RE = re.compile(r"^func\s+(Test[A-Za-z0-9_]+)\s*\(", re.MULTILINE)
JAVA_TEST_RE = re.compile(
    r"@Test(?:\([^\)]*\))?\s*(?:@[A-Za-z_][A-Za-z0-9_]*(?:\([^\)]*\))?\s*)*(?:public\s+|package\s+)?(?:void|[A-Za-z0-9_<>]+)\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(",
    re.MULTILINE,
)


def extract_test_identifiers(path: Path, text: str) -> list[str]:
    """Return executable test identifiers defined in a consumer file."""
    suffix = path.suffix
    if suffix == ".rs":
        return RUST_TEST_RE.findall(text)
    if suffix == ".py":
        return PY_TEST_RE.findall(text)
    if suffix == ".ts":
        return TS_TEST_RE.findall(text)
    if suffix == ".go":
        return GO_TEST_RE.findall(text)
    if suffix == ".java":
        return JAVA_TEST_RE.findall(text)
    return []


def is_generated_catalog_source(rel_path: str) -> bool:
    """Generated SDK catalog files (consumed by PLATFORM_TEST_CONSUMERS)."""
    return rel_path in {
        "crates/client/src/platform_catalog.rs",
        "clients/python/acteon_client/platform_catalog.py",
        "clients/nodejs/src/platform_catalog.ts",
        "clients/go/acteon/platform_catalog.go",
        "clients/java/src/main/java/com/acteon/client/PlatformOperation.java",
    }


def validate_wire_contracts(root: Path = ROOT) -> dict[str, int]:
    """Validate fixtures, executable consumers, operation denominator, and schema hygiene."""
    fixtures_dir = root / "clients/contract-fixtures"
    inventory_path = fixtures_dir / "wire-contracts.json"
    inventory = json.loads(inventory_path.read_text())

    fixtures = {
        path.name
        for path in fixtures_dir.glob("*.json")
        if path.name != inventory_path.name
    }
    if set(inventory) != fixtures:
        raise AssertionError(
            f"wire inventory drift: missing={sorted(fixtures - set(inventory))}, "
            f"stale={sorted(set(inventory) - fixtures)}"
        )

    verified_test_ids = 0
    verified_pairs = 0

    for fixture, contract in inventory.items():
        json.loads((fixtures_dir / fixture).read_text())
        assert contract["canonical"], f"{fixture} missing canonical description"
        assert contract["mode"] in {
            "generated",
            "generated_schema_plus_fixture",
            "shared_fixture",
        }, f"{fixture} has invalid mode: {contract['mode']}"
        assert contract["consumers"], f"{fixture} has no checked consumer"

        for consumer in contract["consumers"]:
            consumer_path = root / consumer
            assert consumer_path.is_file(), f"missing {fixture} consumer: {consumer}"
            verified_pairs += 1

            # Generated SDK catalog files are verified via PLATFORM_TEST_CONSUMERS below.
            if is_generated_catalog_source(consumer):
                continue

            text = consumer_path.read_text(encoding="utf-8")
            assert fixture in text, (
                f"consumer {consumer} does not reference fixture {fixture}"
            )
            test_ids = extract_test_identifiers(consumer_path, text)
            assert test_ids, (
                f"consumer {consumer} for {fixture} has no executable test identifiers"
            )
            verified_test_ids += len(test_ids)

    # Verify quota schema roots and absence of internal authority fields.
    quota_schema = json.loads((fixtures_dir / "quota-schema.json").read_text())
    assert quota_schema["roots"] == [
        "CreateQuotaRequest",
        "UpdateQuotaRequest",
        "QuotaResponse",
        "QuotaUsageResponse",
        "ListQuotasResponse",
        "ErrorResponse",
    ]
    encoded_quota = json.dumps(quota_schema)
    for forbidden in FORBIDDEN_AUTHORITY:
        assert forbidden not in encoded_quota, (
            f"internal authority leaked into quota schema: {forbidden}"
        )

    # Verify complete operation denominator parity between routes.json and platform-api.json.
    routes_path = root / "crates/server/src/api/routes.json"
    platform_api_path = fixtures_dir / "platform-api.json"
    routes_manifest = json.loads(routes_path.read_text())
    platform_api = json.loads(platform_api_path.read_text())

    logical_variants = routes_manifest.get("logical_variants", {})
    route_names = {r["name"] for r in routes_manifest["routes"]}
    if isinstance(logical_variants, dict):
        expanded_variants = {
            op["name"]
            for variants in logical_variants.values()
            for op in variants
        }
        expected_ops = (route_names - set(logical_variants.keys())) | expanded_variants
    else:
        expected_ops = route_names | {v["name"] for v in logical_variants}
    actual_ops = {op["name"] for op in platform_api["operations"]}
    if expected_ops != actual_ops:
        raise AssertionError(
            f"operation denominator drift: missing={sorted(expected_ops - actual_ops)}, "
            f"extra={sorted(actual_ops - expected_ops)}"
        )

    # Verify every SDK platform catalog test file exists and has executable tests.
    for platform_test in PLATFORM_TEST_CONSUMERS:
        test_path = root / platform_test
        assert test_path.is_file(), f"missing platform catalog test: {platform_test}"
        test_ids = extract_test_identifiers(test_path, test_path.read_text(encoding="utf-8"))
        assert test_ids, f"platform test {platform_test} has no executable test identifiers"
        verified_test_ids += len(test_ids)

    # Verify OpenAPI DTO denominator contains no leaked internal authority types.
    openapi_path = root / "crates/server/src/api/openapi.rs"
    openapi_text = openapi_path.read_text(encoding="utf-8")
    for forbidden in FORBIDDEN_AUTHORITY:
        assert forbidden not in openapi_text, (
            f"internal authority leaked into OpenAPI definition: {forbidden}"
        )

    return {
        "families": len(inventory),
        "consumer_pairs": verified_pairs,
        "test_identifiers": verified_test_ids,
        "operations": len(actual_ops),
    }


def main() -> None:
    stats = validate_wire_contracts(ROOT)
    print(
        "Wire contracts verified: "
        f"{stats['families']} families, "
        f"{stats['operations']} logical operations, "
        f"{stats['consumer_pairs']} checked consumers, "
        f"{stats['test_identifiers']} executable test identifiers"
    )


if __name__ == "__main__":
    main()
