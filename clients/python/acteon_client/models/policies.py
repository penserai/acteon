"""Data models for the Acteon client."""

from dataclasses import dataclass, field
from typing import Any

# =============================================================================
# Quota Types
# =============================================================================


def _quota_behavior_to_wire(value: str) -> str | dict[str, dict[str, str]]:
    kind, separator, target = value.partition(":")
    if separator and kind == "degrade":
        return {kind: {"fallback_provider": target}}
    if separator and kind == "notify":
        return {kind: {"target": target}}
    return value


def _quota_behavior_from_wire(value: Any) -> str:
    if isinstance(value, str):
        return value
    if "degrade" in value:
        return f"degrade:{value['degrade']['fallback_provider']}"
    if "notify" in value:
        return f"notify:{value['notify']['target']}"
    raise ValueError("Unsupported quota behavior")


def _quota_window_from_wire(value: Any) -> str:
    return value if isinstance(value, str) else str(value["custom"]["seconds"])


@dataclass
class CreateQuotaRequest:
    """Request to create a quota policy.

    Pass ``provider=None`` (the default) for a generic tenant-wide
    policy or ``provider="slack"`` to scope the policy to a single
    provider so it only counts dispatches to that provider.
    Generic and per-provider policies may coexist for the same
    ``(namespace, tenant)`` and are evaluated together at dispatch
    time (strictest outcome wins).
    """

    max_actions: int
    window: str
    overage_behavior: str
    provider: str | None = None
    principal: str | None = None
    per_principal: bool = False
    description: str | None = None
    labels: dict[str, str] | None = None
    enabled: bool | None = None

    def to_dict(self) -> dict[str, Any]:
        """Convert to dictionary for JSON serialization."""
        result: dict[str, Any] = {
            "max_actions": self.max_actions,
            "window": self.window,
            "overage_behavior": _quota_behavior_to_wire(self.overage_behavior),
        }
        if self.enabled is not None:
            result["enabled"] = self.enabled
        if self.provider is not None:
            result["provider"] = self.provider
        if self.principal is not None:
            result["principal"] = self.principal
        if self.per_principal:
            result["per_principal"] = True
        if self.description is not None:
            result["description"] = self.description
        if self.labels is not None:
            result["labels"] = self.labels
        return result


@dataclass
class UpdateQuotaRequest:
    """Request to update a quota policy."""

    max_actions: int | None = None
    window: str | None = None
    overage_behavior: str | None = None
    description: str | None = None
    enabled: bool | None = None
    per_principal: bool | None = None
    labels: dict[str, str] | None = None

    def to_dict(self) -> dict[str, Any]:
        """Convert to dictionary for JSON serialization."""
        result: dict[str, Any] = {}
        if self.max_actions is not None:
            result["max_actions"] = self.max_actions
        if self.window is not None:
            result["window"] = self.window
        if self.overage_behavior is not None:
            result["overage_behavior"] = _quota_behavior_to_wire(self.overage_behavior)
        if self.description is not None:
            result["description"] = self.description
        if self.enabled is not None:
            result["enabled"] = self.enabled
        if self.per_principal is not None:
            result["per_principal"] = self.per_principal
        if self.labels is not None:
            result["labels"] = self.labels
        return result


@dataclass
class QuotaPolicy:
    """A quota policy.

    ``provider`` is ``None`` for generic catch-all policies and
    a provider name (e.g. ``"slack"``) when the policy is scoped
    to a single provider.
    """

    id: str
    namespace: str
    tenant: str
    max_actions: int
    window: str
    overage_behavior: str
    enabled: bool
    created_at: str
    updated_at: str
    provider: str | None = None
    principal: str | None = None
    per_principal: bool = False
    description: str | None = None
    labels: dict[str, str] | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "QuotaPolicy":
        return cls(
            id=data["id"],
            namespace=data["namespace"],
            tenant=data["tenant"],
            provider=data.get("provider"),
            principal=data.get("principal"),
            per_principal=data.get("per_principal", False),
            max_actions=data["max_actions"],
            window=_quota_window_from_wire(data["window"]),
            overage_behavior=_quota_behavior_from_wire(data["overage_behavior"]),
            enabled=data["enabled"],
            created_at=data["created_at"],
            updated_at=data["updated_at"],
            description=data.get("description"),
            labels=data.get("labels"),
        )


@dataclass
class ListQuotasResponse:
    """Response from listing quota policies."""

    quotas: list[QuotaPolicy]
    count: int
    next_cursor: str | None = None
    examined: int = 0
    index_migration: bool = False

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ListQuotasResponse":
        return cls(
            quotas=[QuotaPolicy.from_dict(q) for q in data["quotas"]],
            count=data["count"],
            next_cursor=data.get("next_cursor"),
            examined=data.get("examined", 0),
            index_migration=data.get("index_migration", False),
        )


@dataclass
class QuotaUsage:
    """Current usage statistics for a quota."""

    tenant: str
    namespace: str
    used: int
    limit: int
    remaining: int
    window: str
    resets_at: str
    overage_behavior: str

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "QuotaUsage":
        return cls(
            tenant=data["tenant"],
            namespace=data["namespace"],
            used=data["used"],
            limit=data["limit"],
            remaining=data["remaining"],
            window=_quota_window_from_wire(data["window"]),
            resets_at=data["resets_at"],
            overage_behavior=_quota_behavior_from_wire(data["overage_behavior"]),
        )


# =============================================================================
# Silence Types
# =============================================================================


@dataclass
class SilenceMatcher:
    """A single label matcher within a silence.

    ``op`` is one of ``"equal"``, ``"not_equal"``, ``"regex"``, or
    ``"not_regex"``. All matchers in a silence are AND-ed together.
    Regex patterns are capped at 256 characters and a 64 KB compiled
    DFA on the server side to prevent ReDoS.
    """

    name: str
    value: str
    op: str = "equal"

    def to_dict(self) -> dict[str, Any]:
        return {"name": self.name, "value": self.value, "op": self.op}

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "SilenceMatcher":
        return cls(
            name=data["name"],
            value=data["value"],
            op=data.get("op", "equal"),
        )


@dataclass
class CreateSilenceRequest:
    """Request to create a silence.

    Either ``ends_at`` or ``duration_seconds`` must be supplied.
    ``starts_at`` defaults to the server's current time when omitted.
    """

    matchers: list[SilenceMatcher]
    comment: str
    starts_at: str | None = None
    ends_at: str | None = None
    duration_seconds: int | None = None

    def to_dict(self) -> dict[str, Any]:
        result: dict[str, Any] = {
            "matchers": [m.to_dict() for m in self.matchers],
            "comment": self.comment,
        }
        if self.starts_at is not None:
            result["starts_at"] = self.starts_at
        if self.ends_at is not None:
            result["ends_at"] = self.ends_at
        if self.duration_seconds is not None:
            result["duration_seconds"] = self.duration_seconds
        return result


@dataclass
class UpdateSilenceRequest:
    """Request to extend a silence or edit its comment.

    Matchers are immutable — to change them, expire the silence and
    create a new one.
    """

    ends_at: str | None = None
    comment: str | None = None

    def to_dict(self) -> dict[str, Any]:
        result: dict[str, Any] = {}
        if self.ends_at is not None:
            result["ends_at"] = self.ends_at
        if self.comment is not None:
            result["comment"] = self.comment
        return result


@dataclass
class Silence:
    """A time-bounded label-pattern mute.

    ``active`` is ``True`` when the current server time falls within
    ``[starts_at, ends_at)``.
    """

    id: str
    namespace: str
    tenant: str
    matchers: list[SilenceMatcher]
    starts_at: str
    ends_at: str
    created_by: str
    comment: str
    created_at: str
    updated_at: str
    active: bool

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "Silence":
        return cls(
            id=data["id"],
            namespace=data["namespace"],
            tenant=data["tenant"],
            matchers=[SilenceMatcher.from_dict(m) for m in data["matchers"]],
            starts_at=data["starts_at"],
            ends_at=data["ends_at"],
            created_by=data.get("created_by", ""),
            comment=data.get("comment", ""),
            created_at=data["created_at"],
            updated_at=data["updated_at"],
            active=data.get("active", False),
        )


@dataclass
class ListSilencesResponse:
    """Response from listing silences."""

    silences: list[Silence]
    count: int

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ListSilencesResponse":
        return cls(
            silences=[Silence.from_dict(s) for s in data["silences"]],
            count=data["count"],
        )


# =============================================================================
# Time Interval Types
# =============================================================================


@dataclass
class TimeOfDayInput:
    """Time-of-day window in `HH:MM` form (24-hour clock)."""

    start: str
    end: str

    def to_dict(self) -> dict[str, Any]:
        return {"start": self.start, "end": self.end}


@dataclass
class WeekdayRange:
    """Inclusive weekday range (1=Mon..7=Sun)."""

    start: int
    end: int

    def to_dict(self) -> dict[str, Any]:
        return {"start": self.start, "end": self.end}

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "WeekdayRange":
        return cls(start=int(data["start"]), end=int(data["end"]))


