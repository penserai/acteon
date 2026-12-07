"""HTTP client for the Acteon action gateway."""

import json
from collections.abc import Iterator
from typing import TYPE_CHECKING, Any, Literal, NoReturn, Optional
from urllib.parse import quote

import httpx

from .dlq import DlqClaimResponse, DlqPageResponse, DlqRecord
from .errors import ApiError, ConnectionError, HttpError
from .models import (
    AnalyticsResponse,
    ChainDetailResponse,
    ChainHistoryResponse,
    ComplianceStatus,
    CoverageQuery,
    CoverageReport,
    DagResponse,
    DlqDrainResponse,
    DlqStatsResponse,
    HashChainVerification,
    ListChainsResponse,
    ListPluginsResponse,
    ListProviderHealthResponse,
    ListSwarmRunsResponse,
    PermitReference,
    PluginInvocationRequest,
    PluginInvocationResponse,
    RegisterPluginRequest,
    SseEvent,
    SwarmRunFilter,
    SwarmRunSnapshot,
    VerifyHashChainRequest,
    WasmPlugin,
    _parse_sse_stream,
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


class _SyncObservabilityMixin:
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
    # Provider Health
    # =========================================================================

    def list_provider_health(self) -> ListProviderHealthResponse:
        """List health and metrics for all providers.

        Returns:
            Health status and metrics for all registered providers.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        response = self._request("GET", "/v1/providers/health")

        if response.status_code == 200:
            return ListProviderHealthResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list provider health")

    # =========================================================================
    # WASM Plugins
    # =========================================================================

    def list_plugins(self) -> "ListPluginsResponse":
        """List all registered WASM plugins.

        Returns:
            List of registered plugins.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        response = self._request("GET", "/v1/plugins")

        if response.status_code == 200:
            return ListPluginsResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list plugins")

    def register_plugin(self, req: "RegisterPluginRequest") -> "WasmPlugin":
        """Register a new WASM plugin.

        Args:
            req: The plugin registration request.

        Returns:
            The registered plugin.

        Raises:
            ConnectionError: If unable to connect to the server.
            ApiError: If the server returns a validation error.
        """
        response = self._request("POST", "/v1/plugins", json=req.to_dict())

        if response.status_code in (200, 201):
            return WasmPlugin.from_dict(response.json())
        else:
            data = response.json()
            raise ApiError(
                code=data.get("code", "UNKNOWN"),
                message=data.get("message", "Unknown error"),
                retryable=data.get("retryable", False),
            )

    def get_plugin(self, name: str) -> Optional["WasmPlugin"]:
        """Get details of a registered WASM plugin.

        Args:
            name: The plugin name.

        Returns:
            The plugin details, or None if not found.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error (other than 404).
        """
        response = self._request("GET", f"/v1/plugins/{name}")

        if response.status_code == 200:
            return WasmPlugin.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get plugin")

    def delete_plugin(self, name: str) -> None:
        """Unregister (delete) a WASM plugin.

        Args:
            name: The plugin name.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the plugin is not found (404).
        """
        response = self._request("DELETE", f"/v1/plugins/{name}")

        if response.status_code == 204:
            return
        elif response.status_code == 404:
            raise HttpError(404, f"Plugin not found: {name}")
        else:
            raise HttpError(response.status_code, "Failed to delete plugin")

    def invoke_plugin(
        self, name: str, req: "PluginInvocationRequest"
    ) -> "PluginInvocationResponse":
        """Test-invoke a WASM plugin.

        Args:
            name: The plugin name.
            req: The invocation request with input data.

        Returns:
            The invocation response with verdict and optional metadata.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the plugin is not found (404).
            ApiError: If the server returns a validation error.
        """
        response = self._request("POST", f"/v1/plugins/{name}/invoke", json=req.to_dict())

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

    def get_compliance_status(self) -> ComplianceStatus:
        """Get the current compliance configuration status.

        Returns:
            The current compliance mode and settings.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: On non-200 responses.
        """
        response = self._request("GET", "/v1/compliance/status")
        if response.status_code == 200:
            return ComplianceStatus.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to get compliance status")

    def verify_audit_chain(self, req: "VerifyHashChainRequest") -> HashChainVerification:
        """Verify the integrity of the audit hash chain for a namespace/tenant pair.

        Args:
            req: The verification request specifying
                optional time range.

        Returns:
            The verification result indicating chain validity.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: On non-200 responses.
        """
        response = self._request("POST", "/v1/audit/verify", json=req.to_dict())
        if response.status_code == 200:
            return HashChainVerification.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to verify audit chain")

    # =========================================================================
    # Chains
    # =========================================================================

    def list_chains(self, *, status: str | None = None) -> ListChainsResponse:
        """List chain executions in the authenticated context, optionally filtered by status.

        Args:
            status: Optional status filter (running, completed, failed, cancelled, timed_out).

        Returns:
            List of chain execution summaries.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        params: dict[str, Any] = {}
        if status is not None:
            params["status"] = status
        response = self._request("GET", "/v1/chains", params=params)

        if response.status_code == 200:
            return ListChainsResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to list chains")

    def get_chain(self, chain_id: str) -> ChainDetailResponse | None:
        """Get full details of a chain execution.

        Args:
            chain_id: The chain execution ID.

        Returns:
            The chain detail response, or None if not found.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error (other than 404).
        """
        response = self._request(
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

    def cancel_chain(
        self, chain_id: str, *, reason: str | None = None, cancelled_by: str | None = None
    ) -> ChainDetailResponse:
        """Cancel a running chain execution.

        Args:
            chain_id: The chain execution ID.
            reason: Optional reason for cancellation.
            cancelled_by: Optional identifier of who cancelled the chain.

        Returns:
            The updated chain detail response.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the chain is not found (404) or already finished (409).
        """
        body: dict[str, Any] = {}
        if reason is not None:
            body["reason"] = reason
        if cancelled_by is not None:
            body["cancelled_by"] = cancelled_by

        response = self._request("POST", f"/v1/chains/{chain_id}/cancel", json=body)

        if response.status_code == 200:
            return ChainDetailResponse.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Chain not found: {chain_id}")
        elif response.status_code == 409:
            raise HttpError(409, "Chain is not running")
        else:
            raise HttpError(response.status_code, "Failed to cancel chain")

    def get_chain_dag(self, chain_id: str) -> DagResponse:
        """Get the DAG representation for a running chain instance.

        Args:
            chain_id: The chain execution ID.

        Returns:
            The DAG response with nodes, edges, and execution path.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the chain is not found (404) or server returns an error.
        """
        response = self._request(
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

    def get_chain_definition_dag(self, name: str) -> DagResponse:
        """Get the DAG representation for a chain definition (config only).

        Args:
            name: The chain configuration name.

        Returns:
            The DAG response with nodes and edges (no runtime state).

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the definition is not found (404) or server returns an error.
        """
        response = self._request(
            "GET",
            f"/v1/chains/definitions/{name}/dag",
        )

        if response.status_code == 200:
            return DagResponse.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Chain definition not found: {name}")
        else:
            raise HttpError(response.status_code, "Failed to get chain definition DAG")

    def get_chain_history(self, chain_id: str) -> ChainHistoryResponse:
        """Get the retry history for a chain execution.

        Args:
            chain_id: The chain execution ID.

        Returns:
            The chain history response with per-step attempt details.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the chain is not found (404) or server returns an error.
        """
        response = self._request(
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

    def dlq_entries(
        self, *, cursor: str | None = None, limit: int = 50, include_resolved: bool = False
    ) -> DlqPageResponse:
        """Read a bounded page; follow next_cursor even if entries is empty."""
        params: dict[str, Any] = {"limit": limit, "include_resolved": str(include_resolved).lower()}
        if cursor is not None:
            params["cursor"] = cursor
        response = self._request("GET", "/v1/dlq/entries", params=params)
        if response.status_code != 200:
            raise HttpError(response.status_code, response.text)
        return DlqPageResponse.from_dict(response.json())

    def dlq_entry(self, entry_id: str) -> DlqRecord:
        """Inspect retained input and replay receipts."""
        response = self._request("GET", _dlq_path(entry_id))
        if response.status_code != 200:
            raise HttpError(response.status_code, response.text)
        return DlqRecord.from_dict(response.json())

    def dlq_claim(
        self, entry_id: str, request_id: str, *, lease_seconds: int = 60
    ) -> DlqClaimResponse:
        """Reuse request_id when recovering a lost claim response."""
        response = self._request(
            "POST",
            _dlq_path(entry_id) + "/claim",
            json={"request_id": request_id, "lease_seconds": lease_seconds},
        )
        if response.status_code != 200:
            raise HttpError(response.status_code, response.text)
        return DlqClaimResponse.from_dict(response.json())

    def dlq_replay(
        self, entry_id: str, claim_token: str, *, permits: list[PermitReference] | None = None
    ) -> DlqRecord:
        """Use current dispatch admission; inspect/reconcile uncertain attempts."""
        response = self._request(
            "POST",
            _dlq_path(entry_id) + "/replay",
            json={"claim_token": claim_token},
            extra_headers=_permit_headers(permits),
        )
        if response.status_code != 200:
            raise HttpError(response.status_code, response.text)
        return DlqRecord.from_dict(response.json())

    def dlq_acknowledge(self, entry_id: str, claim_token: str, receipt: str) -> DlqRecord:
        """Record resolution evidence, preserving retained input."""
        response = self._request(
            "POST",
            _dlq_path(entry_id) + "/acknowledge",
            json={"claim_token": claim_token, "receipt": receipt},
        )
        if response.status_code != 200:
            raise HttpError(response.status_code, response.text)
        return DlqRecord.from_dict(response.json())

    def dlq_discard(self, entry_id: str, claim_token: str, reason: str) -> DlqRecord:
        """Explicitly discard a claimed entry with a reason."""
        response = self._request(
            "POST",
            _dlq_path(entry_id) + "/discard",
            json={"claim_token": claim_token, "reason": reason},
        )
        if response.status_code != 200:
            raise HttpError(response.status_code, response.text)
        return DlqRecord.from_dict(response.json())

    def dlq_resolve(
        self,
        entry_id: str,
        attempt_id: str,
        resolution: Literal["acknowledged", "discarded"],
        evidence: str,
    ) -> DlqRecord:
        """Record independent reconciliation evidence; never dispatch."""
        response = self._request(
            "POST",
            _dlq_path(entry_id) + "/resolve",
            json={"attempt_id": attempt_id, "resolution": resolution, "evidence": evidence},
        )
        if response.status_code != 200:
            raise HttpError(response.status_code, response.text)
        return DlqRecord.from_dict(response.json())

    def dlq_stats(self) -> DlqStatsResponse:
        """Get dead-letter queue statistics.

        Returns:
            DLQ statistics including enabled status and entry count.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        response = self._request("GET", "/v1/dlq/stats")

        if response.status_code == 200:
            return DlqStatsResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to get DLQ stats")

    def dlq_drain(self) -> DlqDrainResponse:
        """Legacy endpoint: current servers return 410. Use explicit recovery."""
        response = self._request("POST", "/v1/dlq/drain")

        if response.status_code == 200:
            return DlqDrainResponse.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, "Dead-letter queue is not enabled")
        else:
            raise HttpError(response.status_code, "Failed to drain DLQ")

    # =========================================================================
    # Analytics
    # =========================================================================

    def query_analytics(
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

        response = self._request("GET", "/v1/analytics", params=params)

        if response.status_code == 200:
            return AnalyticsResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to query analytics")

    # =========================================================================
    # Rule Coverage
    # =========================================================================

    def rules_coverage(self, query: CoverageQuery | None = None) -> CoverageReport:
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

        response = self._request("GET", "/v1/rules/coverage", params=params)

        if response.status_code == 200:
            return CoverageReport.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to get rule coverage")

    # =========================================================================
    # Subscribe (SSE)
    # =========================================================================

    def subscribe(
        self, entity_type: str, entity_id: str, *, include_history: bool = True
    ) -> Iterator[SseEvent]:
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
        # Remove Content-Type for GET streaming requests.
        headers.pop("Content-Type", None)

        try:
            with self._client.stream("GET", url, params=params, headers=headers) as response:
                if response.status_code != 200:
                    response.read()
                    raise HttpError(response.status_code, "Failed to subscribe")
                yield from _parse_sse_stream(response.iter_lines())
        except httpx.ConnectError as e:
            raise ConnectionError(str(e)) from e
        except httpx.TimeoutException as e:
            raise ConnectionError(f"Request timed out: {e}") from e

    # =========================================================================
    # Stream (SSE)
    # =========================================================================

    def stream(
        self,
        *,
        action_type: str | None = None,
        outcome: str | None = None,
        event_type: str | None = None,
        chain_id: str | None = None,
        group_id: str | None = None,
        action_id: str | None = None,
        last_event_id: str | None = None,
    ) -> Iterator[SseEvent]:
        """Subscribe to the real-time event stream via SSE.

        Opens a streaming connection to ``GET /v1/stream`` and yields parsed
        SSE events as they arrive. All parameters are optional filters.

        Args:
            action_type: Filter events by action type.
            outcome: Filter events by outcome category (e.g., executed, suppressed, failed).
            event_type: Filter events by stream event type (e.g., action_dispatched).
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
        # Remove Content-Type for GET streaming requests.
        headers.pop("Content-Type", None)
        if last_event_id is not None:
            headers["Last-Event-ID"] = last_event_id

        try:
            with self._client.stream("GET", url, params=params, headers=headers) as response:
                if response.status_code != 200:
                    response.read()
                    raise HttpError(response.status_code, "Failed to open stream")
                yield from _parse_sse_stream(response.iter_lines())
        except httpx.ConnectError as e:
            raise ConnectionError(str(e)) from e
        except httpx.TimeoutException as e:
            raise ConnectionError(f"Request timed out: {e}") from e

    # ------------------------------------------------------------------
    # Swarm runs
    # ------------------------------------------------------------------

    def list_swarm_runs(self, filter: SwarmRunFilter | None = None) -> ListSwarmRunsResponse:
        """List swarm runs tracked by the server-side registry."""
        params = filter.to_params() if filter else {}
        response = self._request("GET", "/v1/swarm/runs", params=params)
        if response.status_code == 200:
            return ListSwarmRunsResponse.from_dict(response.json())
        raise HttpError(response.status_code, "Failed to list swarm runs")

    def get_swarm_run(self, run_id: str) -> SwarmRunSnapshot | None:
        """Fetch a single swarm run snapshot. Returns ``None`` if unknown."""
        # quote() with safe="" encodes '/', '?', and '#' — otherwise a
        # maliciously crafted run_id could inject path/query segments.
        encoded = quote(run_id, safe="")
        response = self._request("GET", f"/v1/swarm/runs/{encoded}")
        if response.status_code == 200:
            return SwarmRunSnapshot.from_dict(response.json())
        if response.status_code == 404:
            return None
        raise HttpError(response.status_code, "Failed to fetch swarm run")

    def cancel_swarm_run(self, run_id: str) -> SwarmRunSnapshot | None:
        """Request cancellation of an inflight swarm run."""
        encoded = quote(run_id, safe="")
        response = self._request("POST", f"/v1/swarm/runs/{encoded}/cancel")
        if response.status_code == 200:
            return SwarmRunSnapshot.from_dict(response.json())
        if response.status_code == 404:
            return None
        raise HttpError(response.status_code, "Failed to cancel swarm run")
