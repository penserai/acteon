"""Data models for the Acteon client."""

import json
from collections.abc import Iterator
from dataclasses import dataclass, field
from typing import Any, Optional

# =============================================================================
# Chain Types
# =============================================================================


@dataclass
class ChainSummary:
    """Summary of a chain execution.

    Attributes:
        chain_id: Unique chain execution ID.
        chain_name: Name of the chain configuration.
        status: Current status (running, completed, failed, cancelled, timed_out).
        current_step: Current step index (0-based).
        total_steps: Total number of steps.
        started_at: When the chain started.
        updated_at: When the chain was last updated.
        parent_chain_id: Parent chain ID if this is a sub-chain.
    """

    chain_id: str
    chain_name: str
    status: str
    current_step: int
    total_steps: int
    started_at: str
    updated_at: str
    parent_chain_id: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ChainSummary":
        return cls(
            chain_id=data["chain_id"],
            chain_name=data["chain_name"],
            status=data["status"],
            current_step=data["current_step"],
            total_steps=data["total_steps"],
            started_at=data["started_at"],
            updated_at=data["updated_at"],
            parent_chain_id=data.get("parent_chain_id"),
        )


@dataclass
class ListChainsResponse:
    """Response from listing chain executions."""

    chains: list[ChainSummary]

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ListChainsResponse":
        return cls(
            chains=[ChainSummary.from_dict(c) for c in data["chains"]],
        )


@dataclass
class ChainStepStatus:
    """Detailed status of a single chain step.

    Attributes:
        name: Step name.
        provider: Provider used for this step.
        status: Step status (pending, running, completed, failed, skipped,
            waiting_sub_chain, waiting_parallel). Parallel sub-steps may also
            report "cancelled".
        response_body: Response body from the provider (if completed).
        error: Error message (if failed).
        completed_at: When this step completed.
        sub_chain: Name of the sub-chain this step triggers, if any.
        child_chain_id: ID of the child chain instance spawned by this step, if any.
    """

    name: str
    provider: str
    status: str
    response_body: Any | None = None
    error: str | None = None
    completed_at: str | None = None
    sub_chain: str | None = None
    child_chain_id: str | None = None
    parallel_sub_steps: list["ChainStepStatus"] | None = None
    attempt: int | None = None
    max_retries: int | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ChainStepStatus":
        raw_subs = data.get("parallel_sub_steps")
        return cls(
            name=data["name"],
            provider=data["provider"],
            status=data["status"],
            response_body=data.get("response_body"),
            error=data.get("error"),
            completed_at=data.get("completed_at"),
            sub_chain=data.get("sub_chain"),
            child_chain_id=data.get("child_chain_id"),
            parallel_sub_steps=(
                [ChainStepStatus.from_dict(s) for s in raw_subs] if raw_subs is not None else None
            ),
            attempt=data.get("attempt"),
            max_retries=data.get("max_retries"),
        )


@dataclass
class ChainDetailResponse:
    """Full detail response for a chain execution.

    Attributes:
        chain_id: Unique chain execution ID.
        chain_name: Name of the chain configuration.
        status: Current status.
        current_step: Current step index (0-based).
        total_steps: Total number of steps.
        steps: Per-step status details.
        started_at: When the chain started.
        updated_at: When the chain was last updated.
        expires_at: When the chain will time out.
        cancel_reason: Reason for cancellation (if cancelled).
        cancelled_by: Who cancelled the chain (if cancelled).
        execution_path: Ordered list of step names that were executed.
        parent_chain_id: Parent chain ID if this is a sub-chain.
        child_chain_ids: IDs of child chains spawned by sub-chain steps.
    """

    chain_id: str
    chain_name: str
    status: str
    current_step: int
    total_steps: int
    steps: list[ChainStepStatus]
    started_at: str
    updated_at: str
    wait_state: dict[str, Any] | None = None
    expires_at: str | None = None
    cancel_reason: str | None = None
    cancelled_by: str | None = None
    execution_path: list[str] = field(default_factory=list)
    parent_chain_id: str | None = None
    child_chain_ids: list[str] = field(default_factory=list)

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ChainDetailResponse":
        return cls(
            wait_state=data.get("wait_state"),
            chain_id=data["chain_id"],
            chain_name=data["chain_name"],
            status=data["status"],
            current_step=data["current_step"],
            total_steps=data["total_steps"],
            steps=[ChainStepStatus.from_dict(s) for s in data.get("steps", [])],
            started_at=data["started_at"],
            updated_at=data["updated_at"],
            expires_at=data.get("expires_at"),
            cancel_reason=data.get("cancel_reason"),
            cancelled_by=data.get("cancelled_by"),
            execution_path=data.get("execution_path", []),
            parent_chain_id=data.get("parent_chain_id"),
            child_chain_ids=data.get("child_chain_ids", []),
        )