@dataclass
class IntRange:
    """Inclusive integer range — used for days_of_month/months/years."""

    start: int
    end: int

    def to_dict(self) -> dict[str, Any]:
        return {"start": self.start, "end": self.end}

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "IntRange":
        return cls(start=int(data["start"]), end=int(data["end"]))


@dataclass
class TimeRange:
    """One element in a [`TimeInterval`]'s `time_ranges`. Empty fields mean 'any'."""

    times: list[TimeOfDayInput] = field(default_factory=list)
    weekdays: list[WeekdayRange] = field(default_factory=list)
    days_of_month: list[IntRange] = field(default_factory=list)
    months: list[IntRange] = field(default_factory=list)
    years: list[IntRange] = field(default_factory=list)

    def to_dict(self) -> dict[str, Any]:
        result: dict[str, Any] = {}
        if self.times:
            result["times"] = [t.to_dict() for t in self.times]
        if self.weekdays:
            result["weekdays"] = [w.to_dict() for w in self.weekdays]
        if self.days_of_month:
            result["days_of_month"] = [d.to_dict() for d in self.days_of_month]
        if self.months:
            result["months"] = [m.to_dict() for m in self.months]
        if self.years:
            result["years"] = [y.to_dict() for y in self.years]
        return result

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "TimeRange":
        return cls(
            times=[TimeOfDayInput(**t) for t in data.get("times", [])],
            weekdays=[WeekdayRange.from_dict(w) for w in data.get("weekdays", [])],
            days_of_month=[IntRange.from_dict(d) for d in data.get("days_of_month", [])],
            months=[IntRange.from_dict(m) for m in data.get("months", [])],
            years=[IntRange.from_dict(y) for y in data.get("years", [])],
        )


@dataclass
class CreateTimeIntervalRequest:
    """Request body for creating a time interval."""

    name: str

    time_ranges: list[TimeRange] = field(default_factory=list)
    location: str | None = None
    description: str | None = None

    def to_dict(self) -> dict[str, Any]:
        result: dict[str, Any] = {
            "name": self.name,
            "time_ranges": [r.to_dict() for r in self.time_ranges],
        }
        if self.location is not None:
            result["location"] = self.location
        if self.description is not None:
            result["description"] = self.description
        return result


@dataclass
class UpdateTimeIntervalRequest:
    """Partial update for a time interval. ``None`` fields are unchanged."""

    time_ranges: list[TimeRange] | None = None
    location: str | None = None
    description: str | None = None

    def to_dict(self) -> dict[str, Any]:
        result: dict[str, Any] = {}
        if self.time_ranges is not None:
            result["time_ranges"] = [r.to_dict() for r in self.time_ranges]
        if self.location is not None:
            result["location"] = self.location
        if self.description is not None:
            result["description"] = self.description
        return result


@dataclass
class TimeInterval:
    """A named, tenant-scoped recurring schedule."""

    name: str
    namespace: str
    tenant: str
    time_ranges: list[TimeRange]
    created_by: str
    created_at: str
    updated_at: str
    matches_now: bool = False
    location: str | None = None
    description: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "TimeInterval":
        return cls(
            name=data["name"],
            namespace=data["namespace"],
            tenant=data["tenant"],
            time_ranges=[TimeRange.from_dict(r) for r in data.get("time_ranges", [])],
            location=data.get("location"),
            description=data.get("description"),
            created_by=data.get("created_by", ""),
            created_at=data["created_at"],
            updated_at=data["updated_at"],
            matches_now=data.get("matches_now", False),
        )


@dataclass
class ListTimeIntervalsResponse:
    time_intervals: list[TimeInterval]
    count: int

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ListTimeIntervalsResponse":
        return cls(
            time_intervals=[TimeInterval.from_dict(t) for t in data.get("time_intervals", [])],
            count=data.get("count", 0),
        )


# =============================================================================
# Retention Policy Types
# =============================================================================


