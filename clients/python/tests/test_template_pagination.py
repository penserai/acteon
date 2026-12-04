import json
from pathlib import Path

import httpx
import pytest

from acteon_client import ActeonClient, AsyncActeonClient

FIXTURE = json.loads(
    (Path(__file__).parents[2] / "contract-fixtures/template-pagination.json").read_text()
)


def transport(family):
    fixture = FIXTURE[family]
    seen = []

    def handle(request):
        assert request.method == "GET"
        assert request.url.path == "/v1/templates" + ("/profiles" if family == "profiles" else "")
        assert request.headers["authorization"] == "Bearer test-key"
        expected = {"limit": "7", "offset": "3"}
        if seen:
            expected["cursor"] = fixture["empty_page"]["next_cursor"]
        assert dict(request.url.params) == expected
        seen.append(request)
        return httpx.Response(200, json=fixture["empty_page" if len(seen) == 1 else "page"])

    return httpx.MockTransport(handle), seen


def assert_first(page, family):
    fixture = FIXTURE[family]
    assert not getattr(page, family) and page.count == 0
    assert page.examined == 3 and page.index_migration
    assert page.next_cursor == fixture["empty_page"]["next_cursor"]


def assert_last(page, family):
    assert page.next_cursor is None and not page.index_migration
    assert page.count == 1 and page.examined == 1
    assert getattr(page, family)[0].id == family + "-a"


@pytest.mark.parametrize("family", ["templates", "profiles"])
def test_sync_template_empty_page_continues(family):
    mock, seen = transport(family)
    with ActeonClient("http://localhost", api_key="test-key") as client:
        client._client.close()
        client._client = httpx.Client(transport=mock)
        first = getattr(client, "list_" + family)(limit=7, offset=3)
        assert_first(first, family)
        last = getattr(client, "list_" + family)(limit=7, offset=3, cursor=first.next_cursor)
        assert_last(last, family)
    assert len(seen) == 2


@pytest.mark.asyncio
@pytest.mark.parametrize("family", ["templates", "profiles"])
async def test_async_template_empty_page_continues(family):
    mock, seen = transport(family)
    async with AsyncActeonClient("http://localhost", api_key="test-key") as client:
        await client._client.aclose()
        client._client = httpx.AsyncClient(transport=mock)
        first = await getattr(client, "list_" + family)(limit=7, offset=3)
        assert_first(first, family)
        last = await getattr(client, "list_" + family)(limit=7, offset=3, cursor=first.next_cursor)
        assert_last(last, family)
    assert len(seen) == 2
