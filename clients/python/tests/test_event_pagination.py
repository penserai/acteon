import json
from pathlib import Path

import httpx
import pytest

from acteon_client import ActeonClient, AsyncActeonClient, EventQuery

FIXTURE = json.loads(
    (Path(__file__).parents[2] / "contract-fixtures/event-pagination.json").read_text()
)


def transport():
    seen = []

    def handle(request):
        assert request.method == "GET"
        assert request.url.path == "/v1/events"
        assert request.headers["authorization"] == "Bearer test-key"
        expected = {"limit": "7", "status": "open"}
        if seen:
            expected["cursor"] = FIXTURE["empty_page"]["next_cursor"]
        assert dict(request.url.params) == expected
        seen.append(request)
        return httpx.Response(200, json=FIXTURE["empty_page" if len(seen) == 1 else "page"])

    return httpx.MockTransport(handle), seen


def assert_first(page):
    assert not page.events and page.count == 0
    assert page.examined == 3 and page.index_migration
    assert page.next_cursor == FIXTURE["empty_page"]["next_cursor"]


def assert_last(page):
    assert page.next_cursor is None and not page.index_migration
    assert page.count == 1 and page.examined == 1
    assert page.events[0].fingerprint == "event:a"


def test_sync_event_empty_page_continues():
    mock, seen = transport()
    with ActeonClient("http://localhost", api_key="test-key") as client:
        client._client.close()
        client._client = httpx.Client(transport=mock)
        first = client.list_events(EventQuery(status="open", limit=7))
        assert_first(first)
        last = client.list_events(EventQuery(status="open", limit=7, cursor=first.next_cursor))
        assert_last(last)
    assert len(seen) == 2


@pytest.mark.asyncio
async def test_async_event_empty_page_continues():
    mock, seen = transport()
    async with AsyncActeonClient("http://localhost", api_key="test-key") as client:
        await client._client.aclose()
        client._client = httpx.AsyncClient(transport=mock)
        first = await client.list_events(EventQuery(status="open", limit=7))
        assert_first(first)
        last = await client.list_events(
            EventQuery(status="open", limit=7, cursor=first.next_cursor)
        )
        assert_last(last)
    assert len(seen) == 2
