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
    TransitionResponse,
    UpdateProfileRequest,
    UpdateQuotaRequest,
    UpdateRecurringAction,
    UpdateRetentionRequest,
    UpdateSilenceRequest,
    UpdateTemplateRequest,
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


class _AsyncPoliciesMixin:
    if TYPE_CHECKING:
        base_url: str
        _client: httpx.AsyncClient

        def _headers(self) -> dict[str, str]: ...

        async def _request(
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

    async def list_events(self, query: EventQuery) -> EventListResponse:
        response = await self._request("GET", "/v1/events", params=query.to_params())
        if response.status_code == 200:
            return EventListResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list events")

    async def get_event(self, fingerprint: str) -> EventState | None:
        response = await self._request(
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

    async def transition_event(self, fingerprint: str, to_state: str) -> TransitionResponse:
        response = await self._request(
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

    async def list_groups(self) -> GroupListResponse:
        response = await self._request("GET", "/v1/groups")
        if response.status_code == 200:
            return GroupListResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list groups")

    async def get_group(self, group_key: str) -> GroupDetail | None:
        response = await self._request("GET", f"/v1/groups/{group_key}")
        if response.status_code == 200:
            return GroupDetail.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get group")

    async def flush_group(self, group_key: str) -> FlushGroupResponse:
        response = await self._request("DELETE", f"/v1/groups/{group_key}")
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

    async def approve(self, id: str) -> ApprovalActionResponse:
        params: dict[str, Any] = {}

        response = await self._request(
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

    async def reject(self, id: str) -> ApprovalActionResponse:
        params: dict[str, Any] = {}

        response = await self._request(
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

    async def get_approval(self, id: str) -> ApprovalStatus | None:
        params: dict[str, Any] = {}

        response = await self._request(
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

    async def list_approvals(self) -> ApprovalListResponse:
        response = await self._request(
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

    async def create_recurring(self, recurring: CreateRecurringAction) -> CreateRecurringResponse:
        """Create a recurring action."""
        response = await self._request("POST", "/v1/recurring", json=recurring.to_dict())
        if response.status_code == 201:
            return CreateRecurringResponse.from_dict(response.json())
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    async def list_recurring(self, filter: RecurringFilter | None = None) -> ListRecurringResponse:
        """List recurring actions."""
        params = filter.to_params() if filter else {}
        response = await self._request("GET", "/v1/recurring", params=params)
        if response.status_code == 200:
            return ListRecurringResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list recurring actions")

    async def get_recurring(self, recurring_id: str) -> RecurringDetail | None:
        """Get details of a specific recurring action."""
        response = await self._request(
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

    async def update_recurring(
        self, recurring_id: str, update: UpdateRecurringAction
    ) -> RecurringDetail:
        """Update a recurring action."""
        response = await self._request(
            "PUT", f"/v1/recurring/{recurring_id}", json=update.to_dict()
        )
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

    async def delete_recurring(self, recurring_id: str) -> None:
        """Delete a recurring action."""
        response = await self._request(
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

    async def pause_recurring(self, recurring_id: str) -> RecurringDetail:
        """Pause a recurring action."""
        response = await self._request(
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

    async def resume_recurring(self, recurring_id: str) -> RecurringDetail:
        """Resume a paused recurring action."""
        response = await self._request(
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

    async def create_quota(self, req: "CreateQuotaRequest") -> "QuotaPolicy":
        """Create a quota policy."""
        response = await self._request("POST", "/v1/quotas", json=req.to_dict())
        if response.status_code == 201:
            return QuotaPolicy.from_dict(response.json())
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    async def list_quotas(
        self,
        provider: str | None = None,
        principal: str | None = None,
        *,
        limit: int | None = None,
        offset: int | None = None,
        cursor: str | None = None,
    ) -> "ListQuotasResponse":
        """Fetch one bounded quota page in the credential scope.

        Follow next_cursor even on empty pages, preserving provider, principal,
        limit and offset. "generic" selects provider-less policies; "any"
        selects policies without a fixed principal.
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
        response = await self._request("GET", "/v1/quotas", params=params)
        if response.status_code == 200:
            return ListQuotasResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list quotas")

    async def get_quota(self, quota_id: str) -> Optional["QuotaPolicy"]:
        """Get a single quota policy by ID."""
        response = await self._request("GET", f"/v1/quotas/{quota_id}")
        if response.status_code == 200:
            return QuotaPolicy.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get quota")

    async def update_quota(self, quota_id: str, update: "UpdateQuotaRequest") -> "QuotaPolicy":
        """Update a quota policy."""
        response = await self._request("PUT", f"/v1/quotas/{quota_id}", json=update.to_dict())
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

    async def delete_quota(self, quota_id: str) -> None:
        """Delete a quota policy."""
        response = await self._request(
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

    async def get_quota_usage(self, quota_id: str) -> "QuotaUsage":
        """Get current usage statistics for a quota policy."""
        response = await self._request("GET", f"/v1/quotas/{quota_id}/usage")
        if response.status_code == 200:
            return QuotaUsage.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Quota not found: {quota_id}")
        else:
            raise HttpError(response.status_code, "Failed to get quota usage")

    # =========================================================================
    # Silences
    # =========================================================================

    async def create_silence(self, req: "CreateSilenceRequest") -> "Silence":
        """Create a silence. Supply either ``ends_at`` or ``duration_seconds``."""
        response = await self._request("POST", "/v1/silences", json=req.to_dict())
        if response.status_code == 201:
            return Silence.from_dict(response.json())
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", data.get("error", "Unknown error")),
                retryable=data.get("retryable", False),
            )

    async def list_silences(self, include_expired: bool = False) -> "ListSilencesResponse":
        """List silences, optionally filtered by scope or expiry."""
        params: dict[str, Any] = {}

        if include_expired:
            params["include_expired"] = "true"
        response = await self._request("GET", "/v1/silences", params=params)
        if response.status_code == 200:
            return ListSilencesResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list silences")

    async def get_silence(self, silence_id: str) -> Optional["Silence"]:
        """Fetch a single silence by ID. Returns ``None`` on 404."""
        response = await self._request("GET", f"/v1/silences/{silence_id}")
        if response.status_code == 200:
            return Silence.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get silence")

    async def update_silence(self, silence_id: str, update: "UpdateSilenceRequest") -> "Silence":
        """Extend a silence or edit its comment. Matchers are immutable."""
        response = await self._request("PUT", f"/v1/silences/{silence_id}", json=update.to_dict())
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

    async def delete_silence(self, silence_id: str) -> None:
        """Expire a silence immediately (soft-expire)."""
        response = await self._request("DELETE", f"/v1/silences/{silence_id}")
        if response.status_code == 204:
            return
        elif response.status_code == 404:
            raise HttpError(404, f"Silence not found: {silence_id}")
        else:
            raise HttpError(response.status_code, "Failed to delete silence")

    # =========================================================================
    # Retention Policies
    # =========================================================================

    async def create_retention(self, req: "CreateRetentionRequest") -> "RetentionPolicy":
        """Create a retention policy."""
        response = await self._request("POST", "/v1/retention", json=req.to_dict())
        if response.status_code == 201:
            return RetentionPolicy.from_dict(response.json())
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    async def list_retention(
        self,
        limit: int | None = None,
        offset: int | None = None,
        cursor: str | None = None,
    ) -> "ListRetentionResponse":
        """Fetch one bounded page; follow next_cursor even when policies is empty."""
        params: dict[str, Any] = {}
        if cursor is not None:
            params["cursor"] = cursor

        if limit is not None:
            params["limit"] = limit
        if offset is not None:
            params["offset"] = offset
        response = await self._request("GET", "/v1/retention", params=params)
        if response.status_code == 200:
            return ListRetentionResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list retention policies")

    async def get_retention(self, retention_id: str) -> Optional["RetentionPolicy"]:
        """Get a single retention policy by ID."""
        response = await self._request("GET", f"/v1/retention/{retention_id}")
        if response.status_code == 200:
            return RetentionPolicy.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get retention policy")

    async def update_retention(
        self, retention_id: str, update: "UpdateRetentionRequest"
    ) -> "RetentionPolicy":
        """Update a retention policy."""
        response = await self._request(
            "PUT", f"/v1/retention/{retention_id}", json=update.to_dict()
        )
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

    async def delete_retention(self, retention_id: str) -> None:
        """Delete a retention policy."""
        response = await self._request(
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

    async def create_template(self, req: "CreateTemplateRequest") -> "TemplateInfo":
        """Create a payload template."""
        response = await self._request("POST", "/v1/templates", json=req.to_dict())
        if response.status_code == 201:
            return TemplateInfo.from_dict(response.json())
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    async def list_templates(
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

        response = await self._request("GET", "/v1/templates", params=params)
        if response.status_code == 200:
            return ListTemplatesResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list templates")

    async def get_template(self, template_id: str) -> Optional["TemplateInfo"]:
        """Get a single template by ID."""
        response = await self._request("GET", f"/v1/templates/{template_id}")
        if response.status_code == 200:
            return TemplateInfo.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get template")

    async def update_template(
        self, template_id: str, update: "UpdateTemplateRequest"
    ) -> "TemplateInfo":
        """Update a payload template."""
        response = await self._request("PUT", f"/v1/templates/{template_id}", json=update.to_dict())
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

    async def delete_template(self, template_id: str) -> None:
        """Delete a payload template."""
        response = await self._request("DELETE", f"/v1/templates/{template_id}")
        if response.status_code == 204:
            return
        elif response.status_code == 404:
            raise HttpError(404, f"Template not found: {template_id}")
        else:
            raise HttpError(response.status_code, "Failed to delete template")

    async def create_profile(self, req: "CreateProfileRequest") -> "TemplateProfileInfo":
        """Create a template profile."""
        response = await self._request("POST", "/v1/templates/profiles", json=req.to_dict())
        if response.status_code == 201:
            return TemplateProfileInfo.from_dict(response.json())
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    async def list_profiles(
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

        response = await self._request("GET", "/v1/templates/profiles", params=params)
        if response.status_code == 200:
            return ListProfilesResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list profiles")

    async def get_profile(self, profile_id: str) -> Optional["TemplateProfileInfo"]:
        """Get a single template profile by ID."""
        response = await self._request("GET", f"/v1/templates/profiles/{profile_id}")
        if response.status_code == 200:
            return TemplateProfileInfo.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get profile")

    async def update_profile(
        self, profile_id: str, update: "UpdateProfileRequest"
    ) -> "TemplateProfileInfo":
        """Update a template profile."""
        response = await self._request(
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

    async def delete_profile(self, profile_id: str) -> None:
        """Delete a template profile."""
        response = await self._request("DELETE", f"/v1/templates/profiles/{profile_id}")
        if response.status_code == 204:
            return
        elif response.status_code == 404:
            raise HttpError(404, f"Profile not found: {profile_id}")
        else:
            raise HttpError(response.status_code, "Failed to delete profile")

    async def render_preview(self, req: "RenderPreviewRequest") -> "RenderPreviewResponse":
        """Render a template profile with payload data."""
        response = await self._request("POST", "/v1/templates/render", json=req.to_dict())
        if response.status_code == 200:
            return RenderPreviewResponse.from_dict(response.json())
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )
