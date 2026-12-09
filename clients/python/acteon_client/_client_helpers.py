"""Shared internal helpers for sync and async Acteon HTTP clients."""

import json
from typing import NoReturn
from urllib.parse import quote

import httpx

from .errors import ApiError, HttpError
from .models import PermitReference


def _raise_dispatch_error(response: httpx.Response) -> NoReturn:
    try:
        data = response.json()
    except ValueError:
        data = None
    if (
        isinstance(data, dict)
        and isinstance(data.get("code"), str)
        and isinstance(data.get("message"), str)
    ):
        raise ApiError(
            code=data["code"], message=data["message"], retryable=data.get("retryable", False)
        )
    raise HttpError(response.status_code, response.text)


def _permit_headers(permits: list[PermitReference] | None) -> dict[str, str] | None:
    if permits is None:
        return None
    return {"x-acteon-execution-permits": json.dumps([p.to_dict() for p in permits])}


def _dlq_path(entry_id: str) -> str:
    if entry_id in ("", ".", ".."):
        raise ValueError("invalid dead-letter ID")
    return "/v1/dlq/entries/" + quote(entry_id, safe="")
