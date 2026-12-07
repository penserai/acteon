"""Data models for the Acteon client."""

import uuid
from dataclasses import dataclass, field
from datetime import UTC, datetime
from typing import Any


@dataclass(frozen=True)
class PermitReference:
    """Explicit issued permit reference; the server checks current authority."""

    id: str
    accepted_revision: int

    def to_dict(self) -> dict[str, Any]:
        return {"id": self.id, "accepted_revision": self.accepted_revision}


@dataclass
class Attachment:
    """An attachment with explicit metadata and base64-encoded data.

    Attributes:
        id: User-set identifier for referencing in chains.
        name: Human-readable display name.
        filename: Filename with extension.
        content_type: MIME type (e.g., "application/pdf").
        data_base64: Base64-encoded file content.
    """

    id: str
    name: str
    filename: str
    content_type: str
    data_base64: str

    def to_dict(self) -> dict[str, Any]:
        """Convert to dictionary for JSON serialization."""
        return {
            "id": self.id,
            "name": self.name,
            "filename": self.filename,
            "content_type": self.content_type,
            "data_base64": self.data_base64,
        }


@dataclass
class Action:
    """An action to be dispatched through Acteon.

    Attributes:
        provider: Target provider name (e.g., "email", "sms").
        action_type: Type of action (e.g., "send_notification").
        payload: Action-specific data.
        id: Unique action identifier (auto-generated if not provided).
        dedup_key: Optional deduplication key.
        metadata: Optional key-value metadata.
        created_at: Timestamp when the action was created.
        attachments: Optional list of attachments.
    """

    provider: str
    action_type: str
    payload: dict[str, Any]
    id: str = field(default_factory=lambda: str(uuid.uuid4()))
    dedup_key: str | None = None
    metadata: dict[str, str] | None = None
    created_at: datetime = field(default_factory=lambda: datetime.now(UTC))
    template: str | None = None
    attachments: list[Attachment] | None = None
    signature: str | None = None
    signer_id: str | None = None
    kid: str | None = None

    def to_dict(self) -> dict[str, Any]:
        """Convert to dictionary for JSON serialization."""
        timestamp = self.created_at
        if timestamp.tzinfo is None:
            timestamp = timestamp.replace(tzinfo=UTC)
        result: dict[str, Any] = {
            "id": self.id,
            "provider": self.provider,
            "action_type": self.action_type,
            "payload": self.payload,
            "created_at": timestamp.astimezone(UTC).isoformat().replace("+00:00", "Z"),
        }
        if self.dedup_key:
            result["dedup_key"] = self.dedup_key
        if self.metadata:
            result["metadata"] = self.metadata
        if self.template:
            result["template"] = self.template
        if self.attachments:
            result["attachments"] = [a.to_dict() for a in self.attachments]
        if self.signature:
            result["signature"] = self.signature
        if self.signer_id:
            result["signer_id"] = self.signer_id
        if self.kid:
            result["kid"] = self.kid
        return result


@dataclass
class ProviderResponse:
    """Response from a provider after executing an action."""

    status: str
    body: dict[str, Any]
    headers: dict[str, str] = field(default_factory=dict)


@dataclass
class ProviderWorkState:
    """Retained provider state; observing it does not authorize another send."""

    kind: str
    attempt_id: str | None = None
    not_before_ms: int | None = None


@dataclass
class ProviderWorkPending:
    """Durable pending provider work, distinct from a failed action."""

    execution_id: str
    attempts: int
    state: ProviderWorkState

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ProviderWorkPending":
        state = data["state"]
        return cls(
            data["execution_id"],
            data["attempts"],
            ProviderWorkState(
                kind=state["kind"],
                attempt_id=state.get("attempt_id"),
                not_before_ms=state.get("not_before_ms"),
            ),
        )


