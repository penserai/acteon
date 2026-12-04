"""Typed retained dead-letter observations and explicit recovery requests."""

from __future__ import annotations

from dataclasses import dataclass, fields
from typing import Any, Literal

from .models import DlqEntry

DlqStatus = Literal["available", "claimed", "replaying", "replayed", "acknowledged", "discarded"]


@dataclass
class DlqRecord(DlqEntry):
    id: str
    status: DlqStatus
    failed_provider: str | None = None
    claim_owner: str | None = None
    attempt_id: str | None = None
    claim_expires_at: int | None = None
    replay_started_at: int | None = None
    completed_at: int | None = None
    resolved_by: str | None = None
    resolution: str | None = None
    payload_unavailable: bool = False
    receipt_unavailable: bool = False
    # The original server action, including ownership and signature, in wire format.
    action: dict[str, Any] | None = None
    # A recorded response does not imply provider success.
    replay_outcome: dict[str, Any] | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> DlqRecord:
        return cls(**{field.name: data[field.name] for field in fields(cls) if field.name in data})


@dataclass
class DlqPageResponse:
    entries: list[DlqRecord]
    next_cursor: str | None
    examined: int

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> DlqPageResponse:
        return cls(
            [DlqRecord.from_dict(row) for row in data["entries"]],
            data.get("next_cursor"),
            data["examined"],
        )


@dataclass
class DlqClaimResponse:
    entry: DlqRecord
    claim_token: str
    expires_at: int

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> DlqClaimResponse:
        return cls(DlqRecord.from_dict(data["entry"]), data["claim_token"], data["expires_at"])
