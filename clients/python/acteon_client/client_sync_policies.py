"""HTTP client for the Acteon action gateway."""

import json
from typing import TYPE_CHECKING, Any, NoReturn, Optional
from urllib.parse import quote

import httpx

from .errors import ApiError, HttpError
from .models import (
    ApprovalActionResponse,
    ApprovalListResponse,
    ApprovalStatus,
    CreateProfileRequest,
    CreateQuotaRequest,
    CreateRecurringAction,
    CreateRecurringResponse,
    CreateRetentionRequest,
    CreateSilenceRequest,
    CreateTemplateRequest,
    CreateTimeIntervalRequest,
    EventListResponse,
    EventQuery,
    EventState,
    FlushGroupResponse,
    GroupDetail,
    GroupListResponse,
    ListProfilesResponse,
    ListQuotasResponse,
    ListRecurringResponse,
    ListRetentionResponse,
    ListSilencesResponse,
    ListTemplatesResponse,
    ListTimeIntervalsResponse,
    PermitReference,
    QuotaPolicy,
    QuotaUsage,
    RecurringDetail,
    RecurringFilter,
    RenderPreviewRequest,
    RenderPreviewResponse,
    RetentionPolicy,
    Silence,
    TemplateInfo,
    TemplateProfileInfo,
    TimeInterval,
    TransitionResponse,
    UpdateProfileRequest,
    UpdateQuotaRequest,
    UpdateRecurringAction,
    UpdateRetentionRequest,
    UpdateSilenceRequest,
    UpdateTemplateRequest,
    UpdateTimeIntervalRequest,
)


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