@dataclass
class ActionOutcome:
    """Outcome of dispatching an action.

    Attributes:
        outcome_type: One of "executed", "deduplicated", "suppressed",
                      "rerouted", "throttled", "failed", "dry_run",
                      "scheduled", or a governance outcome such as
                      "pending_approval", "chain_started", "silenced", or "muted".
        response: Provider response (for executed/rerouted).
        rule: Rule name (for suppressed).
        original_provider: Original provider (for rerouted).
        new_provider: New provider (for rerouted).
        retry_after_secs: Seconds to wait (for throttled).
        error: Error details (for failed).
        verdict_details: Dry-run details including verdict, matched_rule,
                         and would_be_provider (for dry_run).
        action_id: Scheduled action identifier (for scheduled).
        scheduled_for: RFC 3339 timestamp for scheduled execution (for scheduled).
    """

    outcome_type: str
    pending: ProviderWorkPending | None = None
    response: ProviderResponse | None = None
    rule: str | None = None
    original_provider: str | None = None
    new_provider: str | None = None
    retry_after_secs: float | None = None
    error: dict[str, Any] | None = None
    verdict_details: dict[str, Any] | None = None
    action_id: str | None = None
    scheduled_for: str | None = None
    tenant: str | None = None
    limit: int | None = None
    used: int | None = None
    overage_behavior: str | None = None

    group_id: str | None = None
    group_size: int | None = None
    notify_at: str | None = None
    fingerprint: str | None = None
    previous_state: str | None = None
    new_state: str | None = None
    notify: bool | None = None
    approval_id: str | None = None
    expires_at: str | None = None
    approve_url: str | None = None
    reject_url: str | None = None
    notification_sent: bool | None = None
    chain_id: str | None = None
    chain_name: str | None = None
    total_steps: int | None = None
    first_step: str | None = None
    provider: str | None = None
    fallback_chain: list[str] | None = None
    recurring_id: str | None = None
    cron_expr: str | None = None
    next_execution_at: str | None = None
    silence_id: str | None = None
    matched_rule: str | None = None
    interval: str | None = None
    reason: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any] | str) -> "ActionOutcome":
        """Parse from API response."""
        if isinstance(data, str):
            if data == "Deduplicated":
                return cls(outcome_type="deduplicated")
            raise ValueError(f"Unknown action outcome: {data}")
        if "ProviderPending" in data:
            return cls(
                outcome_type="provider_pending",
                pending=ProviderWorkPending.from_dict(data["ProviderPending"]),
            )
        elif "Executed" in data:
            resp_data = data["Executed"]
            return cls(
                outcome_type="executed",
                response=ProviderResponse(
                    status=resp_data.get("status", "success"),
                    body=resp_data.get("body", {}),
                    headers=resp_data.get("headers", {}),
                ),
            )
        elif "Deduplicated" in data:
            return cls(outcome_type="deduplicated")
        elif "Suppressed" in data:
            return cls(outcome_type="suppressed", rule=data["Suppressed"].get("rule"))
        elif "Rerouted" in data:
            rerouted = data["Rerouted"]
            resp_data = rerouted.get("response", {})
            return cls(
                outcome_type="rerouted",
                original_provider=rerouted.get("original_provider"),
                new_provider=rerouted.get("new_provider"),
                response=ProviderResponse(
                    status=resp_data.get("status", "success"),
                    body=resp_data.get("body", {}),
                    headers=resp_data.get("headers", {}),
                ),
            )
        elif "Throttled" in data:
            retry_after = data["Throttled"].get("retry_after", {})
            secs = retry_after.get("secs", 0) + retry_after.get("nanos", 0) / 1e9
            return cls(outcome_type="throttled", retry_after_secs=secs)
        elif "Failed" in data:
            return cls(outcome_type="failed", error=data["Failed"])
        elif "DryRun" in data:
            dry_run = data["DryRun"]
            return cls(
                outcome_type="dry_run",
                verdict_details={
                    "verdict": dry_run.get("verdict"),
                    "matched_rule": dry_run.get("matched_rule"),
                    "would_be_provider": dry_run.get("would_be_provider"),
                },
            )
        elif "Scheduled" in data:
            scheduled = data["Scheduled"]
            return cls(
                outcome_type="scheduled",
                action_id=scheduled.get("action_id"),
                scheduled_for=scheduled.get("scheduled_for"),
            )
        elif "QuotaExceeded" in data:
            quota = data["QuotaExceeded"]
            return cls(
                outcome_type="quota_exceeded",
                tenant=quota.get("tenant"),
                limit=quota.get("limit"),
                used=quota.get("used"),
                overage_behavior=quota.get("overage_behavior"),
            )
        elif "Grouped" in data:
            value = data["Grouped"]
            return cls(
                outcome_type="grouped",
                group_id=value.get("group_id"),
                group_size=value.get("group_size"),
                notify_at=value.get("notify_at"),
            )
        elif "StateChanged" in data:
            value = data["StateChanged"]
            return cls(
                outcome_type="state_changed",
                fingerprint=value.get("fingerprint"),
                previous_state=value.get("previous_state"),
                new_state=value.get("new_state"),
                notify=value.get("notify"),
            )
        elif "PendingApproval" in data:
            value = data["PendingApproval"]
            return cls(
                outcome_type="pending_approval",
                approval_id=value.get("approval_id"),
                expires_at=value.get("expires_at"),
                approve_url=value.get("approve_url"),
                reject_url=value.get("reject_url"),
                notification_sent=value.get("notification_sent"),
            )
        elif "ChainStarted" in data:
            value = data["ChainStarted"]
            return cls(
                outcome_type="chain_started",
                chain_id=value.get("chain_id"),
                chain_name=value.get("chain_name"),
                total_steps=value.get("total_steps"),
                first_step=value.get("first_step"),
            )
        elif "CircuitOpen" in data:
            value = data["CircuitOpen"]
            return cls(
                outcome_type="circuit_open",
                provider=value.get("provider"),
                fallback_chain=value.get("fallback_chain"),
            )
        elif "RecurringCreated" in data:
            value = data["RecurringCreated"]
            return cls(
                outcome_type="recurring_created",
                recurring_id=value.get("recurring_id"),
                cron_expr=value.get("cron_expr"),
                next_execution_at=value.get("next_execution_at"),
            )
        elif "Silenced" in data:
            value = data["Silenced"]
            return cls(
                outcome_type="silenced",
                silence_id=value.get("silence_id"),
                matched_rule=value.get("matched_rule"),
            )
        elif "Muted" in data:
            value = data["Muted"]
            return cls(
                outcome_type="muted",
                interval=value.get("interval"),
                reason=value.get("reason"),
                matched_rule=value.get("matched_rule"),
            )
        else:
            return cls(outcome_type="unknown")

    def is_executed(self) -> bool:
        return self.outcome_type == "executed"

    def is_deduplicated(self) -> bool:
        return self.outcome_type == "deduplicated"

    def is_suppressed(self) -> bool:
        return self.outcome_type == "suppressed"

    def is_rerouted(self) -> bool:
        return self.outcome_type == "rerouted"

    def is_throttled(self) -> bool:
        return self.outcome_type == "throttled"

    def is_failed(self) -> bool:
        return self.outcome_type == "failed"

    def is_dry_run(self) -> bool:
        return self.outcome_type == "dry_run"

    def is_scheduled(self) -> bool:
        return self.outcome_type == "scheduled"

    def is_quota_exceeded(self) -> bool:
        return self.outcome_type == "quota_exceeded"

    def is_grouped(self) -> bool:
        return self.outcome_type == "grouped"

    def is_state_changed(self) -> bool:
        return self.outcome_type == "state_changed"

    def is_pending_approval(self) -> bool:
        return self.outcome_type == "pending_approval"

    def is_chain_started(self) -> bool:
        return self.outcome_type == "chain_started"

    def is_circuit_open(self) -> bool:
        return self.outcome_type == "circuit_open"

    def is_recurring_created(self) -> bool:
        return self.outcome_type == "recurring_created"

    def is_silenced(self) -> bool:
        return self.outcome_type == "silenced"

    def is_muted(self) -> bool:
        return self.outcome_type == "muted"


