import json
from pathlib import Path

import httpx
import pytest

from acteon_client import ActeonClient, AsyncActeonClient

FIXTURE = json.loads(
    (Path(__file__).parents[2] / "contract-fixtures/retention-pagination.json").read_text()
)


def transport():
    seen = []

    def handle(request):
        assert request.method == "GET"
        assert request.url.path == "/v1/retention"
        assert request.headers["authorization"] == "Bearer test-key"
        expected = {"limit": "7", "offset": "3"}
        if seen:
            expected["cursor"] = FIXTURE["empty_page"]["next_cursor"]
        assert dict(request.url.params) == expected
        seen.append(request)
        return httpx.Response(200, json=FIXTURE["empty_page" if len(seen) == 1 else "page"])

    return httpx.MockTransport(handle), seen


def assert_first(page):
    assert not page.policies and page.count == 0
    assert page.examined == 3 and page.index_migration
    assert page.next_cursor == FIXTURE["empty_page"]["next_cursor"]


def assert_last(page):
    assert page.next_cursor is None and not page.index_migration
    assert page.count == 1 and page.examined == 1
    assert page.policies[0].id == "retention-a"
    assert page.policies[0].audit_ttl_seconds == 120
    assert page.policies[0].state_ttl_seconds is None
    assert page.policies[0].event_ttl_seconds is None


def test_sync_retention_empty_page_continues():
    mock, seen = transport()
    with ActeonClient("http://localhost", api_key="test-key") as client:
        client._client.close()
        client._client = httpx.Client(transport=mock)
        first = client.list_retention(7, 3)
        assert_first(first)
        assert_last(client.list_retention(7, 3, cursor=first.next_cursor))
    assert len(seen) == 2


@pytest.mark.asyncio
async def test_async_retention_empty_page_continues():
    mock, seen = transport()
    async with AsyncActeonClient("http://localhost", api_key="test-key") as client:
        await client._client.aclose()
        client._client = httpx.AsyncClient(transport=mock)
        first = await client.list_retention(7, 3)
        assert_first(first)
        assert_last(await client.list_retention(7, 3, cursor=first.next_cursor))
    assert len(seen) == 2
