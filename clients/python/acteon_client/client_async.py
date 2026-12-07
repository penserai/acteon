"""HTTP client for the Acteon action gateway."""

import json
from collections.abc import AsyncIterator
from typing import Any, Literal, NoReturn, Optional
from urllib.parse import quote

import httpx

from .a2a import _AsyncA2AClientMixin
from .agent_services import _AsyncAgentServicesMixin
from .bus import _AsyncBusClientMixin
from .client_async_policies import _AsyncPoliciesMixin
from .dlq import DlqClaimResponse, DlqPageResponse, DlqRecord
from .errors import ApiError, ConnectionError, HttpError
from .governance import _AsyncGovernanceMixin
from .models import (
    Action,
    ActionOutcome,
    AnalyticsResponse,
    AuditPage,
    AuditQuery,
    AuditRecord,
    BatchResult,
    ChainDetailResponse,
    ChainHistoryResponse,
    ComplianceStatus,
    CoverageQuery,
    CoverageReport,
    CredentialIdentity,
    DagResponse,
    DlqDrainResponse,
    DlqStatsResponse,
    EvaluateRulesRequest,
    EvaluateRulesResponse,
    HashChainVerification,
    ListChainsResponse,
    ListPluginsResponse,
    ListProviderHealthResponse,
    PermitReference,
    PluginInvocationRequest,
    PluginInvocationResponse,
    RegisterPluginRequest,
    ReloadResult,
    ReplayQuery,
    ReplayResult,
    ReplaySummary,
    RuleInfo,
    SigningKeysResponse,
    SseEvent,
    VerifyHashChainRequest,
    WasmPlugin,
)
from .platform import _AsyncPlatformMixin
from .platform_catalog import PlatformOperation
from .queues import _AsyncQueuesClientMixin
from .workflows import _AsyncWorkflowsClientMixin
from .workforce import _AsyncWorkforceMixin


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