@dataclass
class CreateRetentionRequest:
    """Request to create a retention policy."""

    audit_ttl_seconds: int
    state_ttl_seconds: int
    event_ttl_seconds: int
    compliance_hold: bool = False
    description: str | None = None
    labels: dict[str, str] | None = None
    timeline_ttl_seconds: int | None = None
    cdc_ledger_ttl_seconds: int | None = None
    cdc_archive_ttl_seconds: int | None = None

    def to_dict(self) -> dict[str, Any]:
        """Convert to dictionary for JSON serialization."""
        result: dict[str, Any] = {
            "audit_ttl_seconds": self.audit_ttl_seconds,
            "state_ttl_seconds": self.state_ttl_seconds,
            "event_ttl_seconds": self.event_ttl_seconds,
            "compliance_hold": self.compliance_hold,
        }
        if self.description is not None:
            result["description"] = self.description
        if self.labels is not None:
            result["labels"] = self.labels
        if self.timeline_ttl_seconds is not None:
            result["timeline_ttl_seconds"] = self.timeline_ttl_seconds
        if self.cdc_ledger_ttl_seconds is not None:
            result["cdc_ledger_ttl_seconds"] = self.cdc_ledger_ttl_seconds
        if self.cdc_archive_ttl_seconds is not None:
            result["cdc_archive_ttl_seconds"] = self.cdc_archive_ttl_seconds
        return result


@dataclass
class UpdateRetentionRequest:
    """Request to update a retention policy."""

    enabled: bool | None = None
    audit_ttl_seconds: int | None = None
    state_ttl_seconds: int | None = None
    event_ttl_seconds: int | None = None
    compliance_hold: bool | None = None
    description: str | None = None
    labels: dict[str, str] | None = None
    timeline_ttl_seconds: int | None = None
    cdc_ledger_ttl_seconds: int | None = None
    cdc_archive_ttl_seconds: int | None = None

    def to_dict(self) -> dict[str, Any]:
        """Convert to dictionary for JSON serialization."""
        result: dict[str, Any] = {}
        if self.enabled is not None:
            result["enabled"] = self.enabled
        if self.audit_ttl_seconds is not None:
            result["audit_ttl_seconds"] = self.audit_ttl_seconds
        if self.state_ttl_seconds is not None:
            result["state_ttl_seconds"] = self.state_ttl_seconds
        if self.event_ttl_seconds is not None:
            result["event_ttl_seconds"] = self.event_ttl_seconds
        if self.compliance_hold is not None:
            result["compliance_hold"] = self.compliance_hold
        if self.description is not None:
            result["description"] = self.description
        if self.labels is not None:
            result["labels"] = self.labels
        if self.timeline_ttl_seconds is not None:
            result["timeline_ttl_seconds"] = self.timeline_ttl_seconds
        if self.cdc_ledger_ttl_seconds is not None:
            result["cdc_ledger_ttl_seconds"] = self.cdc_ledger_ttl_seconds
        if self.cdc_archive_ttl_seconds is not None:
            result["cdc_archive_ttl_seconds"] = self.cdc_archive_ttl_seconds
        return result


@dataclass
class RetentionPolicy:
    """A retention policy."""

    id: str
    namespace: str
    tenant: str
    enabled: bool
    audit_ttl_seconds: int | None
    state_ttl_seconds: int | None
    event_ttl_seconds: int | None
    compliance_hold: bool
    created_at: str
    updated_at: str
    description: str | None = None
    labels: dict[str, str] | None = None
    timeline_ttl_seconds: int | None = None
    cdc_ledger_ttl_seconds: int | None = None
    cdc_archive_ttl_seconds: int | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "RetentionPolicy":
        return cls(
            id=data["id"],
            namespace=data["namespace"],
            tenant=data["tenant"],
            enabled=data["enabled"],
            audit_ttl_seconds=data.get("audit_ttl_seconds"),
            state_ttl_seconds=data.get("state_ttl_seconds"),
            event_ttl_seconds=data.get("event_ttl_seconds"),
            timeline_ttl_seconds=data.get("timeline_ttl_seconds"),
            cdc_ledger_ttl_seconds=data.get("cdc_ledger_ttl_seconds"),
            cdc_archive_ttl_seconds=data.get("cdc_archive_ttl_seconds"),
            compliance_hold=data["compliance_hold"],
            created_at=data["created_at"],
            updated_at=data["updated_at"],
            description=data.get("description"),
            labels=data.get("labels"),
        )


@dataclass
class ListRetentionResponse:
    """Response from listing retention policies."""

    policies: list[RetentionPolicy]
    count: int
    next_cursor: str | None = None
    examined: int = 0
    index_migration: bool = False

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ListRetentionResponse":
        return cls(
            policies=[RetentionPolicy.from_dict(p) for p in data["policies"]],
            count=data["count"],
            next_cursor=data.get("next_cursor"),
            examined=data.get("examined", 0),
            index_migration=data.get("index_migration", False),
        )
