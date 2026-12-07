"""Data models for the Acteon client."""

from dataclasses import dataclass
from typing import Any

from .core import Action

# =============================================================================
# Event Types (State Machine Lifecycle)
# =============================================================================


@dataclass
class EventQuery:
    """Query parameters for listing events."""

    status: str | None = None
    limit: int | None = None
    cursor: str | None = None

    def to_params(self) -> dict[str, Any]:
        """Convert to query parameters."""
        params: dict[str, Any] = {}
        if self.status:
            params["status"] = self.status
        if self.limit is not None:
            params["limit"] = self.limit
        if self.cursor is not None:
            params["cursor"] = self.cursor
        return params


@dataclass
class EventState:
    """Current state of an event."""

    fingerprint: str
    state: str
    action_type: str | None = None
    updated_at: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "EventState":
        return cls(
            fingerprint=data["fingerprint"],
            state=data["state"],
            action_type=data.get("action_type"),
            updated_at=data.get("updated_at"),
        )


@dataclass
class EventListResponse:
    """Response from listing events."""

    events: list[EventState]
    count: int
    next_cursor: str | None = None
    examined: int = 0
    index_migration: bool = False

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "EventListResponse":
        return cls(
            events=[EventState.from_dict(e) for e in data["events"]],
            count=data["count"],
            next_cursor=data.get("next_cursor"),
            examined=data.get("examined", 0),
            index_migration=data.get("index_migration", False),
        )


@dataclass
class TransitionResponse:
    """Response from transitioning an event."""

    fingerprint: str
    previous_state: str
    new_state: str
    notify: bool

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "TransitionResponse":
        return cls(
            fingerprint=data["fingerprint"],
            previous_state=data["previous_state"],
            new_state=data["new_state"],
            notify=data["notify"],
        )


# =============================================================================
# Group Types (Event Batching)
# =============================================================================


@dataclass
class GroupSummary:
    """Summary of an event group."""

    group_id: str
    group_key: str
    event_count: int
    state: str
    notify_at: str | None = None
    created_at: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "GroupSummary":
        return cls(
            group_id=data["group_id"],
            group_key=data["group_key"],
            event_count=data["event_count"],
            state=data["state"],
            notify_at=data.get("notify_at"),
            created_at=data.get("created_at"),
        )


@dataclass
class GroupListResponse:
    """Response from listing groups."""

    groups: list[GroupSummary]
    total: int

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "GroupListResponse":
        return cls(
            groups=[GroupSummary.from_dict(g) for g in data["groups"]],
            total=data["total"],
        )


@dataclass
class GroupDetail:
    """Detailed information about a group."""

    group: GroupSummary
    events: list[str]
    labels: dict[str, str]

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "GroupDetail":
        return cls(
            group=GroupSummary.from_dict(data["group"]),
            events=data.get("events", []),
            labels=data.get("labels", {}),
        )


@dataclass
class FlushGroupResponse:
    """Response from flushing a group."""

    group_id: str
    event_count: int
    notified: bool

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "FlushGroupResponse":
        return cls(
            group_id=data["group_id"],
            event_count=data["event_count"],
            notified=data["notified"],
        )


# =============================================================================
# Approval Types (Human-in-the-Loop)
# =============================================================================


@dataclass
class ApprovalActionResponse:
    """Response from approving or rejecting an action."""

    id: str
    status: str
    outcome: dict[str, Any] | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ApprovalActionResponse":
        return cls(
            id=data["id"],
            status=data["status"],
            outcome=data.get("outcome"),
        )


@dataclass
class ApprovalStatus:
    """Public-facing approval status (no payload exposed)."""

    token: str
    status: str
    rule: str
    created_at: str
    expires_at: str
    decided_at: str | None = None
    message: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ApprovalStatus":
        return cls(
            token=data["token"],
            status=data["status"],
            rule=data["rule"],
            created_at=data["created_at"],
            expires_at=data["expires_at"],
            decided_at=data.get("decided_at"),
            message=data.get("message"),
        )


@dataclass
class ApprovalListResponse:
    """Response from listing pending approvals."""

    approvals: list[ApprovalStatus]
    count: int

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ApprovalListResponse":
        return cls(
            approvals=[ApprovalStatus.from_dict(a) for a in data["approvals"]],
            count=data["count"],
        )


# =============================================================================
# Webhook Helpers
# =============================================================================