# =============================================================================
# DAG Types (Chain Visualization)
# =============================================================================


@dataclass
class DagNode:
    """A node in the chain DAG.

    Attributes:
        name: Node name (step name or sub-chain name).
        node_type: Node type ("step" or "sub_chain").
        provider: Provider for this step, if applicable.
        action_type: Action type for this step, if applicable.
        sub_chain_name: Name of the sub-chain, if this is a sub-chain node.
        status: Current status of this node (for instance DAGs).
        child_chain_id: ID of the child chain instance (for instance DAGs).
        children: Nested DAG for sub-chain expansion.
    """

    name: str
    node_type: str
    provider: str | None = None
    action_type: str | None = None
    sub_chain_name: str | None = None
    status: str | None = None
    child_chain_id: str | None = None
    children: Optional["DagResponse"] = None
    parallel_children: list["DagNode"] | None = None
    parallel_join: str | None = None
    attempt: int | None = None
    max_retries: int | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "DagNode":
        children_data = data.get("children")
        raw_parallel = data.get("parallel_children")
        return cls(
            name=data["name"],
            node_type=data["node_type"],
            provider=data.get("provider"),
            action_type=data.get("action_type"),
            sub_chain_name=data.get("sub_chain_name"),
            status=data.get("status"),
            child_chain_id=data.get("child_chain_id"),
            children=(DagResponse.from_dict(children_data) if children_data is not None else None),
            parallel_children=(
                [DagNode.from_dict(n) for n in raw_parallel] if raw_parallel is not None else None
            ),
            parallel_join=data.get("parallel_join"),
            attempt=data.get("attempt"),
            max_retries=data.get("max_retries"),
        )


@dataclass
class DagEdge:
    """An edge in the chain DAG.

    Attributes:
        source: Source node name.
        target: Target node name.
        label: Edge label (e.g., branch condition).
        on_execution_path: Whether this edge is on the execution path.
    """

    source: str
    target: str
    label: str | None = None
    on_execution_path: bool = False

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "DagEdge":
        return cls(
            source=data["source"],
            target=data["target"],
            label=data.get("label"),
            on_execution_path=data.get("on_execution_path", False),
        )


@dataclass
class DagResponse:
    """DAG representation of a chain (config or instance).

    Attributes:
        chain_name: Chain configuration name.
        chain_id: Chain instance ID (only for instance DAGs).
        status: Chain status (only for instance DAGs).
        nodes: Nodes in the DAG.
        edges: Edges connecting the nodes.
        execution_path: Ordered list of step names on the execution path.
    """

    chain_name: str
    nodes: list[DagNode]
    edges: list[DagEdge]
    chain_id: str | None = None
    status: str | None = None
    execution_path: list[str] = field(default_factory=list)

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "DagResponse":
        return cls(
            chain_name=data["chain_name"],
            chain_id=data.get("chain_id"),
            status=data.get("status"),
            nodes=[DagNode.from_dict(n) for n in data.get("nodes", [])],
            edges=[DagEdge.from_dict(e) for e in data.get("edges", [])],
            execution_path=data.get("execution_path", []),
        )


# =============================================================================
# Chain History Types (Retry Attempts)
# =============================================================================


@dataclass
class StepAttemptResponse:
    """A single execution attempt for a chain step.

    Attributes:
        attempt: Attempt number (1-based).
        started_at: When this attempt started.
        completed_at: When this attempt completed (if finished).
        success: Whether this attempt succeeded.
        duration_ms: Duration in milliseconds.
        error: Error message (if failed).
    """

    attempt: int
    started_at: str
    success: bool
    duration_ms: int
    completed_at: str | None = None
    error: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "StepAttemptResponse":
        return cls(
            attempt=data["attempt"],
            started_at=data["started_at"],
            completed_at=data.get("completed_at"),
            success=data["success"],
            duration_ms=data["duration_ms"],
            error=data.get("error"),
        )


@dataclass
class StepHistoryEntry:
    """Retry history for a single chain step.

    Attributes:
        name: Step name.
        step_index: Step index (0-based).
        current_attempt: Current attempt number.
        max_retries: Maximum number of retries configured.
        attempts: List of execution attempts.
    """

    name: str
    step_index: int
    current_attempt: int
    max_retries: int
    attempts: list[StepAttemptResponse]

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "StepHistoryEntry":
        return cls(
            name=data["name"],
            step_index=data["step_index"],
            current_attempt=data["current_attempt"],
            max_retries=data["max_retries"],
            attempts=[StepAttemptResponse.from_dict(a) for a in data.get("attempts", [])],
        )


@dataclass
class ChainHistoryResponse:
    """Retry history for a chain execution.

    Attributes:
        chain_id: Unique chain execution ID.
        chain_name: Name of the chain configuration.
        status: Current chain status.
        steps: Per-step retry history.
    """

    chain_id: str
    chain_name: str
    status: str
    steps: list[StepHistoryEntry]

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ChainHistoryResponse":
        return cls(
            chain_id=data["chain_id"],
            chain_name=data["chain_name"],
            status=data["status"],
            steps=[StepHistoryEntry.from_dict(s) for s in data.get("steps", [])],
        )


# =============================================================================
# DLQ Types (Dead-Letter Queue)
# =============================================================================


@dataclass
class DlqStatsResponse:
    """Response from the DLQ stats endpoint.

    Attributes:
        enabled: Whether the DLQ is enabled.
        count: Number of entries in the DLQ.
    """

    enabled: bool
    count: int
    recoverable: bool = False
    count_is_exact: bool = True

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "DlqStatsResponse":
        return cls(
            enabled=data["enabled"],
            count=data["count"],
            recoverable=data.get("recoverable", False),
            count_is_exact=data.get("count_is_exact", True),
        )


@dataclass
class DlqEntry:
    """A single dead-letter queue entry.

    Attributes:
        action_id: The failed action's unique identifier.
        namespace: Namespace the action belongs to.
        tenant: Tenant that owns the action.
        provider: Target provider for the action.
        action_type: Action type discriminator.
        error: Human-readable description of the final error.
        attempts: Number of execution attempts made.
        timestamp: Unix timestamp (seconds) when the entry was created.
    """

    action_id: str
    namespace: str
    tenant: str
    provider: str
    action_type: str
    error: str
    attempts: int
    timestamp: int

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "DlqEntry":
        return cls(
            action_id=data["action_id"],
            namespace=data["namespace"],
            tenant=data["tenant"],
            provider=data["provider"],
            action_type=data["action_type"],
            error=data["error"],
            attempts=data["attempts"],
            timestamp=data["timestamp"],
        )


@dataclass
class DlqDrainResponse:
    """Response from the DLQ drain endpoint.

    Attributes:
        entries: Entries drained from the DLQ.
        count: Number of entries drained.
    """

    entries: list[DlqEntry]
    count: int

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "DlqDrainResponse":
        return cls(
            entries=[DlqEntry.from_dict(e) for e in data["entries"]],
            count=data["count"],
        )


# =============================================================================
# SSE Event Types
# =============================================================================


@dataclass
class SseEvent:
    """A parsed Server-Sent Event.

    Attributes:
        event: The event type (e.g., "action_dispatched", "chain_completed").
        id: The event ID (if present).
        data: The parsed JSON data payload.
    """

    event: str | None = None
    id: str | None = None
    data: Any | None = None


def _parse_sse_stream(lines: Iterator[str]) -> Iterator[SseEvent]:
    """Parse a text/event-stream into SseEvent objects.

    This is a simple line-by-line SSE parser that yields events as they
    arrive. It handles the ``event:``, ``id:``, and ``data:`` fields.
    Blank lines delimit events. Comment lines (starting with ``:``) are
    ignored.

    Args:
        lines: An iterator of lines from the SSE stream (without trailing newlines).

    Yields:
        Parsed SseEvent objects.
    """
    event_type: str | None = None
    event_id: str | None = None
    data_parts: list[str] = []

    for line in lines:
        if line.startswith(":"):
            # Comment line, skip.
            continue
        if line == "":
            # Blank line: dispatch event if we have data.
            if data_parts:
                raw_data = "\n".join(data_parts)
                try:
                    parsed = json.loads(raw_data)
                except (json.JSONDecodeError, ValueError):
                    parsed = raw_data
                yield SseEvent(event=event_type, id=event_id, data=parsed)
            # Reset for next event.
            event_type = None
            event_id = None
            data_parts = []
            continue
        if line.startswith("event:"):
            event_type = line[len("event:") :].strip()
        elif line.startswith("id:"):
            event_id = line[len("id:") :].strip()
        elif line.startswith("data:"):
            data_parts.append(line[len("data:") :].strip())
        # Other fields are ignored per the SSE spec.


# =============================================================================
# Provider Health Types
# =============================================================================


@dataclass
class ProviderHealthStatus:
    """Health and metrics for a single provider.

    Attributes:
        provider: Provider name.
        healthy: Whether the provider's health probe passed.
        health_check_error: Error message from last health check (if any).
        circuit_breaker_state: Current circuit breaker state (closed, open, half_open).
        total_requests: Total number of requests to this provider.
        successes: Number of successful requests.
        failures: Number of failed requests.
        success_rate: Success rate as percentage (0-100).
        avg_latency_ms: Average request latency in milliseconds.
        p50_latency_ms: 50th percentile latency in milliseconds.
        p95_latency_ms: 95th percentile latency in milliseconds.
        p99_latency_ms: 99th percentile latency in milliseconds.
        last_request_at: Timestamp of last request (milliseconds since epoch).
        last_error: Last error message (if any).
    """

    provider: str
    healthy: bool
    circuit_breaker_state: str | None
    total_requests: int
    successes: int
    failures: int
    success_rate: float
    avg_latency_ms: float
    p50_latency_ms: float
    p95_latency_ms: float
    p99_latency_ms: float
    health_check_error: str | None = None
    last_request_at: int | None = None
    last_error: str | None = None
    health_checked_at: int | None = None
    health_cache_ttl_ms: int | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ProviderHealthStatus":
        return cls(
            provider=data["provider"],
            healthy=data["healthy"],
            health_check_error=data.get("health_check_error"),
            health_checked_at=data.get("health_checked_at"),
            health_cache_ttl_ms=data.get("health_cache_ttl_ms"),
            circuit_breaker_state=data.get("circuit_breaker_state"),
            total_requests=data["total_requests"],
            successes=data["successes"],
            failures=data["failures"],
            success_rate=data["success_rate"],
            avg_latency_ms=data["avg_latency_ms"],
            p50_latency_ms=data["p50_latency_ms"],
            p95_latency_ms=data["p95_latency_ms"],
            p99_latency_ms=data["p99_latency_ms"],
            last_request_at=data.get("last_request_at"),
            last_error=data.get("last_error"),
        )


@dataclass
class ListProviderHealthResponse:
    """Response from listing provider health."""

    providers: list[ProviderHealthStatus]

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ListProviderHealthResponse":
        return cls(
            providers=[ProviderHealthStatus.from_dict(p) for p in data["providers"]],
        )


# =============================================================================
# Analytics Types
# =============================================================================


@dataclass
class AnalyticsQuery:
    """Query parameters for the analytics endpoint.

    Attributes:
        metric: The metric to query (required). One of "volume",
            "outcome_breakdown", "top_action_types", "latency", "error_rate".
        namespace: Optional namespace filter.
        tenant: Optional tenant filter.
        provider: Optional provider filter.
        action_type: Optional action type filter.
        outcome: Optional outcome filter.
        interval: Time bucket interval (default "daily"). One of "hourly",
            "daily", "weekly", "monthly".
        from_time: Optional start of time range (RFC 3339 datetime string).
        to_time: Optional end of time range (RFC 3339 datetime string).
        group_by: Optional grouping dimension (e.g., "provider", "action_type",
            "outcome").
        top_n: Optional limit for top-N queries.
    """

    metric: str

    provider: str | None = None
    action_type: str | None = None
    outcome: str | None = None
    interval: str | None = None
    from_time: str | None = None
    to_time: str | None = None
    group_by: str | None = None
    top_n: int | None = None

    def to_params(self) -> dict[str, str]:
        """Convert to query parameter dictionary."""
        params: dict[str, str] = {"metric": self.metric}

        if self.provider is not None:
            params["provider"] = self.provider
        if self.action_type is not None:
            params["action_type"] = self.action_type
        if self.outcome is not None:
            params["outcome"] = self.outcome
        if self.interval is not None:
            params["interval"] = self.interval
        if self.from_time is not None:
            params["from"] = self.from_time
        if self.to_time is not None:
            params["to"] = self.to_time
        if self.group_by is not None:
            params["group_by"] = self.group_by
        if self.top_n is not None:
            params["top_n"] = str(self.top_n)
        return params


@dataclass
class AnalyticsBucket:
    """A single time bucket in an analytics response.

    Attributes:
        timestamp: ISO 8601 timestamp for the bucket start.
        count: Number of actions in this bucket.
        group: Optional group label when group_by is used.
        avg_duration_ms: Average action duration in milliseconds.
        p50_duration_ms: 50th percentile duration in milliseconds.
        p95_duration_ms: 95th percentile duration in milliseconds.
        p99_duration_ms: 99th percentile duration in milliseconds.
        error_rate: Fraction of actions that failed (0.0 to 1.0).
    """

    timestamp: str
    count: int
    group: str | None = None
    avg_duration_ms: float | None = None
    p50_duration_ms: float | None = None
    p95_duration_ms: float | None = None
    p99_duration_ms: float | None = None
    error_rate: float | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "AnalyticsBucket":
        return cls(
            timestamp=data["timestamp"],
            count=data["count"],
            group=data.get("group"),
            avg_duration_ms=data.get("avg_duration_ms"),
            p50_duration_ms=data.get("p50_duration_ms"),
            p95_duration_ms=data.get("p95_duration_ms"),
            p99_duration_ms=data.get("p99_duration_ms"),
            error_rate=data.get("error_rate"),
        )


@dataclass
class AnalyticsTopEntry:
    """A single entry in a top-N analytics result.

    Attributes:
        label: The label for this entry (e.g., action type name).
        count: Number of occurrences.
        percentage: Percentage of total.
    """

    label: str
    count: int
    percentage: float

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "AnalyticsTopEntry":
        return cls(
            label=data["label"],
            count=data["count"],
            percentage=data["percentage"],
        )


@dataclass
class AnalyticsResponse:
    """Response from the analytics endpoint.

    Attributes:
        metric: The metric that was queried.
        interval: The time interval used for bucketing.
        from_time: Start of the queried time range.
        to_time: End of the queried time range.
        buckets: List of time-series data buckets.
        top_entries: List of top-N entries (for top_action_types metric).
        total_count: Total count across all buckets.
    """

    metric: str
    interval: str
    from_time: str
    to_time: str
    total_count: int
    buckets: list["AnalyticsBucket"] = field(default_factory=list)
    top_entries: list["AnalyticsTopEntry"] = field(default_factory=list)

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "AnalyticsResponse":
        return cls(
            metric=data["metric"],
            interval=data["interval"],
            from_time=data["from"],
            to_time=data["to"],
            total_count=data["total_count"],
            buckets=[AnalyticsBucket.from_dict(b) for b in data.get("buckets", [])],
            top_entries=[AnalyticsTopEntry.from_dict(e) for e in data.get("top_entries", [])],
        )


# =============================================================================
# Provider Payload Helpers
# =============================================================================


def twilio_sms_payload(
    to: str,
    body: str,
    *,
    from_number: str | None = None,
    media_url: str | None = None,
) -> dict[str, Any]:
    """Build a payload for the Twilio SMS provider.

    Args:
        to: Destination phone number (E.164 format).
        body: Message body text.
        from_number: Override the default sender phone number.
        media_url: URL of media to attach (MMS).

    Returns:
        Payload dictionary suitable for an Action targeting the Twilio provider.
    """
    payload: dict[str, Any] = {"to": to, "body": body}
    if from_number is not None:
        payload["from"] = from_number
    if media_url is not None:
        payload["media_url"] = media_url
    return payload


def teams_message_payload(
    text: str,
    *,
    title: str | None = None,
    theme_color: str | None = None,
    summary: str | None = None,
) -> dict[str, Any]:
    """Build a payload for the Microsoft Teams provider (MessageCard).

    Args:
        text: Message body text (supports basic markdown).
        title: Card title.
        theme_color: Hex color string (e.g., "FF0000").
        summary: Summary text for notifications.

    Returns:
        Payload dictionary suitable for an Action targeting the Teams provider.
    """
    payload: dict[str, Any] = {"text": text}
    if title is not None:
        payload["title"] = title
    if theme_color is not None:
        payload["theme_color"] = theme_color
    if summary is not None:
        payload["summary"] = summary
    return payload


def teams_adaptive_card_payload(card: dict[str, Any]) -> dict[str, Any]:
    """Build a payload for the Microsoft Teams provider (Adaptive Card).

    Args:
        card: The Adaptive Card JSON object.

    Returns:
        Payload dictionary suitable for an Action targeting the Teams provider.
    """
    return {"adaptive_card": card}


# =============================================================================
# WASM Plugin Types
# =============================================================================


@dataclass
class WasmPluginConfig:
    """Configuration for a WASM plugin.

    Attributes:
        memory_limit_bytes: Maximum memory in bytes the plugin can use.
        timeout_ms: Maximum execution time in milliseconds.
        allowed_host_functions: List of host functions the plugin may call.
    """

    memory_limit_bytes: int | None = None
    timeout_ms: int | None = None
    allowed_host_functions: list[str] | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "WasmPluginConfig":
        return cls(
            memory_limit_bytes=data.get("memory_limit_bytes"),
            timeout_ms=data.get("timeout_ms"),
            allowed_host_functions=data.get("allowed_host_functions"),
        )

    def to_dict(self) -> dict[str, Any]:
        """Convert to dictionary for JSON serialization."""
        result: dict[str, Any] = {}
        if self.memory_limit_bytes is not None:
            result["memory_limit_bytes"] = self.memory_limit_bytes
        if self.timeout_ms is not None:
            result["timeout_ms"] = self.timeout_ms
        if self.allowed_host_functions is not None:
            result["allowed_host_functions"] = self.allowed_host_functions
        return result


@dataclass
class WasmPlugin:
    """A registered WASM plugin.

    Attributes:
        name: Plugin name (unique identifier).
        status: Plugin status (e.g., "active", "disabled").
        enabled: Whether the plugin is enabled.
        created_at: When the plugin was registered.
        updated_at: When the plugin was last updated.
        invocation_count: Number of times the plugin has been invoked.
        description: Optional human-readable description.
        config: Plugin resource configuration.
    """

    name: str
    status: str
    enabled: bool
    created_at: str
    updated_at: str
    invocation_count: int = 0
    description: str | None = None
    config: WasmPluginConfig | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "WasmPlugin":
        config_data = data.get("config")
        return cls(
            name=data["name"],
            status=data["status"],
            enabled=data.get("enabled", True),
            created_at=data["created_at"],
            updated_at=data["updated_at"],
            invocation_count=data.get("invocation_count", 0),
            description=data.get("description"),
            config=(WasmPluginConfig.from_dict(config_data) if config_data is not None else None),
        )


@dataclass
class RegisterPluginRequest:
    """Request to register a new WASM plugin.

    Attributes:
        name: Plugin name (unique identifier).
        description: Optional human-readable description.
        wasm_bytes: Base64-encoded WASM module bytes.
        wasm_path: Path to the WASM file (server-side).
        config: Plugin resource configuration.
    """

    name: str
    description: str | None = None
    wasm_bytes: str | None = None
    wasm_path: str | None = None
    config: WasmPluginConfig | None = None

    def to_dict(self) -> dict[str, Any]:
        """Convert to dictionary for JSON serialization."""
        result: dict[str, Any] = {"name": self.name}
        if self.description is not None:
            result["description"] = self.description
        if self.wasm_bytes is not None:
            result["wasm_bytes"] = self.wasm_bytes
        if self.wasm_path is not None:
            result["wasm_path"] = self.wasm_path
        if self.config is not None:
            result["config"] = self.config.to_dict()
        return result


@dataclass
class ListPluginsResponse:
    """Response from listing WASM plugins."""

    plugins: list[WasmPlugin]
    count: int

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ListPluginsResponse":
        return cls(
            plugins=[WasmPlugin.from_dict(p) for p in data["plugins"]],
            count=data["count"],
        )


@dataclass
class PluginInvocationRequest:
    """Request to test-invoke a WASM plugin.

    Attributes:
        input: JSON input to pass to the plugin.
        function: The function to invoke (default: "evaluate").
    """

    input: dict[str, Any]
    function: str | None = None

    def to_dict(self) -> dict[str, Any]:
        """Convert to dictionary for JSON serialization."""
        result: dict[str, Any] = {"input": self.input}
        if self.function is not None:
            result["function"] = self.function
        return result


@dataclass
class PluginInvocationResponse:
    """Response from test-invoking a WASM plugin.

    Attributes:
        verdict: Whether the plugin evaluation returned true or false.
        message: Optional message from the plugin.
        metadata: Optional structured metadata from the plugin.
        duration_ms: Execution time in milliseconds.
    """

    verdict: bool
    message: str | None = None
    metadata: dict[str, Any] | None = None
    duration_ms: float | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "PluginInvocationResponse":
        return cls(
            verdict=data["verdict"],
            message=data.get("message"),
            metadata=data.get("metadata"),
            duration_ms=data.get("duration_ms"),
        )


# =============================================================================
# Compliance Types (SOC2/HIPAA Audit Mode)
# =============================================================================


@dataclass
class ComplianceStatus:
    """Current compliance configuration status.

    Attributes:
        mode: The active compliance mode ("none", "soc2", or "hipaa").
        sync_audit_writes: Whether audit writes block the dispatch pipeline.
        immutable_audit: Whether audit records are immutable (deletes rejected).
        hash_chain: Whether SHA-256 hash chaining is enabled for audit records.
    """

    mode: str
    sync_audit_writes: bool
    immutable_audit: bool
    hash_chain: bool

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ComplianceStatus":
        return cls(
            mode=data["mode"],
            sync_audit_writes=data["sync_audit_writes"],
            immutable_audit=data["immutable_audit"],
            hash_chain=data["hash_chain"],
        )


@dataclass
class HashChainVerification:
    """Result of verifying the integrity of an audit hash chain.

    Attributes:
        valid: Whether the hash chain is intact (no broken links).
        records_checked: Total number of records verified.
        first_broken_at: ID of the first record where the chain broke, if any.
        first_record_id: ID of the first record in the verified range.
        last_record_id: ID of the last record in the verified range.
    """

    valid: bool
    records_checked: int
    first_broken_at: str | None = None
    first_record_id: str | None = None
    last_record_id: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "HashChainVerification":
        return cls(
            valid=data["valid"],
            records_checked=data["records_checked"],
            first_broken_at=data.get("first_broken_at"),
            first_record_id=data.get("first_record_id"),
            last_record_id=data.get("last_record_id"),
        )


@dataclass
class VerifyHashChainRequest:
    """Request body for hash chain verification.

    Attributes:
        namespace: Namespace to verify.
        tenant: Tenant to verify.
        from_time: Optional start of the time range (ISO 8601).
        to_time: Optional end of the time range (ISO 8601).
    """

    from_time: str | None = None
    to_time: str | None = None

    def to_dict(self) -> dict[str, Any]:
        body: dict[str, Any] = {}
        if self.from_time is not None:
            body["from"] = self.from_time
        if self.to_time is not None:
            body["to"] = self.to_time
        return body