@dataclass
class ErrorResponse:
    """Error response from the API."""

    code: str
    message: str
    retryable: bool = False


@dataclass
class BatchResult:
    """Result from a batch dispatch operation."""

    success: bool
    outcome: ActionOutcome | None = None
    error: ErrorResponse | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any] | str) -> "BatchResult":
        """Parse from API response."""
        if isinstance(data, dict) and "error" in data:
            err = data["error"]
            return cls(
                success=False,
                error=ErrorResponse(
                    code=err.get("code", "UNKNOWN"),
                    message=err.get("message", "Unknown error"),
                    retryable=err.get("retryable", False),
                ),
            )
        else:
            return cls(success=True, outcome=ActionOutcome.from_dict(data))


@dataclass
class RuleInfo:
    """Information about a loaded rule."""

    name: str
    priority: int
    enabled: bool
    description: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "RuleInfo":
        return cls(
            name=data["name"],
            priority=data["priority"],
            enabled=data["enabled"],
            description=data.get("description"),
        )


@dataclass
class ReloadResult:
    """Result of reloading rules."""

    loaded: int
    errors: list[str]

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ReloadResult":
        return cls(loaded=data["loaded"], errors=data.get("errors", []))


@dataclass
class EvaluateRulesRequest:
    """Request to evaluate rules against a test action without dispatching.

    Attributes:
        provider: Target provider name.
        action_type: Type of action.
        payload: Action-specific data.
        metadata: Optional key-value metadata.
        include_disabled: Whether to include disabled rules in evaluation.
        evaluate_all: Whether to evaluate all rules instead of stopping at first match.
        evaluate_at: Optional ISO 8601 timestamp to simulate evaluation at a specific time.
        mock_state: Optional mock state entries for evaluation.
    """

    provider: str
    action_type: str
    payload: dict[str, Any]
    metadata: dict[str, str] | None = None
    include_disabled: bool = False
    evaluate_all: bool = False
    evaluate_at: str | None = None
    mock_state: dict[str, str] | None = None


