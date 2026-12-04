#!/usr/bin/env python3
"""Negative drift checks for S02 executable wire-contract coverage."""

from __future__ import annotations

import json
import shutil
import tempfile
import unittest
from pathlib import Path

import wire_contracts


def build_minimal_valid_tree(root: Path) -> None:
    """Create a minimal valid repository layout for isolated drift tests."""
    fixtures = root / "clients/contract-fixtures"
    fixtures.mkdir(parents=True)
    (root / "crates/server/src/api").mkdir(parents=True)
    (root / "crates/client/src").mkdir(parents=True)
    (root / "clients/python/tests").mkdir(parents=True)
    (root / "clients/nodejs/src").mkdir(parents=True)
    (root / "clients/go/acteon").mkdir(parents=True)
    (root / "clients/java/src/test/java/com/acteon/client").mkdir(parents=True)

    (fixtures / "sample.json").write_text('{"ok": true}\n')
    (fixtures / "quota-schema.json").write_text(
        json.dumps(
            {
                "roots": [
                    "CreateQuotaRequest",
                    "UpdateQuotaRequest",
                    "QuotaResponse",
                    "QuotaUsageResponse",
                    "ListQuotasResponse",
                    "ErrorResponse",
                ],
                "schemas": {},
            }
        )
    )
    (fixtures / "platform-api.json").write_text(
        json.dumps({"operations": [{"name": "health"}]})
    )
    (fixtures / "wire-contracts.json").write_text(
        json.dumps(
            {
                "sample.json": {
                    "canonical": "sample DTO",
                    "mode": "shared_fixture",
                    "consumers": ["clients/python/tests/test_sample.py"],
                },
                "quota-schema.json": {
                    "canonical": "quota schema",
                    "mode": "generated",
                    "consumers": ["crates/server/src/api/wire_schema.rs"],
                },
                "platform-api.json": {
                    "canonical": "route manifest",
                    "mode": "generated",
                    "consumers": ["crates/client/src/platform_catalog.rs"],
                },
            }
        )
    )
    (root / "crates/server/src/api/routes.json").write_text(
        json.dumps({"routes": [{"name": "health"}], "logical_variants": []})
    )
    (root / "crates/server/src/api/openapi.rs").write_text("pub struct ApiDoc;\n")
    (root / "crates/server/src/api/wire_schema.rs").write_text(
        '#[test]\nfn checked_quota_schema() { let _ = "quota-schema.json"; }\n'
    )
    (root / "crates/client/src/platform_catalog.rs").write_text("// generated\n")
    (root / "clients/python/tests/test_sample.py").write_text(
        'def test_sample():\n    assert "sample.json"\n'
    )
    (root / "crates/client/src/platform.rs").write_text(
        "#[test]\nfn platform_catalog_ok() {}\n"
    )
    (root / "clients/python/tests/test_platform.py").write_text(
        "def test_platform():\n    assert True\n"
    )
    (root / "clients/nodejs/src/platform.test.ts").write_text(
        'it("platform", () => {});\n'
    )
    (root / "clients/go/acteon/platform_test.go").write_text(
        "package acteon\nfunc TestPlatform(t *testing.T) {}\n"
    )
    (root / "clients/java/src/test/java/com/acteon/client/PlatformTest.java").write_text(
        "@Test\nvoid testPlatform() {}\n"
    )


class WireContractDriftTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="acteon-s02-"))
        build_minimal_valid_tree(self.tmp)

    def tearDown(self) -> None:
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_real_repository_passes(self) -> None:
        stats = wire_contracts.validate_wire_contracts(wire_contracts.ROOT)
        self.assertGreaterEqual(stats["families"], 22)
        self.assertGreaterEqual(stats["operations"], 244)
        self.assertGreater(stats["test_identifiers"], 100)

    def test_minimal_tree_passes(self) -> None:
        stats = wire_contracts.validate_wire_contracts(self.tmp)
        self.assertEqual(stats["families"], 3)
        self.assertEqual(stats["operations"], 1)

    def test_orphan_fixture_fails(self) -> None:
        (self.tmp / "clients/contract-fixtures/orphan.json").write_text("{}\n")
        with self.assertRaisesRegex(AssertionError, "wire inventory drift"):
            wire_contracts.validate_wire_contracts(self.tmp)

    def test_consumer_not_referencing_fixture_fails(self) -> None:
        (self.tmp / "clients/python/tests/test_sample.py").write_text(
            "def test_unrelated():\n    assert True\n"
        )
        with self.assertRaisesRegex(AssertionError, "does not reference fixture"):
            wire_contracts.validate_wire_contracts(self.tmp)

    def test_consumer_without_executable_test_identifier_fails(self) -> None:
        (self.tmp / "clients/python/tests/test_sample.py").write_text(
            '# mentions "sample.json" but defines no test\n'
        )
        with self.assertRaisesRegex(AssertionError, "no executable test identifiers"):
            wire_contracts.validate_wire_contracts(self.tmp)

    def test_operation_denominator_drift_fails(self) -> None:
        (self.tmp / "crates/server/src/api/routes.json").write_text(
            json.dumps(
                {
                    "routes": [{"name": "health"}, {"name": "unmapped_route"}],
                    "logical_variants": [],
                }
            )
        )
        with self.assertRaisesRegex(AssertionError, "operation denominator drift"):
            wire_contracts.validate_wire_contracts(self.tmp)

    def test_internal_authority_leak_fails(self) -> None:
        quota_path = self.tmp / "clients/contract-fixtures/quota-schema.json"
        data = json.loads(quota_path.read_text())
        data["schemas"]["Leak"] = {"properties": {"permit_secret": {"type": "string"}}}
        quota_path.write_text(json.dumps(data))
        with self.assertRaisesRegex(AssertionError, "internal authority leaked"):
            wire_contracts.validate_wire_contracts(self.tmp)


if __name__ == "__main__":
    unittest.main()