@dataclass
class WebhookPayload:
    """Payload for webhook actions.

    Use this to build the payload for an Action targeted at the webhook provider.

    Attributes:
        url: Target URL for the webhook request.
        method: HTTP method (default: "POST").
        headers: Additional HTTP headers to include.
        body: The JSON body to send to the webhook endpoint.
    """

    url: str
    body: dict[str, Any]
    method: str = "POST"
    headers: dict[str, str] | None = None

    def to_dict(self) -> dict[str, Any]:
        """Convert to payload dictionary for an Action."""
        result: dict[str, Any] = {
            "url": self.url,
            "method": self.method,
            "body": self.body,
        }
        if self.headers:
            result["headers"] = self.headers
        return result


def create_webhook_action(
    url: str,
    body: dict[str, Any],
    *,
    action_type: str = "webhook",
    method: str = "POST",
    headers: dict[str, str] | None = None,
    dedup_key: str | None = None,
    metadata: dict[str, str] | None = None,
) -> Action:
    """Create an Action targeting the webhook provider.

    This is a convenience function that constructs a properly formatted Action
    for the webhook provider, wrapping the URL, method, headers, and body into
    the payload.

    Args:
        url: Target URL for the webhook request.
        body: The JSON body to send to the webhook endpoint.
        action_type: Action type (default: "webhook").
        method: HTTP method (default: "POST").
        headers: Additional HTTP headers to include.
        dedup_key: Optional deduplication key.
        metadata: Optional key-value metadata.

    Returns:
        An Action configured for the webhook provider.

    Example::

        action = create_webhook_action(
            url="https://hooks.example.com/alert",
            body={"message": "Server is down", "severity": "critical"},
            headers={"X-Custom-Header": "value"},
        )
    """
    webhook = WebhookPayload(url=url, body=body, method=method, headers=headers)
    return Action(
        provider="webhook",
        action_type=action_type,
        payload=webhook.to_dict(),
        dedup_key=dedup_key,
        metadata=metadata,
    )


@dataclass
class ReplayResult:
    """Result of replaying a single action."""

    original_action_id: str
    new_action_id: str
    success: bool
    error: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ReplayResult":
        return cls(
            original_action_id=data["original_action_id"],
            new_action_id=data["new_action_id"],
            success=data["success"],
            error=data.get("error"),
        )


@dataclass
class ReplaySummary:
    """Summary of a bulk replay operation."""

    replayed: int
    failed: int
    skipped: int
    results: list[ReplayResult]

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ReplaySummary":
        return cls(
            replayed=data["replayed"],
            failed=data["failed"],
            skipped=data["skipped"],
            results=[ReplayResult.from_dict(r) for r in data["results"]],
        )


@dataclass
class ReplayQuery:
    """Query parameters for bulk audit replay."""

    provider: str | None = None
    action_type: str | None = None
    outcome: str | None = None
    verdict: str | None = None
    matched_rule: str | None = None
    from_time: str | None = None
    to_time: str | None = None
    limit: int | None = None

    def to_params(self) -> dict[str, Any]:
        params: dict[str, Any] = {}

        if self.provider is not None:
            params["provider"] = self.provider
        if self.action_type is not None:
            params["action_type"] = self.action_type
        if self.outcome is not None:
            params["outcome"] = self.outcome
        if self.verdict is not None:
            params["verdict"] = self.verdict
        if self.matched_rule is not None:
            params["matched_rule"] = self.matched_rule
        if self.from_time is not None:
            params["from"] = self.from_time
        if self.to_time is not None:
            params["to"] = self.to_time
        if self.limit is not None:
            params["limit"] = self.limit
        return params


# =============================================================================
# Recurring Action Types
# =============================================================================


@dataclass
class CreateRecurringAction:
    """Request to create a recurring action."""

    provider: str
    action_type: str
    payload: dict[str, Any]
    cron_expression: str
    name: str | None = None
    metadata: dict[str, str] | None = None
    timezone: str | None = None
    end_date: str | None = None
    max_executions: int | None = None
    description: str | None = None
    dedup_key: str | None = None
    labels: dict[str, str] | None = None

    def to_dict(self) -> dict[str, Any]:
        """Convert to dictionary for JSON serialization."""
        result: dict[str, Any] = {
            "provider": self.provider,
            "action_type": self.action_type,
            "payload": self.payload,
            "cron_expression": self.cron_expression,
        }
        if self.name is not None:
            result["name"] = self.name
        if self.metadata is not None:
            result["metadata"] = self.metadata
        if self.timezone is not None:
            result["timezone"] = self.timezone
        if self.end_date is not None:
            result["end_date"] = self.end_date
        if self.max_executions is not None:
            result["max_executions"] = self.max_executions
        if self.description is not None:
            result["description"] = self.description
        if self.dedup_key is not None:
            result["dedup_key"] = self.dedup_key
        if self.labels is not None:
            result["labels"] = self.labels
        return result