class AsyncActeonClient(
    _AsyncPoliciesMixin,
    _AsyncAgentServicesMixin,
    _AsyncWorkforceMixin,
    _AsyncGovernanceMixin,
    _AsyncPlatformMixin,
    _AsyncA2AClientMixin,
    _AsyncBusClientMixin,
    _AsyncQueuesClientMixin,
    _AsyncWorkflowsClientMixin,
):
    """Async HTTP client for the Acteon action gateway.

    Example:
        >>> async with AsyncActeonClient("http://localhost:8080") as client:
        ...     if await client.health():
        ...         action = Action(...)
        ...         outcome = await client.dispatch(action)
    """

    def __init__(
        self,
        base_url: str,
        *,
        timeout: float = 30.0,
        api_key: str | None = None,
        ca_cert_path: str | None = None,
        client_cert_path: str | None = None,
        client_key_path: str | None = None,
        verify_ssl: bool = True,
    ):
        """Create a new async Acteon client.

        Args:
            base_url: Base URL of the Acteon server (e.g., "http://localhost:8080").
            timeout: Request timeout in seconds.
            api_key: Optional API key for authentication.
            ca_cert_path: Path to a custom CA certificate file (PEM) for server
                verification. When provided, this CA is used instead of system CAs.
            client_cert_path: Path to a client certificate file (PEM) for mTLS.
                Must be paired with ``client_key_path``.
            client_key_path: Path to a client private key file (PEM) for mTLS.
                Must be paired with ``client_cert_path``.
            verify_ssl: Set to ``False`` to skip certificate verification
                (for development/testing only). Ignored when ``ca_cert_path``
                is provided.
        """
        self.base_url = base_url.rstrip("/")
        self.api_key = api_key
        verify: bool | str = ca_cert_path if ca_cert_path else verify_ssl
        cert = (client_cert_path, client_key_path) if client_cert_path and client_key_path else None
        self._client = httpx.AsyncClient(timeout=timeout, verify=verify, cert=cert)

    async def __aenter__(self) -> "AsyncActeonClient":
        return self

    async def __aexit__(self, *args: object) -> None:
        await self.close()

    async def close(self) -> None:
        await self._client.aclose()

    def _headers(self) -> dict[str, str]:
        headers = {"Content-Type": "application/json"}
        if self.api_key:
            headers["Authorization"] = f"Bearer {self.api_key}"
        return headers

    async def _request(
        self,
        method: str,
        path: str,
        *,
        json: dict[str, Any] | list[dict[str, Any]] | None = None,
        params: dict[str, Any] | None = None,
        extra_headers: dict[str, str] | None = None,
        skip_auth: bool = False,
    ) -> httpx.Response:
        """Async counterpart of the sync ``_request``.

        See the sync version's docstring for the ``extra_headers`` /
        ``skip_auth`` semantics.
        """
        url = f"{self.base_url}{path}"
        headers = {"Content-Type": "application/json"} if skip_auth else self._headers()
        if extra_headers:
            headers.update(extra_headers)
        try:
            response = await self._client.request(
                method,
                url,
                json=json,
                params=params,
                headers=headers,
                follow_redirects=False,
            )
            return response
        except httpx.ConnectError as e:
            raise ConnectionError(str(e)) from e
        except httpx.TimeoutException as e:
            raise ConnectionError(f"Request timed out: {e}") from e

    async def identity(self) -> CredentialIdentity:
        """Inspect this credential's stable principal binding."""
        return CredentialIdentity.from_dict(
            await self.platform_request(PlatformOperation.AUTH_IDENTITY)
        )

    async def health(self) -> bool:
        try:
            response = await self._request("GET", "/health")
            return response.status_code == 200
        except ConnectionError:
            return False

    async def fetch_signing_keys(self) -> SigningKeysResponse:
        """Fetch the server's active signing keyring.

        See :meth:`ActeonClient.fetch_signing_keys` for the full
        description — this is the async counterpart with identical
        semantics.
        """
        response = await self._request("GET", "/.well-known/acteon-signing-keys")
        if response.status_code != 200:
            raise HttpError(response.status_code, "Failed to fetch signing keys")
        try:
            return SigningKeysResponse.from_dict(response.json())
        except ValueError as e:
            raise ConnectionError(f"malformed signing keys response: {e}") from e

    async def dispatch(
        self, action: Action, *, dry_run: bool = False, permits: list[PermitReference] | None = None
    ) -> ActionOutcome:
        params: dict[str, Any] | None = {"dry_run": "true"} if dry_run else None
        response = await self._request(
            "POST",
            "/v1/dispatch",
            json=action.to_dict(),
            params=params,
            extra_headers=_permit_headers(permits),
        )
        if response.status_code == 200:
            return ActionOutcome.from_dict(response.json())
        else:
            _raise_dispatch_error(response)

    async def dispatch_dry_run(self, action: Action) -> ActionOutcome:
        return await self.dispatch(action, dry_run=True)

    async def dispatch_batch(
        self,
        actions: list[Action],
        *,
        dry_run: bool = False,
        permits: list[PermitReference] | None = None,
    ) -> list[BatchResult]:
        params: dict[str, Any] | None = {"dry_run": "true"} if dry_run else None
        response = await self._request(
            "POST",
            "/v1/dispatch/batch",
            json=[a.to_dict() for a in actions],
            params=params,
            extra_headers=_permit_headers(permits),
        )
        if response.status_code == 200:
            return [BatchResult.from_dict(r) for r in response.json()]
        else:
            _raise_dispatch_error(response)

    async def dispatch_batch_dry_run(self, actions: list[Action]) -> list[BatchResult]:
        return await self.dispatch_batch(actions, dry_run=True)

    async def list_rules(self) -> list[RuleInfo]:
        response = await self._request("GET", "/v1/rules")
        if response.status_code == 200:
            return [RuleInfo.from_dict(r) for r in response.json()]
        else:
            raise HttpError(response.status_code, "Failed to list rules")

    async def reload_rules(self) -> ReloadResult:
        response = await self._request("POST", "/v1/rules/reload")
        if response.status_code == 200:
            return ReloadResult.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to reload rules")

    async def set_rule_enabled(self, rule_name: str, enabled: bool) -> None:
        response = await self._request(
            "PUT",
            f"/v1/rules/{rule_name}/enabled",
            json={"enabled": enabled},
        )
        if response.status_code != 200:
            raise HttpError(response.status_code, "Failed to set rule enabled")

    async def evaluate_rules(self, request: EvaluateRulesRequest) -> EvaluateRulesResponse:
        """Evaluate rules against a test action without dispatching."""
        body: dict[str, Any] = {
            "provider": request.provider,
            "action_type": request.action_type,
            "payload": request.payload,
        }
        if request.metadata:
            body["metadata"] = request.metadata
        if request.include_disabled:
            body["include_disabled"] = True
        if request.evaluate_all:
            body["evaluate_all"] = True
        if request.evaluate_at:
            body["evaluate_at"] = request.evaluate_at
        if request.mock_state:
            body["mock_state"] = request.mock_state

        response = await self._request("POST", "/v1/rules/evaluate", json=body)
        if response.status_code == 200:
            return EvaluateRulesResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to evaluate rules")

    async def query_audit(self, query: AuditQuery | None = None) -> AuditPage:
        params = query.to_params() if query else {}
        response = await self._request("GET", "/v1/audit", params=params)
        if response.status_code == 200:
            return AuditPage.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to query audit")

    async def get_audit_record(self, action_id: str) -> AuditRecord | None:
        response = await self._request("GET", f"/v1/audit/{action_id}")
        if response.status_code == 200:
            return AuditRecord.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get audit record")

    # =========================================================================
    # Audit Replay
    # =========================================================================

    async def replay_action(self, action_id: str) -> ReplayResult:
        """Replay a single action from the audit trail."""
        response = await self._request("POST", f"/v1/audit/{action_id}/replay")
        if response.status_code == 200:
            return ReplayResult.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Audit record not found: {action_id}")
        elif response.status_code == 422:
            raise HttpError(422, "No stored payload available for replay")
        else:
            raise HttpError(response.status_code, "Failed to replay action")

    async def replay_audit(self, query: ReplayQuery | None = None) -> ReplaySummary:
        """Bulk replay actions from the audit trail."""
        params = query.to_params() if query else {}
        response = await self._request("POST", "/v1/audit/replay", params=params)
        if response.status_code == 200:
            return ReplaySummary.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to replay audit")

    # =========================================================================
    # Provider Health
    # =========================================================================

    async def list_provider_health(self) -> ListProviderHealthResponse:
        """List health and metrics for all providers."""
        response = await self._request("GET", "/v1/providers/health")
        if response.status_code == 200:
            return ListProviderHealthResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list provider health")

    # =========================================================================
    # WASM Plugins
    # =========================================================================

    async def list_plugins(self) -> "ListPluginsResponse":
        """List all registered WASM plugins."""
        response = await self._request("GET", "/v1/plugins")
        if response.status_code == 200:
            return ListPluginsResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list plugins")

    async def register_plugin(self, req: "RegisterPluginRequest") -> "WasmPlugin":
        """Register a new WASM plugin."""
        response = await self._request("POST", "/v1/plugins", json=req.to_dict())
        if response.status_code in (200, 201):
            return WasmPlugin.from_dict(response.json())
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    async def get_plugin(self, name: str) -> Optional["WasmPlugin"]:
        """Get details of a registered WASM plugin."""
        response = await self._request("GET", f"/v1/plugins/{name}")
        if response.status_code == 200:
            return WasmPlugin.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get plugin")

    async def delete_plugin(self, name: str) -> None:
        """Unregister (delete) a WASM plugin."""
        response = await self._request("DELETE", f"/v1/plugins/{name}")
        if response.status_code == 204:
            return
        elif response.status_code == 404:
            raise HttpError(404, f"Plugin not found: {name}")
        else:
            raise HttpError(response.status_code, "Failed to delete plugin")

    async def invoke_plugin(
        self, name: str, req: "PluginInvocationRequest"
    ) -> "PluginInvocationResponse":
        """Test-invoke a WASM plugin."""
        response = await self._request("POST", f"/v1/plugins/{name}/invoke", json=req.to_dict())
        if response.status_code == 200:
            return PluginInvocationResponse.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Plugin not found: {name}")
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    # =========================================================================
    # Compliance (SOC2/HIPAA)
    # =========================================================================

    async def get_compliance_status(self) -> ComplianceStatus:
        """Get the current compliance configuration status."""
        response = await self._request("GET", "/v1/compliance/status")
        if response.status_code == 200:
            return ComplianceStatus.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to get compliance status")

    async def verify_audit_chain(self, req: "VerifyHashChainRequest") -> HashChainVerification:
        """Verify the integrity of the audit hash chain for a namespace/tenant pair."""
        response = await self._request("POST", "/v1/audit/verify", json=req.to_dict())
        if response.status_code == 200:
            return HashChainVerification.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to verify audit chain")

    # =========================================================================
    # Chains
    # =========================================================================

    async def list_chains(self, *, status: str | None = None) -> ListChainsResponse:
        """List chain executions in the authenticated context, optionally filtered by status."""
        params: dict[str, Any] = {}
        if status is not None:
            params["status"] = status
        response = await self._request("GET", "/v1/chains", params=params)
        if response.status_code == 200:
            return ListChainsResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list chains")

    async def get_chain(self, chain_id: str) -> ChainDetailResponse | None:
        """Get full details of a chain execution."""
        response = await self._request(
            "GET",
            f"/v1/chains/{chain_id}",
            params={},
        )
        if response.status_code == 200:
            return ChainDetailResponse.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get chain")

    async def cancel_chain(
        self, chain_id: str, *, reason: str | None = None, cancelled_by: str | None = None
    ) -> ChainDetailResponse:
        """Cancel a running chain execution."""
        body: dict[str, Any] = {}
        if reason is not None:
            body["reason"] = reason
        if cancelled_by is not None:
            body["cancelled_by"] = cancelled_by
        response = await self._request("POST", f"/v1/chains/{chain_id}/cancel", json=body)
        if response.status_code == 200:
            return ChainDetailResponse.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Chain not found: {chain_id}")
        elif response.status_code == 409:
            raise HttpError(409, "Chain is not running")
        else:
            raise HttpError(response.status_code, "Failed to cancel chain")

    async def get_chain_dag(self, chain_id: str) -> DagResponse:
        """Get the DAG representation for a running chain instance."""
        response = await self._request(
            "GET",
            f"/v1/chains/{chain_id}/dag",
            params={},
        )
        if response.status_code == 200:
            return DagResponse.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Chain not found: {chain_id}")
        else:
            raise HttpError(response.status_code, "Failed to get chain DAG")

    async def get_chain_definition_dag(self, name: str) -> DagResponse:
        """Get the DAG representation for a chain definition (config only)."""
        response = await self._request(
            "GET",
            f"/v1/chains/definitions/{name}/dag",
        )
        if response.status_code == 200:
            return DagResponse.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Chain definition not found: {name}")
        else:
            raise HttpError(response.status_code, "Failed to get chain definition DAG")

    async def get_chain_history(self, chain_id: str) -> ChainHistoryResponse:
        """Get the retry history for a chain execution."""
        response = await self._request(
            "GET",
            f"/v1/chains/{chain_id}/history",
            params={},
        )
        if response.status_code == 200:
            return ChainHistoryResponse.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Chain not found: {chain_id}")
        else:
            raise HttpError(response.status_code, "Failed to get chain history")

    # =========================================================================
    # DLQ (Dead-Letter Queue)
    # =========================================================================

    async def dlq_entries(
        self, *, cursor: str | None = None, limit: int = 50, include_resolved: bool = False
    ) -> DlqPageResponse:
        """Read a bounded page; follow next_cursor even if entries is empty."""
        params: dict[str, Any] = {"limit": limit, "include_resolved": str(include_resolved).lower()}
        if cursor is not None:
            params["cursor"] = cursor
        response = await self._request("GET", "/v1/dlq/entries", params=params)
        if response.status_code != 200:
            raise HttpError(response.status_code, response.text)
        return DlqPageResponse.from_dict(response.json())

    async def dlq_entry(self, entry_id: str) -> DlqRecord:
        """Inspect retained input and replay receipts."""
        response = await self._request("GET", _dlq_path(entry_id))
        if response.status_code != 200:
            raise HttpError(response.status_code, response.text)
        return DlqRecord.from_dict(response.json())

    async def dlq_claim(
        self, entry_id: str, request_id: str, *, lease_seconds: int = 60
    ) -> DlqClaimResponse:
        """Reuse request_id when recovering a lost claim response."""
        response = await self._request(
            "POST",
            _dlq_path(entry_id) + "/claim",
            json={"request_id": request_id, "lease_seconds": lease_seconds},
        )
        if response.status_code != 200:
            raise HttpError(response.status_code, response.text)
        return DlqClaimResponse.from_dict(response.json())

    async def dlq_replay(
        self, entry_id: str, claim_token: str, *, permits: list[PermitReference] | None = None
    ) -> DlqRecord:
        """Use current dispatch admission; inspect/reconcile uncertain attempts."""
        response = await self._request(
            "POST",
            _dlq_path(entry_id) + "/replay",
            json={"claim_token": claim_token},
            extra_headers=_permit_headers(permits),
        )
        if response.status_code != 200:
            raise HttpError(response.status_code, response.text)
        return DlqRecord.from_dict(response.json())

    async def dlq_acknowledge(self, entry_id: str, claim_token: str, receipt: str) -> DlqRecord:
        """Record resolution evidence, preserving retained input."""
        response = await self._request(
            "POST",
            _dlq_path(entry_id) + "/acknowledge",
            json={"claim_token": claim_token, "receipt": receipt},
        )
        if response.status_code != 200:
            raise HttpError(response.status_code, response.text)
        return DlqRecord.from_dict(response.json())

    async def dlq_discard(self, entry_id: str, claim_token: str, reason: str) -> DlqRecord:
        """Explicitly discard a claimed entry with a reason."""
        response = await self._request(
            "POST",
            _dlq_path(entry_id) + "/discard",
            json={"claim_token": claim_token, "reason": reason},
        )
        if response.status_code != 200:
            raise HttpError(response.status_code, response.text)
        return DlqRecord.from_dict(response.json())

    async def dlq_resolve(
        self,
        entry_id: str,
        attempt_id: str,
        resolution: Literal["acknowledged", "discarded"],
        evidence: str,
    ) -> DlqRecord:
        """Record independent reconciliation evidence; never dispatch."""
        response = await self._request(
            "POST",
            _dlq_path(entry_id) + "/resolve",
            json={"attempt_id": attempt_id, "resolution": resolution, "evidence": evidence},
        )
        if response.status_code != 200:
            raise HttpError(response.status_code, response.text)
        return DlqRecord.from_dict(response.json())

    async def dlq_stats(self) -> DlqStatsResponse:
        """Get dead-letter queue statistics."""
        response = await self._request("GET", "/v1/dlq/stats")
        if response.status_code == 200:
            return DlqStatsResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to get DLQ stats")

    async def dlq_drain(self) -> DlqDrainResponse:
        """Legacy endpoint: current servers return 410. Use explicit recovery."""
        response = await self._request("POST", "/v1/dlq/drain")
        if response.status_code == 200:
            return DlqDrainResponse.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, "Dead-letter queue is not enabled")
        else:
            raise HttpError(response.status_code, "Failed to drain DLQ")

    # =========================================================================
    # Analytics
    # =========================================================================

    async def query_analytics(
        self,
        metric: str,
        *,
        provider: str | None = None,
        action_type: str | None = None,
        outcome: str | None = None,
        interval: str | None = None,
        from_time: str | None = None,
        to_time: str | None = None,
        group_by: str | None = None,
        top_n: int | None = None,
    ) -> "AnalyticsResponse":
        """Query analytics data.

        Args:
            metric: The metric to query (required). One of "volume",
                "outcome_breakdown", "top_action_types", "latency", "error_rate".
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

        Returns:
            Analytics response with time-series buckets and/or top entries.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        params: dict[str, str] = {"metric": metric}

        if provider is not None:
            params["provider"] = provider
        if action_type is not None:
            params["action_type"] = action_type
        if outcome is not None:
            params["outcome"] = outcome
        if interval is not None:
            params["interval"] = interval
        if from_time is not None:
            params["from"] = from_time
        if to_time is not None:
            params["to"] = to_time
        if group_by is not None:
            params["group_by"] = group_by
        if top_n is not None:
            params["top_n"] = str(top_n)

        response = await self._request("GET", "/v1/analytics", params=params)

        if response.status_code == 200:
            return AnalyticsResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to query analytics")

    # =========================================================================
    # Rule Coverage
    # =========================================================================

    async def rules_coverage(self, query: CoverageQuery | None = None) -> CoverageReport:
        """Analyze rule coverage by querying the server's aggregation endpoint.

        The server groups audit records by
        ``(namespace, tenant, provider, action_type, matched_rule)`` and
        cross-references the result with the currently-loaded rule set.
        No raw audit records are transferred over the wire.

        Args:
            query: Optional coverage query parameters.

        Returns:
            A CoverageReport with per-combination coverage statistics.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        params: dict[str, str] = {}
        if query is not None:
            if query.from_time is not None:
                params["from"] = query.from_time
            if query.to_time is not None:
                params["to"] = query.to_time

        response = await self._request("GET", "/v1/rules/coverage", params=params)

        if response.status_code == 200:
            return CoverageReport.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to get rule coverage")

    # =========================================================================
    # Subscribe (SSE)
    # =========================================================================

    async def subscribe(
        self, entity_type: str, entity_id: str, *, include_history: bool = True
    ) -> AsyncIterator[SseEvent]:
        """Subscribe to events for a specific entity via SSE.

        Opens a streaming connection to ``GET /v1/subscribe/{entity_type}/{entity_id}``
        and yields parsed SSE events as they arrive.

        Args:
            entity_type: One of "chain", "group", or "action".
            entity_id: The entity identifier to subscribe to.
            include_history: Emit catch-up events for current state (default: True).

        Yields:
            Parsed SseEvent objects.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        params: dict[str, Any] = {"include_history": str(include_history).lower()}

        url = f"{self.base_url}/v1/subscribe/{entity_type}/{entity_id}"
        headers = self._headers()
        headers["Accept"] = "text/event-stream"
        headers.pop("Content-Type", None)

        try:
            async with self._client.stream("GET", url, params=params, headers=headers) as response:
                if response.status_code != 200:
                    await response.aread()
                    raise HttpError(response.status_code, "Failed to subscribe")
                async for event in _async_parse_sse_stream(response.aiter_lines()):
                    yield event
        except httpx.ConnectError as e:
            raise ConnectionError(str(e)) from e
        except httpx.TimeoutException as e:
            raise ConnectionError(f"Request timed out: {e}") from e

    # =========================================================================
    # Stream (SSE)
    # =========================================================================

    async def stream(
        self,
        *,
        action_type: str | None = None,
        outcome: str | None = None,
        event_type: str | None = None,
        chain_id: str | None = None,
        group_id: str | None = None,
        action_id: str | None = None,
        last_event_id: str | None = None,
    ) -> AsyncIterator[SseEvent]:
        """Subscribe to the real-time event stream via SSE.

        Opens a streaming connection to ``GET /v1/stream`` and yields parsed
        SSE events as they arrive. All parameters are optional filters.

        Args:
            action_type: Filter events by action type.
            outcome: Filter events by outcome category.
            event_type: Filter events by stream event type.
            chain_id: Filter events by chain ID.
            group_id: Filter events by group ID.
            action_id: Filter events by action ID.
            last_event_id: Reconnection token; replays missed events from this ID.

        Yields:
            Parsed SseEvent objects.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        params: dict[str, Any] = {}

        if action_type is not None:
            params["action_type"] = action_type
        if outcome is not None:
            params["outcome"] = outcome
        if event_type is not None:
            params["event_type"] = event_type
        if chain_id is not None:
            params["chain_id"] = chain_id
        if group_id is not None:
            params["group_id"] = group_id
        if action_id is not None:
            params["action_id"] = action_id

        url = f"{self.base_url}/v1/stream"
        headers = self._headers()
        headers["Accept"] = "text/event-stream"
        headers.pop("Content-Type", None)
        if last_event_id is not None:
            headers["Last-Event-ID"] = last_event_id

        try:
            async with self._client.stream("GET", url, params=params, headers=headers) as response:
                if response.status_code != 200:
                    await response.aread()
                    raise HttpError(response.status_code, "Failed to open stream")
                async for event in _async_parse_sse_stream(response.aiter_lines()):
                    yield event
        except httpx.ConnectError as e:
            raise ConnectionError(str(e)) from e
        except httpx.TimeoutException as e:
            raise ConnectionError(f"Request timed out: {e}") from e


async def _async_parse_sse_stream(aiter_lines: AsyncIterator[str]) -> AsyncIterator[SseEvent]:
    """Parse a text/event-stream from an async line iterator into SseEvent objects.

    This is the async equivalent of ``_parse_sse_stream``.

    Args:
        aiter_lines: An async iterator of lines from the SSE stream.

    Yields:
        Parsed SseEvent objects.
    """
    import json as _json

    event_type: str | None = None
    event_id: str | None = None
    data_parts: list[str] = []

    async for line in aiter_lines:
        if line.startswith(":"):
            continue
        if line == "":
            if data_parts:
                raw_data = "\n".join(data_parts)
                try:
                    parsed = _json.loads(raw_data)
                except (_json.JSONDecodeError, ValueError):
                    parsed = raw_data
                yield SseEvent(event=event_type, id=event_id, data=parsed)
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
