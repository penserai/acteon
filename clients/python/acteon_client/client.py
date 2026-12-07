"""HTTP client for the Acteon action gateway."""

import json
from typing import Any, NoReturn
from urllib.parse import quote

import httpx

from .a2a import _A2AClientMixin
from .agent_services import _AgentServicesMixin
from .bus import _BusClientMixin
from .client_async import AsyncActeonClient as AsyncActeonClient
from .client_sync_observability import _SyncObservabilityMixin
from .client_sync_policies import _SyncPoliciesMixin
from .errors import ApiError, ConnectionError, HttpError
from .governance import _GovernanceMixin
from .models import (
    Action,
    ActionOutcome,
    AuditPage,
    AuditQuery,
    AuditRecord,
    BatchResult,
    CredentialIdentity,
    EvaluateRulesRequest,
    EvaluateRulesResponse,
    PermitReference,
    ReloadResult,
    ReplayQuery,
    ReplayResult,
    ReplaySummary,
    RuleInfo,
    SigningKeysResponse,
)
from .platform import _PlatformMixin
from .platform_catalog import PlatformOperation
from .queues import _QueuesClientMixin
from .workflows import _WorkflowsClientMixin
from .workforce import _WorkforceMixin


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


class ActeonClient(
    _SyncPoliciesMixin,
    _SyncObservabilityMixin,
    _AgentServicesMixin,
    _WorkforceMixin,
    _GovernanceMixin,
    _PlatformMixin,
    _A2AClientMixin,
    _BusClientMixin,
    _QueuesClientMixin,
    _WorkflowsClientMixin,
):
    """HTTP client for the Acteon action gateway.

    Example:
        >>> client = ActeonClient("http://localhost:8080")
        >>> if client.health():
        ...     action = Action(
        ...         provider="email",
        ...         action_type="send_notification",
        ...         payload={"to": "user@example.com", "subject": "Hello"},
        ...     )
        ...     outcome = client.dispatch(action)
        ...     print(f"Outcome: {outcome.outcome_type}")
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
        """Create a new Acteon client.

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
        self._client = httpx.Client(timeout=timeout, verify=verify, cert=cert)

    def __enter__(self) -> "ActeonClient":
        return self

    def __exit__(self, *args: object) -> None:
        self.close()

    def close(self) -> None:
        """Close the HTTP client."""
        self._client.close()

    def _headers(self) -> dict[str, str]:
        """Get request headers."""
        headers = {"Content-Type": "application/json"}
        if self.api_key:
            headers["Authorization"] = f"Bearer {self.api_key}"
        return headers

    def _request(
        self,
        method: str,
        path: str,
        *,
        json: dict[str, Any] | list[dict[str, Any]] | None = None,
        params: dict[str, Any] | None = None,
        extra_headers: dict[str, str] | None = None,
        skip_auth: bool = False,
    ) -> httpx.Response:
        """Make an HTTP request.

        ``extra_headers`` are merged on top of the auth headers (caller
        overrides win). ``skip_auth=True`` suppresses the
        ``Authorization`` / API-key headers — used by A2A's unauthenticated
        ``.well-known/agent.json`` discovery endpoint.
        """
        url = f"{self.base_url}{path}"
        headers = {"Content-Type": "application/json"} if skip_auth else self._headers()
        if extra_headers:
            headers.update(extra_headers)
        try:
            response = self._client.request(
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

    # =========================================================================
    # Health
    # =========================================================================

    def identity(self) -> CredentialIdentity:
        """Inspect this credential's stable principal binding."""
        return CredentialIdentity.from_dict(self.platform_request(PlatformOperation.AUTH_IDENTITY))

    def health(self) -> bool:
        """Check if the server is healthy.

        Returns:
            True if the server is healthy, False otherwise.
        """
        try:
            response = self._request("GET", "/health")
            return response.status_code == 200
        except ConnectionError:
            return False

    # =========================================================================
    # Signing key discovery (JWKS-style)
    # =========================================================================

    def fetch_signing_keys(self) -> SigningKeysResponse:
        """Fetch the server's active signing keyring.

        Calls ``GET /.well-known/acteon-signing-keys``, a public,
        unauthenticated endpoint that publishes the public half of
        every ``(signer_id, kid)`` pair the server will accept
        signatures from. Callers use this to:

        - verify dispatched actions independently without pinning
          public keys at deploy time, or
        - detect a rotation in progress (a signer with more than one
          entry in the response means the operator is staging a
          rotation and the client should start sending the new
          ``kid``).

        Returns an empty ``keys`` list when signing is disabled on
        the server.

        Raises:
            ConnectionError: If unable to connect or the server
                returned a malformed (non-JSON) body under a 200
                status — which can happen when a proxy or
                waiting-room page intercepts the request.
            HttpError: If the server returns a non-200 status.
        """
        response = self._request("GET", "/.well-known/acteon-signing-keys")
        if response.status_code != 200:
            raise HttpError(response.status_code, "Failed to fetch signing keys")
        try:
            return SigningKeysResponse.from_dict(response.json())
        except ValueError as e:
            # httpx raises JSONDecodeError (a ValueError subclass)
            # when the 200 body isn't JSON. Rewrap so callers get a
            # typed "malformed response" signal instead of a raw
            # JSON decode error.
            raise ConnectionError(f"malformed signing keys response: {e}") from e

    # =========================================================================
    # Action Dispatch
    # =========================================================================

    def dispatch(
        self, action: Action, *, dry_run: bool = False, permits: list[PermitReference] | None = None
    ) -> ActionOutcome:
        """Dispatch a single action.

        Args:
            action: The action to dispatch.
            dry_run: When True, evaluates rules without executing the action.
            permits: Explicit references to permits already issued to the caller.

        Returns:
            The outcome of the action.

        Raises:
            ConnectionError: If unable to connect to the server.
            ApiError: If the server returns an API error.
            HttpError: If dispatch is refused with an HTTP error.
        """
        params: dict[str, Any] | None = {"dry_run": "true"} if dry_run else None
        response = self._request(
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

    def dispatch_dry_run(self, action: Action) -> ActionOutcome:
        """Dispatch a single action in dry-run mode.

        Rules are evaluated but the action is not executed and no state is mutated.

        Args:
            action: The action to evaluate.

        Returns:
            A DryRun outcome describing what would happen.

        Raises:
            ConnectionError: If unable to connect to the server.
            ApiError: If the server returns an API error.
            HttpError: If dispatch is refused with an HTTP error.
        """
        return self.dispatch(action, dry_run=True)

    def dispatch_batch(
        self,
        actions: list[Action],
        *,
        dry_run: bool = False,
        permits: list[PermitReference] | None = None,
    ) -> list[BatchResult]:
        """Dispatch multiple actions in a single request.

        Args:
            actions: List of actions to dispatch.
            dry_run: When True, evaluates rules without executing any actions.
            permits: Permit references applied to every action in the batch.

        Returns:
            List of results, one per action.

        Raises:
            ConnectionError: If unable to connect to the server.
            ApiError: If the server returns a batch-level API error.
            HttpError: If the batch is refused with an HTTP error.
        """
        params: dict[str, Any] | None = {"dry_run": "true"} if dry_run else None
        response = self._request(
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

    def dispatch_batch_dry_run(self, actions: list[Action]) -> list[BatchResult]:
        """Dispatch multiple actions in dry-run mode.

        Rules are evaluated for each action but none are executed and no state is mutated.

        Args:
            actions: List of actions to evaluate.

        Returns:
            List of DryRun results, one per action.

        Raises:
            ConnectionError: If unable to connect to the server.
            ApiError: If the server returns a batch-level API error.
            HttpError: If the batch is refused with an HTTP error.
        """
        return self.dispatch_batch(actions, dry_run=True)

    # =========================================================================
    # Rules Management
    # =========================================================================

    def list_rules(self) -> list[RuleInfo]:
        """List all loaded rules.

        Returns:
            List of rule information.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        response = self._request("GET", "/v1/rules")

        if response.status_code == 200:
            return [RuleInfo.from_dict(r) for r in response.json()]
        else:
            raise HttpError(response.status_code, "Failed to list rules")

    def reload_rules(self) -> ReloadResult:
        """Reload rules from the configured directory.

        Returns:
            Result indicating how many rules were loaded.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        response = self._request("POST", "/v1/rules/reload")

        if response.status_code == 200:
            return ReloadResult.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to reload rules")

    def set_rule_enabled(self, rule_name: str, enabled: bool) -> None:
        """Enable or disable a specific rule.

        Args:
            rule_name: Name of the rule to modify.
            enabled: Whether to enable or disable the rule.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        response = self._request(
            "PUT",
            f"/v1/rules/{rule_name}/enabled",
            json={"enabled": enabled},
        )

        if response.status_code != 200:
            raise HttpError(response.status_code, "Failed to set rule enabled")

    def evaluate_rules(self, request: EvaluateRulesRequest) -> EvaluateRulesResponse:
        """Evaluate rules against a test action without dispatching.

        This is the Rule Playground endpoint. It evaluates all matching rules
        against the provided action parameters and returns a detailed trace
        of each rule evaluation.

        Args:
            request: The evaluation request with action parameters.

        Returns:
            Detailed evaluation response with verdict, trace, and context.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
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

        response = self._request("POST", "/v1/rules/evaluate", json=body)

        if response.status_code == 200:
            return EvaluateRulesResponse.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to evaluate rules")

    # =========================================================================
    # Audit Trail
    # =========================================================================

    def query_audit(self, query: AuditQuery | None = None) -> AuditPage:
        """Query audit records.

        Args:
            query: Optional query parameters.

        Returns:
            Paginated audit results.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        params = query.to_params() if query else {}
        response = self._request("GET", "/v1/audit", params=params)

        if response.status_code == 200:
            return AuditPage.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to query audit")

    def get_audit_record(self, action_id: str) -> AuditRecord | None:
        """Get a specific audit record by action ID.

        Args:
            action_id: The action ID to look up.

        Returns:
            The audit record, or None if not found.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error (other than 404).
        """
        response = self._request("GET", f"/v1/audit/{action_id}")

        if response.status_code == 200:
            return AuditRecord.from_dict(response.json())
        elif response.status_code == 404:
            return None
        else:
            raise HttpError(response.status_code, "Failed to get audit record")

    # =========================================================================
    # Audit Replay
    # =========================================================================

    def replay_action(self, action_id: str) -> ReplayResult:
        """Replay a single action from the audit trail by its action ID.

        Args:
            action_id: The action ID to replay.

        Returns:
            The replay result with new action ID.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the audit record is not found (404) or has no payload (422).
        """
        response = self._request("POST", f"/v1/audit/{action_id}/replay")

        if response.status_code == 200:
            return ReplayResult.from_dict(response.json())
        elif response.status_code == 404:
            raise HttpError(404, f"Audit record not found: {action_id}")
        elif response.status_code == 422:
            raise HttpError(422, "No stored payload available for replay")
        else:
            raise HttpError(response.status_code, "Failed to replay action")

    def replay_audit(self, query: ReplayQuery | None = None) -> ReplaySummary:
        """Bulk replay actions from the audit trail matching the given query.

        Args:
            query: Optional query parameters to filter which records to replay.

        Returns:
            Summary of the replay operation.

        Raises:
            ConnectionError: If unable to connect to the server.
            HttpError: If the server returns an error.
        """
        params = query.to_params() if query else {}
        response = self._request("POST", "/v1/audit/replay", params=params)

        if response.status_code == 200:
            return ReplaySummary.from_dict(response.json())
        else:
            raise HttpError(response.status_code, "Failed to replay audit")