@dataclass
class SemanticMatchDetail:
    """Details about a semantic match evaluation.

    Attributes:
        extracted_text: The text that was extracted and compared.
        topic: The topic the text was compared against.
        similarity: The computed similarity score.
        threshold: The threshold that was configured on the rule.
    """

    extracted_text: str
    topic: str
    similarity: float
    threshold: float

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "SemanticMatchDetail":
        return cls(
            extracted_text=data["extracted_text"],
            topic=data["topic"],
            similarity=data["similarity"],
            threshold=data["threshold"],
        )


@dataclass
class TraceContext:
    """Contextual information captured during rule evaluation.

    Attributes:
        time: The time map that was used during evaluation.
        environment_keys: Environment keys accessed during evaluation (values
            omitted for security).
        accessed_state_keys: State keys actually accessed during evaluation.
        effective_timezone: The effective timezone used for time-based conditions.
    """

    time: dict[str, Any]
    environment_keys: list[str]
    accessed_state_keys: list[str] = field(default_factory=list)
    effective_timezone: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "TraceContext":
        return cls(
            time=data.get("time", {}),
            environment_keys=data.get("environment_keys", []),
            accessed_state_keys=data.get("accessed_state_keys", []),
            effective_timezone=data.get("effective_timezone"),
        )


@dataclass
class RuleTraceEntry:
    """Trace entry for a single rule evaluation.

    Attributes:
        rule_name: Name of the rule.
        priority: Rule priority.
        enabled: Whether the rule is enabled.
        condition_display: Human-readable display of the rule condition.
        result: Evaluation result (matched, not_matched, skipped, error).
        evaluation_duration_us: Time spent evaluating this rule in microseconds.
        action: The rule action (e.g., Deny, Allow, Reroute).
        source: The rule source (e.g., Yaml, Cel).
        description: Optional rule description.
        skip_reason: Reason the rule was skipped (if skipped).
        error: Error message (if evaluation errored).
        semantic_details: Details about semantic match evaluation, if the rule
            uses a semantic match condition.
        modify_patch: JSON merge patch for Modify rules in evaluate_all mode.
        modified_payload_preview: Cumulative payload after applying this rule's
            patch (only for Modify rules in evaluate_all mode).
    """

    rule_name: str
    priority: int
    enabled: bool
    condition_display: str
    result: str
    evaluation_duration_us: int
    action: str
    source: str
    description: str | None = None
    skip_reason: str | None = None
    error: str | None = None
    semantic_details: SemanticMatchDetail | None = None
    modify_patch: dict[str, Any] | None = None
    modified_payload_preview: dict[str, Any] | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "RuleTraceEntry":
        semantic_raw = data.get("semantic_details")
        return cls(
            rule_name=data["rule_name"],
            priority=data["priority"],
            enabled=data["enabled"],
            condition_display=data["condition_display"],
            result=data["result"],
            evaluation_duration_us=data["evaluation_duration_us"],
            action=data["action"],
            source=data["source"],
            description=data.get("description"),
            skip_reason=data.get("skip_reason"),
            error=data.get("error"),
            semantic_details=(
                SemanticMatchDetail.from_dict(semantic_raw) if semantic_raw is not None else None
            ),
            modify_patch=data.get("modify_patch"),
            modified_payload_preview=data.get("modified_payload_preview"),
        )