class _SyncPoliciesMixin:
    if TYPE_CHECKING:
        base_url: str
        _client: httpx.Client

        def _headers(self) -> dict[str, str]: ...

        def _request(
            self,
            method: str,
            path: str,
            *,
            json: Any = None,
            params: dict[str, Any] | None = None,
            extra_headers: dict[str, str] | None = None,
        ) -> httpx.Response: ...

    # =========================================================================
    # Events (State Machine Lifecycle)
    # =========================================================================

    def list_events(self, query: EventQuery) -> EventListResponse:
        """List events in the authenticated context, optionally filtered by status.

        Args:
            query: Query parameters for filtering events.

        Returns:
            List of events matching the query.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        response = self._request("GET", "/v1/events", params=query.to_params())

        if response.status_code == 200:
            return EventListResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list events")

    def get_event(self, fingerprint: str) -> EventState | None:
        """Get the current state of an event by fingerprint.

        Args:
            fingerprint: The event fingerprint.

        Returns:
            The event state, or None if not found.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error (other than 404).
        """
        response = self._request(
            "GET",
            f"/v1/events/{fingerprint}",
            params={},
        )

        if response.status_code == 200:
            return EventState.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get event")

    def transition_event(self, fingerprint: str, to_state: str) -> TransitionResponse:
        """Transition an event to a new state.

        Args:
            fingerprint: The event fingerprint.
            to_state: The target state to transition to.

        Returns:
            Details of the transition.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the event is not found (404).
            ApiError: If the server returns an error.
        """
        response = self._request(
            "PUT",
            f"/v1/events/{fingerprint}/transition",
            json={"to": to_state},
        )

        if response.status_code == 200:
            return TransitionResponse.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Event not found: {fingerprint}")
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    # =========================================================================
    # Groups (Event Batching)
    # =========================================================================

    def list_groups(self) -> GroupListResponse:
        """List all active event groups.

        Returns:
            List of active groups.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        response = self._request("GET", "/v1/groups")

        if response.status_code == 200:
            return GroupListResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list groups")

    def get_group(self, group_key: str) -> GroupDetail | None:
        """Get details of a specific group.

        Args:
            group_key: The group key.

        Returns:
            The group details, or None if not found.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error (other than 404).
        """
        response = self._request("GET", f"/v1/groups/{group_key}")

        if response.status_code == 200:
            return GroupDetail.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get group")

    def flush_group(self, group_key: str) -> FlushGroupResponse:
        """Force flush a group, triggering immediate notification.

        Args:
            group_key: The group key to flush.

        Returns:
            Details of the flushed group.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the group is not found (404).
            ApiError: If the server returns an error.
        """
        response = self._request("DELETE", f"/v1/groups/{group_key}")

        if response.status_code == 200:
            return FlushGroupResponse.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Group not found: {group_key}")
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    # =========================================================================
    # Approvals (Human-in-the-Loop)
    # =========================================================================

    def approve(self, id: str) -> ApprovalActionResponse:
        """Approve a pending action by ID in the authenticated context.

        Args:
            id: The approval ID.

        Returns:
            The approval result with optional action outcome.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If approval not found (404) or already decided (410).
        """
        params: dict[str, Any] = {}

        response = self._request(
            "POST",
            f"/v1/approvals/{id}/approve",
            params=params,
        )

        if response.status_code == 200:
            return ApprovalActionResponse.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, "Approval not found or expired")
        elif response.status_code == 410:
            raise HttpError(410, "Approval already decided")
        else:
            raise HttpError(response.status_code, "Failed to approve")

    def reject(self, id: str) -> ApprovalActionResponse:
        """Reject a pending action by ID in the authenticated context.

        Args:
            id: The approval ID.

        Returns:
            The rejection result.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If approval not found (404) or already decided (410).
        """
        params: dict[str, Any] = {}

        response = self._request(
            "POST",
            f"/v1/approvals/{id}/reject",
            params=params,
        )

        if response.status_code == 200:
            return ApprovalActionResponse.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, "Approval not found or expired")
        elif response.status_code == 410:
            raise HttpError(410, "Approval already decided")
        else:
            raise HttpError(response.status_code, "Failed to reject")

    def get_approval(self, id: str) -> ApprovalStatus | None:
        """Get the status of an approval by ID in the authenticated context.

        Args:
            id: The approval ID.

        Returns:
            The approval status, or None if not found.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error (other than 404).
        """
        params: dict[str, Any] = {}

        response = self._request(
            "GET",
            f"/v1/approvals/{id}",
            params=params,
        )

        if response.status_code == 200:
            return ApprovalStatus.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get approval")

    def list_approvals(self) -> ApprovalListResponse:
        """List pending approvals in the authenticated context.

        Args:

        Returns:
            List of pending approvals.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        response = self._request(
            "GET",
            "/v1/approvals",
            params={},
        )

        if response.status_code == 200:
            return ApprovalListResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list approvals")

    # =========================================================================
    # Recurring Actions
    # =========================================================================

    def create_recurring(self, recurring: CreateRecurringAction) -> CreateRecurringResponse:
        """Create a recurring action.

        Args:
            recurring: The recurring action definition.

        Returns:
            The created recurring action response with ID and next execution time.

        Raises:
            ConnectionError: If unable to connect to the server.
            ApiError: If the server returns a validation error.
        """
        response = self._request("POST", "/v1/recurring", json=recurring.to_dict())

        if response.status_code == 201:
            return CreateRecurringResponse.from_dict(response.json())
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    def list_recurring(self, filter: RecurringFilter | None = None) -> ListRecurringResponse:
        """List recurring actions.

        Args:
            filter: Optional filter parameters.

        Returns:
            List of recurring action summaries.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        params = filter.to_params() if filter else {}
        response = self._request("GET", "/v1/recurring", params=params)

        if response.status_code == 200:
            return ListRecurringResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list recurring actions")

    def get_recurring(self, recurring_id: str) -> RecurringDetail | None:
        """Get details of a specific recurring action.

        Args:
            recurring_id: The recurring action ID.

        Returns:
            The recurring action details, or None if not found.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error (other than 404).
        """
        response = self._request(
            "GET",
            f"/v1/recurring/{recurring_id}",
            params={},
        )

        if response.status_code == 200:
            return RecurringDetail.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get recurring action")

    def update_recurring(self, recurring_id: str, update: UpdateRecurringAction) -> RecurringDetail:
        """Update a recurring action.

        Args:
            recurring_id: The recurring action ID.
            update: The update request with fields to change.

        Returns:
            The updated recurring action details.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the recurring action is not found (404).
            ApiError: If the server returns a validation error.
        """
        response = self._request("PUT", f"/v1/recurring/{recurring_id}", json=update.to_dict())

        if response.status_code == 200:
            return RecurringDetail.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Recurring action not found: {recurring_id}")
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    def delete_recurring(self, recurring_id: str) -> None:
        """Delete a recurring action.

        Args:
            recurring_id: The recurring action ID.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the recurring action is not found (404).
        """
        response = self._request(
            "DELETE",
            f"/v1/recurring/{recurring_id}",
            params={},
        )

        if response.status_code == 204:
            return
        elif response.status_code == 404:
            raise HttpError(404, f"Recurring action not found: {recurring_id}")
        else:
            raise HttpError(response.status_code, "Failed to delete recurring action")

    def pause_recurring(self, recurring_id: str) -> RecurringDetail:
        """Pause a recurring action.

        Args:
            recurring_id: The recurring action ID.

        Returns:
            The updated recurring action details.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If not found (404) or already paused (409).
        """
        response = self._request(
            "POST",
            f"/v1/recurring/{recurring_id}/pause",
            json={},
        )

        if response.status_code == 200:
            return RecurringDetail.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Recurring action not found: {recurring_id}")
        elif response.status_code == 409:
            raise HttpError(409, "Recurring action is already paused")
        else:
            raise HttpError(response.status_code, "Failed to pause recurring action")

    def resume_recurring(self, recurring_id: str) -> RecurringDetail:
        """Resume a paused recurring action.

        Args:
            recurring_id: The recurring action ID.

        Returns:
            The updated recurring action details.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If not found (404) or already active (409).
        """
        response = self._request(
            "POST",
            f"/v1/recurring/{recurring_id}/resume",
            json={},
        )

        if response.status_code == 200:
            return RecurringDetail.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Recurring action not found: {recurring_id}")
        elif response.status_code == 409:
            raise HttpError(409, "Recurring action is already active")
        else:
            raise HttpError(response.status_code, "Failed to resume recurring action")

    # =========================================================================
    # Quotas
    # =========================================================================

    def create_quota(self, req: "CreateQuotaRequest") -> "QuotaPolicy":
        """Create a quota policy.

        Args:
            req: The quota policy definition.

        Returns:
            The created quota policy.

        Raises:
            ConnectionError: If unable to connect to the server.
            ApiError: If the server returns a validation error.
        """
        response = self._request("POST", "/v1/quotas", json=req.to_dict())

        if response.status_code == 201:
            return QuotaPolicy.from_dict(response.json())
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    def list_quotas(
        self,
        provider: str | None = None,
        principal: str | None = None,
        *,
        limit: int | None = None,
        offset: int | None = None,
        cursor: str | None = None,
    ) -> "ListQuotasResponse":
        """Fetch one bounded quota page; follow next_cursor even if quotas is empty.

        Args:
            provider: Optional provider scope filter. Pass the
                literal string ``"generic"`` to match only policies
                without a provider scope, or a provider name (e.g.
                ``"slack"``) to match only per-provider policies
                for that provider.
            principal: Exact caller, or "any" for no fixed principal scope.
            limit: Maximum candidates per page (1..=100).
            offset: Matching rows to skip across pages.
            cursor: Continuation; keep filters, limit and offset unchanged.

        Returns:
            One bounded page and optional continuation.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        params: dict[str, Any] = {}
        if limit is not None:
            params["limit"] = limit
        if offset is not None:
            params["offset"] = offset
        if cursor is not None:
            params["cursor"] = cursor

        if provider is not None:
            params["provider"] = provider
        if principal is not None:
            params["principal"] = principal
        response = self._request("GET", "/v1/quotas", params=params)

        if response.status_code == 200:
            return ListQuotasResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list quotas")

    def get_quota(self, quota_id: str) -> Optional["QuotaPolicy"]:
        """Get a single quota policy by ID.

        Args:
            quota_id: The quota policy ID.

        Returns:
            The quota policy, or None if not found.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error (other than 404).
        """
        response = self._request("GET", f"/v1/quotas/{quota_id}")

        if response.status_code == 200:
            return QuotaPolicy.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get quota")

    def update_quota(self, quota_id: str, update: "UpdateQuotaRequest") -> "QuotaPolicy":
        """Update a quota policy.

        Args:
            quota_id: The quota policy ID.
            update: The update request with fields to change.

        Returns:
            The updated quota policy.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the quota is not found (404).
            ApiError: If the server returns a validation error.
        """
        response = self._request("PUT", f"/v1/quotas/{quota_id}", json=update.to_dict())

        if response.status_code == 200:
            return QuotaPolicy.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Quota not found: {quota_id}")
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    def delete_quota(self, quota_id: str) -> None:
        """Delete a quota policy.

        Args:
            quota_id: The quota policy ID.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the quota is not found (404).
        """
        response = self._request(
            "DELETE",
            f"/v1/quotas/{quota_id}",
            params={},
        )

        if response.status_code == 204:
            return
        elif response.status_code == 404:
            raise HttpError(404, f"Quota not found: {quota_id}")
        else:
            raise HttpError(response.status_code, "Failed to delete quota")

    def get_quota_usage(self, quota_id: str) -> "QuotaUsage":
        """Get current usage statistics for a quota policy.

        Args:
            quota_id: The quota policy ID.

        Returns:
            The current usage statistics.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the quota is not found (404).
        """
        response = self._request("GET", f"/v1/quotas/{quota_id}/usage")

        if response.status_code == 200:
            return QuotaUsage.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Quota not found: {quota_id}")
        else:
            raise HttpError(response.status_code, "Failed to get quota usage")

    # =========================================================================
    # Silences
    # =========================================================================

    def create_silence(self, req: "CreateSilenceRequest") -> "Silence":
        """Create a silence.

        Args:
            req: The silence definition. Supply either ``ends_at``
                or ``duration_seconds``.

        Returns:
            The created silence.

        Raises:
            ConnectionError: If unable to connect to the server.
            ApiError: If the server returns a validation error.
        """
        response = self._request("POST", "/v1/silences", json=req.to_dict())

        if response.status_code == 201:
            return Silence.from_dict(response.json())
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", data.get("error", "Unknown error")),
                retryable=data.get("retryable", False),
            )

    def list_silences(self, include_expired: bool = False) -> "ListSilencesResponse":
        """List silences, optionally filtered by scope or expiry.

        Args:
            include_expired: If ``True``, include silences whose
                ``ends_at`` is in the past. Defaults to ``False``.

        Returns:
            List of silences matching the query.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        params: dict[str, Any] = {}

        if include_expired:
            params["include_expired"] = "true"
        response = self._request("GET", "/v1/silences", params=params)

        if response.status_code == 200:
            return ListSilencesResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list silences")

    def get_silence(self, silence_id: str) -> Optional["Silence"]:
        """Fetch a single silence by ID.

        Args:
            silence_id: The silence ID.

        Returns:
            The silence, or ``None`` if not found.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error (other than 404).
        """
        response = self._request("GET", f"/v1/silences/{silence_id}")

        if response.status_code == 200:
            return Silence.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get silence")

    def update_silence(self, silence_id: str, update: "UpdateSilenceRequest") -> "Silence":
        """Extend a silence or edit its comment.

        Matchers are immutable — to change them, expire the silence
        and create a new one.

        Args:
            silence_id: The silence ID.
            update: The update request.

        Returns:
            The updated silence.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the silence is not found (404).
            ApiError: If the server returns a validation error.
        """
        response = self._request("PUT", f"/v1/silences/{silence_id}", json=update.to_dict())

        if response.status_code == 200:
            return Silence.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Silence not found: {silence_id}")
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", data.get("error", "Unknown error")),
                retryable=data.get("retryable", False),
            )

    def delete_silence(self, silence_id: str) -> None:
        """Expire a silence immediately.

        Soft-expires the silence by setting ``ends_at = now``. The
        record remains queryable for audit-trail purposes.

        Args:
            silence_id: The silence ID.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the silence is not found (404).
        """
        response = self._request("DELETE", f"/v1/silences/{silence_id}")

        if response.status_code == 204:
            return
        elif response.status_code == 404:
            raise HttpError(404, f"Silence not found: {silence_id}")
        else:
            raise HttpError(response.status_code, "Failed to delete silence")

    # =========================================================================
    # Time Intervals
    # =========================================================================

    def create_time_interval(self, req: "CreateTimeIntervalRequest") -> "TimeInterval":
        """Create a time interval."""
        response = self._request("POST", "/v1/time-intervals", json=req.to_dict())
        if response.status_code == 201:
            return TimeInterval.from_dict(response.json())
        data = response.json()
        raise ApiError(
            code=data.get("code", "UNKNOWN"),
            message=data.get("message", data.get("error", "Unknown error")),
            retryable=data.get("retryable", False),
        )

    def list_time_intervals(self) -> "ListTimeIntervalsResponse":
        """List time intervals in the authenticated context."""
        params: dict[str, Any] = {}

        response = self._request("GET", "/v1/time-intervals", params=params)
        if response.status_code == 200:
            return ListTimeIntervalsResponse.from_dict(response.json())
        raise HttpError(response.status_code, "Failed to list time intervals")

    def get_time_interval(self, name: str) -> Optional["TimeInterval"]:
        """Fetch a single time interval. Returns ``None`` on 404."""
        response = self._request("GET", f"/v1/time-intervals/{name}")
        if response.status_code == 200:
            return TimeInterval.from_dict(response.json())
        if response.status_code == 404:
            return None
        raise HttpError(response.status_code, "Failed to get time interval")

    def update_time_interval(
        self, name: str, update: "UpdateTimeIntervalRequest"
    ) -> "TimeInterval":
        """Update a time interval's ranges, location, or description."""
        response = self._request(
            "PUT",
            f"/v1/time-intervals/{name}",
            json=update.to_dict(),
        )
        if response.status_code == 200:
            return TimeInterval.from_dict(response.json())
        if response.status_code == 404:
            raise HttpError(404, f"Time interval not found: {name}")
        data = response.json()
        raise ApiError(
            code=data.get("code", "UNKNOWN"),
            message=data.get("message", data.get("error", "Unknown error")),
            retryable=data.get("retryable", False),
        )

    def delete_time_interval(self, name: str) -> None:
        """Delete a time interval."""
        response = self._request("DELETE", f"/v1/time-intervals/{name}")
        if response.status_code == 204:
            return
        if response.status_code == 404:
            raise HttpError(404, f"Time interval not found: {name}")
        raise HttpError(response.status_code, "Failed to delete time interval")

    # =========================================================================
    # Retention Policies
    # =========================================================================

    def create_retention(self, req: "CreateRetentionRequest") -> "RetentionPolicy":
        """Create a retention policy.

        Args:
            req: The retention policy definition.

        Returns:
            The created retention policy.

        Raises:
            ConnectionError: If unable to connect to the server.
            ApiError: If the server returns a validation error.
        """
        response = self._request("POST", "/v1/retention", json=req.to_dict())

        if response.status_code == 201:
            return RetentionPolicy.from_dict(response.json())
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    def list_retention(
        self,
        limit: int | None = None,
        offset: int | None = None,
        cursor: str | None = None,
    ) -> "ListRetentionResponse":
        """Fetch one bounded page; follow next_cursor even when policies is empty.

        Args:
            limit: Optional maximum number of results.
            offset: Results to skip across pages; keep unchanged with cursor.
            cursor: Continuation from the prior page; keep limit unchanged.

        Returns:
            List of retention policies.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        params: dict[str, Any] = {}
        if cursor is not None:
            params["cursor"] = cursor

        if limit is not None:
            params["limit"] = limit
        if offset is not None:
            params["offset"] = offset
        response = self._request("GET", "/v1/retention", params=params)

        if response.status_code == 200:
            return ListRetentionResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list retention policies")

    def get_retention(self, retention_id: str) -> Optional["RetentionPolicy"]:
        """Get a single retention policy by ID.

        Args:
            retention_id: The retention policy ID.

        Returns:
            The retention policy, or None if not found.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error (other than 404).
        """
        response = self._request("GET", f"/v1/retention/{retention_id}")

        if response.status_code == 200:
            return RetentionPolicy.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get retention policy")

    def update_retention(
        self, retention_id: str, update: "UpdateRetentionRequest"
    ) -> "RetentionPolicy":
        """Update a retention policy.

        Args:
            retention_id: The retention policy ID.
            update: The update request with fields to change.

        Returns:
            The updated retention policy.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the retention policy is not found (404).
            ApiError: If the server returns a validation error.
        """
        response = self._request("PUT", f"/v1/retention/{retention_id}", json=update.to_dict())

        if response.status_code == 200:
            return RetentionPolicy.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Retention policy not found: {retention_id}")
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    def delete_retention(self, retention_id: str) -> None:
        """Delete a retention policy.

        Args:
            retention_id: The retention policy ID.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the retention policy is not found (404).
        """
        response = self._request(
            "DELETE",
            f"/v1/retention/{retention_id}",
        )

        if response.status_code == 204:
            return
        elif response.status_code == 404:
            raise HttpError(404, f"Retention policy not found: {retention_id}")
        else:
            raise HttpError(response.status_code, "Failed to delete retention policy")

    # =========================================================================
    # Payload Templates
    # =========================================================================

    def create_template(self, req: "CreateTemplateRequest") -> "TemplateInfo":
        """Create a payload template.

        Args:
            req: The template definition.

        Returns:
            The created template.

        Raises:
            ConnectionError: If unable to connect to the server.
            ApiError: If the server returns a validation error.
        """
        response = self._request("POST", "/v1/templates", json=req.to_dict())

        if response.status_code == 201:
            return TemplateInfo.from_dict(response.json())
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    def list_templates(
        self, *, limit: int | None = None, offset: int | None = None, cursor: str | None = None
    ) -> "ListTemplatesResponse":
        """Fetch one bounded page. Follow next_cursor even when empty,
        preserving limit and offset throughout discovery.
        """
        params: dict[str, Any] = {
            k: v
            for k, v in {"limit": limit, "offset": offset, "cursor": cursor}.items()
            if v is not None
        }

        response = self._request("GET", "/v1/templates", params=params)

        if response.status_code == 200:
            return ListTemplatesResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list templates")

    def get_template(self, template_id: str) -> Optional["TemplateInfo"]:
        """Get a single template by ID.

        Args:
            template_id: The template ID.

        Returns:
            The template, or None if not found.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error (other than 404).
        """
        response = self._request("GET", f"/v1/templates/{template_id}")

        if response.status_code == 200:
            return TemplateInfo.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get template")

    def update_template(self, template_id: str, update: "UpdateTemplateRequest") -> "TemplateInfo":
        """Update a payload template.

        Args:
            template_id: The template ID.
            update: The update request with fields to change.

        Returns:
            The updated template.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the template is not found (404).
            ApiError: If the server returns a validation error.
        """
        response = self._request("PUT", f"/v1/templates/{template_id}", json=update.to_dict())

        if response.status_code == 200:
            return TemplateInfo.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Template not found: {template_id}")
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    def delete_template(self, template_id: str) -> None:
        """Delete a payload template.

        Args:
            template_id: The template ID.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the template is not found (404).
        """
        response = self._request("DELETE", f"/v1/templates/{template_id}")

        if response.status_code == 204:
            return
        elif response.status_code == 404:
            raise HttpError(404, f"Template not found: {template_id}")
        else:
            raise HttpError(response.status_code, "Failed to delete template")

    def create_profile(self, req: "CreateProfileRequest") -> "TemplateProfileInfo":
        """Create a template profile.

        Args:
            req: The profile definition.

        Returns:
            The created profile.

        Raises:
            ConnectionError: If unable to connect to the server.
            ApiError: If the server returns a validation error.
        """
        response = self._request("POST", "/v1/templates/profiles", json=req.to_dict())

        if response.status_code == 201:
            return TemplateProfileInfo.from_dict(response.json())
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    def list_profiles(
        self, *, limit: int | None = None, offset: int | None = None, cursor: str | None = None
    ) -> "ListProfilesResponse":
        """Fetch one bounded page. Follow next_cursor even when empty,
        preserving limit and offset throughout discovery.
        """
        params: dict[str, Any] = {
            k: v
            for k, v in {"limit": limit, "offset": offset, "cursor": cursor}.items()
            if v is not None
        }

        response = self._request("GET", "/v1/templates/profiles", params=params)

        if response.status_code == 200:
            return ListProfilesResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list profiles")

    def get_profile(self, profile_id: str) -> Optional["TemplateProfileInfo"]:
        """Get a single template profile by ID.

        Args:
            profile_id: The profile ID.

        Returns:
            The profile, or None if not found.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error (other than 404).
        """
        response = self._request("GET", f"/v1/templates/profiles/{profile_id}")

        if response.status_code == 200:
            return TemplateProfileInfo.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get profile")

    def update_profile(
        self, profile_id: str, update: "UpdateProfileRequest"
    ) -> "TemplateProfileInfo":
        """Update a template profile.

        Args:
            profile_id: The profile ID.
            update: The update request with fields to change.

        Returns:
            The updated profile.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the profile is not found (404).
            ApiError: If the server returns a validation error.
        """
        response = self._request(
            "PUT", f"/v1/templates/profiles/{profile_id}", json=update.to_dict()
        )

        if response.status_code == 200:
            return TemplateProfileInfo.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Profile not found: {profile_id}")
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    def delete_profile(self, profile_id: str) -> None:
        """Delete a template profile.

        Args:
            profile_id: The profile ID.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the profile is not found (404).
        """
        response = self._request("DELETE", f"/v1/templates/profiles/{profile_id}")

        if response.status_code == 204:
            return
        elif response.status_code == 404:
            raise HttpError(404, f"Profile not found: {profile_id}")
        else:
            raise HttpError(response.status_code, "Failed to delete profile")

    def render_preview(self, req: "RenderPreviewRequest") -> "RenderPreviewResponse":
        """Render a template profile with payload data.

        Args:
            req: The render request with profile name and payload.

        Returns:
            The rendered output with field name to rendered string mapping.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        response = self._request("POST", "/v1/templates/render", json=req.to_dict())

        if response.status_code == 200:
            return RenderPreviewResponse.from_dict(response.json())
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )
