import json
from pathlib import Path

import httpx
import pytest

from acteon_client import ActeonClient, AsyncActeonClient, PermitReference
from acteon_client.errors import HttpError

FIXTURE = json.loads(
    (Path(__file__).parents[2] / "contract-fixtures/dlq-recovery.json").read_text()
)


def handler():
    cases = [
        ("GET", "", None, "empty_page"),
        ("GET", "/a%2Fb", None, "record"),
        ("POST", "/a%2Fb/claim", "claim_request", "claim"),
        ("POST", "/a%2Fb/replay", "token_request", "record"),
        ("POST", "/a%2Fb/acknowledge", "acknowledge_request", "record"),
        ("POST", "/a%2Fb/discard", "discard_request", "record"),
        ("POST", "/a%2Fb/resolve", "resolve_request", "record"),
        ("POST", "/a%2Fb/replay", "token_request", "conflict"),
    ]
    seen = []

    def handle(req):
        method, suffix, body_key, response_key = cases[len(seen)]
        seen.append(req)
        assert req.headers["authorization"] == "Bearer test-key"
        assert req.method == method
        assert req.url.raw_path.split(b"?")[0].decode() == "/v1/dlq/entries" + suffix
        if not suffix:
            assert req.url.params["cursor"] == "opaque:next/page"
            assert req.url.params["include_resolved"] == "true"
            assert req.url.params["limit"] == "7"
        if body_key:
            assert json.loads(req.content) == FIXTURE[body_key]
        if suffix.endswith("replay"):
            assert json.loads(req.headers["x-acteon-execution-permits"]) == FIXTURE["permits"]
        if response_key == "conflict":
            return httpx.Response(409, json={"error": "uncertain"})
        return httpx.Response(200, json=FIXTURE[response_key])

    return handle, seen


def test_sync_recovery_wire_contract():
    handle, seen = handler()
    with ActeonClient("http://localhost", api_key="test-key") as client:
        client._client.close()
        client._client = httpx.Client(transport=httpx.MockTransport(handle))
        page = client.dlq_entries(cursor="opaque:next/page", limit=7, include_resolved=True)
        assert not page.entries and page.next_cursor == "opaque:next/page"
        record = client.dlq_entry("a/b")
        assert record.action["payload"] == {"value": "original"}
        assert record.replay_outcome == FIXTURE["record"]["replay_outcome"]
        claim = client.dlq_claim("a/b", **FIXTURE["claim_request"])
        assert claim.claim_token == FIXTURE["claim"]["claim_token"]
        permits = [PermitReference(**entry) for entry in FIXTURE["permits"]]
        client.dlq_replay("a/b", claim.claim_token, permits=permits)
        client.dlq_acknowledge("a/b", **FIXTURE["acknowledge_request"])
        client.dlq_discard("a/b", **FIXTURE["discard_request"])
        client.dlq_resolve("a/b", **FIXTURE["resolve_request"])
        with pytest.raises(HttpError) as error:
            client.dlq_replay("a/b", claim.claim_token, permits=permits)
        assert error.value.status == 409
    assert len(seen) == 8


@pytest.mark.asyncio
async def test_async_recovery_wire_contract():
    handle, seen = handler()
    async with AsyncActeonClient("http://localhost", api_key="test-key") as client:
        await client._client.aclose()
        client._client = httpx.AsyncClient(transport=httpx.MockTransport(handle))
        page = await client.dlq_entries(cursor="opaque:next/page", limit=7, include_resolved=True)
        assert not page.entries and page.next_cursor == "opaque:next/page"
        record = await client.dlq_entry("a/b")
        assert record.action["payload"] == {"value": "original"}
        assert record.replay_outcome == FIXTURE["record"]["replay_outcome"]
        claim = await client.dlq_claim("a/b", **FIXTURE["claim_request"])
        assert claim.claim_token == FIXTURE["claim"]["claim_token"]
        permits = [PermitReference(**entry) for entry in FIXTURE["permits"]]
        await client.dlq_replay("a/b", claim.claim_token, permits=permits)
        await client.dlq_acknowledge("a/b", **FIXTURE["acknowledge_request"])
        await client.dlq_discard("a/b", **FIXTURE["discard_request"])
        await client.dlq_resolve("a/b", **FIXTURE["resolve_request"])
        with pytest.raises(HttpError) as error:
            await client.dlq_replay("a/b", claim.claim_token, permits=permits)
        assert error.value.status == 409
    assert len(seen) == 8


def test_bounded_count_and_legacy_defaults():
    from acteon_client import DlqStatsResponse

    stats = DlqStatsResponse.from_dict(FIXTURE["stats"])
    assert stats.recoverable and not stats.count_is_exact
    legacy = DlqStatsResponse.from_dict({"enabled": True, "count": 2})
    assert not legacy.recoverable and legacy.count_is_exact