@dataclass
class EvaluateRulesResponse:
    """Response from the rule evaluation playground.

    Attributes:
        verdict: The overall verdict (e.g., allow, deny).
        total_rules_evaluated: Number of rules that were evaluated.
        total_rules_skipped: Number of rules that were skipped.
        evaluation_duration_us: Total evaluation time in microseconds.
        trace: Per-rule trace entries showing evaluation details.
        context: Evaluation context including time, environment, and state info.
        matched_rule: Name of the matched rule (if any).
        has_errors: Whether any rule evaluation produced an error.
        modified_payload: The payload after rule modifications (if any).
    """

    verdict: str
    total_rules_evaluated: int
    total_rules_skipped: int
    evaluation_duration_us: int
    trace: list[RuleTraceEntry]
    context: TraceContext
    matched_rule: str | None = None
    has_errors: bool = False
    modified_payload: dict[str, Any] | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "EvaluateRulesResponse":
        return cls(
            verdict=data["verdict"],
            matched_rule=data.get("matched_rule"),
            has_errors=data.get("has_errors", False),
            total_rules_evaluated=data["total_rules_evaluated"],
            total_rules_skipped=data["total_rules_skipped"],
            evaluation_duration_us=data["evaluation_duration_us"],
            trace=[RuleTraceEntry.from_dict(t) for t in data["trace"]],
            context=TraceContext.from_dict(data["context"]),
            modified_payload=data.get("modified_payload"),
        )


@dataclass
class AuditQuery:
    """Query parameters for audit search.

    Prefer ``cursor`` over ``offset`` for deep pagination — large offsets
    degrade linearly on every backend. Pass the ``next_cursor`` returned
    by a prior :class:`AuditPage` back in here to fetch the next page in
    O(limit) time. Treat the cursor as opaque.
    """

    provider: str | None = None
    action_type: str | None = None
    outcome: str | None = None
    limit: int | None = None
    offset: int | None = None
    cursor: str | None = None

    def to_params(self) -> dict[str, Any]:
        """Convert to query parameters."""
        params: dict[str, Any] = {}

        if self.provider:
            params["provider"] = self.provider
        if self.action_type:
            params["action_type"] = self.action_type
        if self.outcome:
            params["outcome"] = self.outcome
        if self.limit is not None:
            params["limit"] = self.limit
        if self.offset is not None:
            params["offset"] = self.offset
        if self.cursor is not None:
            params["cursor"] = self.cursor
        return params


@dataclass
class AuditRecord:
    """An audit record."""

    id: str
    action_id: str
    namespace: str
    tenant: str
    provider: str
    action_type: str
    verdict: str
    outcome: str
    matched_rule: str | None
    duration_ms: int
    dispatched_at: str
    record_hash: str | None = None
    previous_hash: str | None = None
    sequence_number: int | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "AuditRecord":
        return cls(
            id=data["id"],
            action_id=data["action_id"],
            namespace=data["namespace"],
            tenant=data["tenant"],
            provider=data["provider"],
            action_type=data["action_type"],
            verdict=data["verdict"],
            outcome=data["outcome"],
            matched_rule=data.get("matched_rule"),
            duration_ms=data["duration_ms"],
            dispatched_at=data["dispatched_at"],
            record_hash=data.get("record_hash"),
            previous_hash=data.get("previous_hash"),
            sequence_number=data.get("sequence_number"),
        )


@dataclass
class AuditPage:
    """Paginated audit results.

    ``total`` is ``None`` when the backend skipped the count (always the
    case when paginating with a cursor). ``next_cursor`` is ``None``
    when this page is the last; otherwise pass it to the next
    :class:`AuditQuery` to resume.
    """

    records: list[AuditRecord]
    total: int | None
    limit: int
    offset: int
    next_cursor: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "AuditPage":
        return cls(
            records=[AuditRecord.from_dict(r) for r in data["records"]],
            total=data.get("total"),
            limit=data["limit"],
            offset=data["offset"],
            next_cursor=data.get("next_cursor"),
        )
