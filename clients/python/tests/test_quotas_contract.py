"""Quota field semantics shared with the server, native SDKs, and browser."""

import json
from pathlib import Path

from acteon_client.models import CreateQuotaRequest, QuotaPolicy, UpdateQuotaRequest

FIXTURE = json.loads(
    (Path(__file__).parent / "../../contract-fixtures/quotas.json").read_text()
)


def test_false_flags_and_empty_replacements_survive_serialization():
    assert CreateQuotaRequest(**FIXTURE["create"]).to_dict() == FIXTURE["create"]
    assert UpdateQuotaRequest(**FIXTURE["update"]).to_dict() == FIXTURE["update"]
    assert "enabled" not in CreateQuotaRequest(**FIXTURE["legacy_create"]).to_dict()


def test_structured_windows_and_behaviors_preserve_native_string_accessors():
    for case in FIXTURE["structured"]:
        assert CreateQuotaRequest(**case["native_create"]).to_dict() == case["wire_create"]
        policy = QuotaPolicy.from_dict(case["wire_response"])
        assert policy.window == "120"
        assert policy.overage_behavior == case["native_create"]["overage_behavior"]
        update = UpdateQuotaRequest(overage_behavior=policy.overage_behavior)
        assert update.to_dict() == {"overage_behavior": case["wire_create"]["overage_behavior"]}