@dataclass
class CreateRecurringResponse:
    """Response from creating a recurring action."""

    id: str
    status: str
    name: str | None = None
    next_execution_at: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "CreateRecurringResponse":
        return cls(
            id=data["id"],
            status=data["status"],
            name=data.get("name"),
            next_execution_at=data.get("next_execution_at"),
        )


@dataclass
class RecurringFilter:
    """Query parameters for listing recurring actions."""

    status: str | None = None
    limit: int | None = None
    offset: int | None = None

    def to_params(self) -> dict[str, Any]:
        params: dict[str, Any] = {}

        if self.status is not None:
            params["status"] = self.status
        if self.limit is not None:
            params["limit"] = self.limit
        if self.offset is not None:
            params["offset"] = self.offset
        return params


@dataclass
class RecurringSummary:
    """Summary of a recurring action in list responses."""

    id: str
    namespace: str
    tenant: str
    cron_expr: str
    timezone: str
    enabled: bool
    provider: str
    action_type: str
    execution_count: int
    created_at: str
    next_execution_at: str | None = None
    description: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "RecurringSummary":
        return cls(
            id=data["id"],
            namespace=data["namespace"],
            tenant=data["tenant"],
            cron_expr=data["cron_expr"],
            timezone=data["timezone"],
            enabled=data["enabled"],
            provider=data["provider"],
            action_type=data["action_type"],
            execution_count=data["execution_count"],
            created_at=data["created_at"],
            next_execution_at=data.get("next_execution_at"),
            description=data.get("description"),
        )


@dataclass
class ListRecurringResponse:
    """Response from listing recurring actions."""

    recurring_actions: list[RecurringSummary]
    count: int

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ListRecurringResponse":
        return cls(
            recurring_actions=[RecurringSummary.from_dict(r) for r in data["recurring_actions"]],
            count=data["count"],
        )


@dataclass
class RecurringDetail:
    """Detailed information about a recurring action."""

    id: str
    namespace: str
    tenant: str
    cron_expr: str
    timezone: str
    enabled: bool
    provider: str
    action_type: str
    payload: dict[str, Any]
    metadata: dict[str, str]
    execution_count: int
    created_at: str
    updated_at: str
    labels: dict[str, str]
    next_execution_at: str | None = None
    last_executed_at: str | None = None
    ends_at: str | None = None
    description: str | None = None
    dedup_key: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "RecurringDetail":
        return cls(
            id=data["id"],
            namespace=data["namespace"],
            tenant=data["tenant"],
            cron_expr=data["cron_expr"],
            timezone=data["timezone"],
            enabled=data["enabled"],
            provider=data["provider"],
            action_type=data["action_type"],
            payload=data.get("payload", {}),
            metadata=data.get("metadata", {}),
            execution_count=data["execution_count"],
            created_at=data["created_at"],
            updated_at=data["updated_at"],
            labels=data.get("labels", {}),
            next_execution_at=data.get("next_execution_at"),
            last_executed_at=data.get("last_executed_at"),
            ends_at=data.get("ends_at"),
            description=data.get("description"),
            dedup_key=data.get("dedup_key"),
        )


@dataclass
class UpdateRecurringAction:
    """Request to update a recurring action."""

    name: str | None = None
    payload: dict[str, Any] | None = None
    metadata: dict[str, str] | None = None
    cron_expression: str | None = None
    timezone: str | None = None
    end_date: str | None = None
    max_executions: int | None = None
    description: str | None = None
    dedup_key: str | None = None
    labels: dict[str, str] | None = None

    def to_dict(self) -> dict[str, Any]:
        """Convert to dictionary for JSON serialization."""
        result: dict[str, Any] = {}
        if self.name is not None:
            result["name"] = self.name
        if self.payload is not None:
            result["payload"] = self.payload
        if self.metadata is not None:
            result["metadata"] = self.metadata
        if self.cron_expression is not None:
            result["cron_expression"] = self.cron_expression
        if self.timezone is not None:
            result["timezone"] = self.timezone
        if self.end_date is not None:
            result["end_date"] = self.end_date
        if self.max_executions is not None:
            result["max_executions"] = self.max_executions
        if self.description is not None:
            result["description"] = self.description
        if self.dedup_key is not None:
            result["dedup_key"] = self.dedup_key
        if self.labels is not None:
            result["labels"] = self.labels
        return result
