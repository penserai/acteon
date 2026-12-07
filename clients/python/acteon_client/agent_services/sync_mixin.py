"""Host-owned receipts for authenticated individual-agent services."""

from __future__ import annotations

from collections.abc import Iterator
from datetime import datetime
from typing import TYPE_CHECKING, Any

import httpx

from ..a2a import _A2A_HEADERS, A2A_PROTOCOL_VERSION
from ..errors import ActeonError, HttpError
from ..models import CredentialIdentity
from .models import (
    AGENT_SOURCE_CONTEXT_HEADER,
    AgentPeerAuthorizationReceipt,
    AgentPeerCancelReceipt,
    AgentPeerContinuationReceipt,
    AgentPeerSelectionOption,
    AgentPeerSendReceipt,
    AgentServiceA2aFrame,
    AgentServiceParent,
    AgentServicePushConfig,
    AgentServicePushConfigInput,
    AgentServicePushConfigPage,
    AgentServiceReceipt,
    AgentServiceStopReceipt,
    AgentServiceTaskPage,
    AgentServiceTaskState,
    _a2a_result,
    _base,
    _challenge_id,
    _list_params,
    _list_source_headers,
    _parent_headers,
    _peer_authorization_receipt,
    _peer_cancel_receipt,
    _peer_continuation_receipt,
    _peer_options,
    _peer_receipt,
    _peer_token,
    _push_config,
    _push_input,
    _push_page,
    _push_source_headers,
    _receipt,
    _rpc_base,
    _segment,
    _source,
    _sse_data,
    _stop,
    _submission,
    _task,
    _task_page,
    _task_value,
    _unbound_peer_response,
)


class _AgentServicesMixin:
    if TYPE_CHECKING:

        def identity(self) -> CredentialIdentity: ...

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

    def agent_service_send_message(
        self, agent: str, message: dict[str, Any], *, parent: AgentServiceParent | None = None
    ) -> AgentServiceReceipt:
        """Submit once; reuse the same message ID after response loss. No automatic retry."""
        scope = (self.identity()).scope
        namespace = scope.namespace
        tenant = scope.tenant
        response = self._request(
            "POST",
            _base(agent) + "/message:send",
            json={"message": message},
            extra_headers=_parent_headers(parent),
        )
        return _receipt(response, namespace, tenant, agent)

    def agent_service_send_streaming_message(
        self, agent: str, message: dict[str, Any], *, parent: AgentServiceParent | None = None
    ) -> Iterator[AgentServiceA2aFrame]:
        """Invoke one exact governed agent using official A2A SSE."""
        message_id = message.get("messageId")
        if not isinstance(message_id, str) or not message_id:
            raise ValueError("streaming message requires messageId")
        request_id = f"stream:{message_id}"
        headers = {**self._headers(), **_parent_headers(parent), "Accept": "text/event-stream"}
        headers.pop("Content-Type", None)
        envelope = {
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "SendStreamingMessage",
            "params": {"message": message},
        }
        with self._client.stream(
            "POST",
            f"{self.base_url}{_rpc_base(agent)}",
            json=envelope,
            headers=headers,
            follow_redirects=False,
            timeout=None,
        ) as response:
            if response.status_code != 200:
                response.read()
                raise HttpError(response.status_code, response.text or "agent A2A stream failed")
            if response.headers.get("a2a-version") != A2A_PROTOCOL_VERSION:
                raise ActeonError("agent service A2A stream version missing or unsupported")
            if not response.headers.get("content-type", "").lower().startswith("text/event-stream"):
                response.read()
                raise ActeonError(response.text or "agent service did not return an A2A SSE stream")
            source = _source(response.headers.get(AGENT_SOURCE_CONTEXT_HEADER))
            for data in _sse_data(response.iter_lines()):
                yield _a2a_result(data, request_id, source)

    def agent_service_subscribe_task(
        self, receipt: AgentServiceReceipt
    ) -> Iterator[AgentServiceA2aFrame]:
        """Subscribe to one retained governed Task using official A2A SSE."""
        request_id = f"subscribe:{receipt.task_id}"
        headers = {
            **self._headers(),
            **_A2A_HEADERS,
            "Accept": "text/event-stream",
            AGENT_SOURCE_CONTEXT_HEADER: _source(receipt.source_context),
        }
        headers.pop("Content-Type", None)
        envelope = {
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "SubscribeToTask",
            "params": {"id": receipt.task_id},
        }
        with self._client.stream(
            "POST",
            f"{self.base_url}{_rpc_base(receipt.agent)}",
            json=envelope,
            headers=headers,
            follow_redirects=False,
            timeout=None,
        ) as response:
            if response.status_code != 200:
                response.read()
                raise HttpError(response.status_code, response.text or "agent A2A subscribe failed")
            if response.headers.get("a2a-version") != A2A_PROTOCOL_VERSION:
                raise ActeonError("agent service A2A stream version missing or unsupported")
            if not response.headers.get("content-type", "").lower().startswith("text/event-stream"):
                response.read()
                raise ActeonError(response.text or "agent service did not return an A2A SSE stream")
            for data in _sse_data(response.iter_lines()):
                yield _a2a_result(data, request_id, None)

    def agent_service_cancel_task(self, receipt: AgentServiceReceipt) -> dict[str, Any]:
        """Request official A2A cancellation and preserve pending finality metadata."""
        request_id = f"cancel:{receipt.task_id}"
        response = self._client.post(
            f"{self.base_url}{_rpc_base(receipt.agent)}",
            json={
                "jsonrpc": "2.0",
                "id": request_id,
                "method": "CancelTask",
                "params": {"id": receipt.task_id},
            },
            headers={
                **self._headers(),
                **_A2A_HEADERS,
                AGENT_SOURCE_CONTEXT_HEADER: _source(receipt.source_context),
            },
            follow_redirects=False,
        )
        if response.status_code != 200:
            raise HttpError(response.status_code, response.text)
        if response.headers.get("a2a-version") != A2A_PROTOCOL_VERSION:
            raise ActeonError("agent service A2A response version missing or unsupported")
        task = _a2a_result(response.text, request_id, None).result
        if task.get("id") != receipt.task_id or not isinstance(task.get("status"), dict):
            raise ActeonError("agent service A2A cancellation task identity mismatch")
        return task

    def agent_service_list_tasks(
        self,
        agent: str,
        *,
        source: AgentServiceReceipt | None = None,
        context_id: str | None = None,
        status: AgentServiceTaskState | None = None,
        page_size: int | None = None,
        page_token: str | None = None,
        history_length: int | None = None,
        status_timestamp_after: datetime | None = None,
        include_artifacts: bool = False,
    ) -> AgentServiceTaskPage:
        """List Tasks visible to the current source through the exact agent."""
        scope = (self.identity()).scope
        namespace = scope.namespace
        tenant = scope.tenant
        request_id = f"list:{agent}"
        params = _list_params(
            context_id=context_id,
            status=status,
            page_size=page_size,
            page_token=page_token,
            history_length=history_length,
            status_timestamp_after=status_timestamp_after,
            include_artifacts=include_artifacts,
        )
        response = self._client.post(
            f"{self.base_url}{_rpc_base(agent)}",
            json={
                "jsonrpc": "2.0",
                "id": request_id,
                "method": "ListTasks",
                "params": params,
            },
            headers={
                **self._headers(),
                **_list_source_headers(namespace, tenant, agent, source),
            },
            follow_redirects=False,
        )
        if response.status_code != 200:
            raise HttpError(response.status_code, response.text)
        if response.headers.get("a2a-version") != A2A_PROTOCOL_VERSION:
            raise ActeonError("agent service A2A response version missing or unsupported")
        return _task_page(_a2a_result(response.text, request_id, None).result)

    def _agent_service_push_rpc(
        self,
        namespace: str,
        tenant: str,
        agent: str,
        task_id: str,
        method: str,
        params: dict[str, Any],
        source: AgentServiceReceipt | None,
    ) -> dict[str, Any]:
        request_id = f"push:{method}:{task_id}"
        response = self._client.post(
            f"{self.base_url}{_rpc_base(agent)}",
            json={
                "jsonrpc": "2.0",
                "id": request_id,
                "method": method,
                "params": params,
            },
            headers={
                **self._headers(),
                **_push_source_headers(namespace, tenant, agent, task_id, source),
            },
            follow_redirects=False,
        )
        if response.status_code != 200:
            raise HttpError(response.status_code, response.text)
        if response.headers.get("a2a-version") != A2A_PROTOCOL_VERSION:
            raise ActeonError("agent service A2A response version missing or unsupported")
        return _a2a_result(response.text, request_id, None).result

    def agent_service_create_push_config(
        self,
        agent: str,
        task_id: str,
        config: AgentServicePushConfigInput,
        *,
        source: AgentServiceReceipt | None = None,
    ) -> AgentServicePushConfig:
        """Create/update a config using an operations-management credential."""
        scope = (self.identity()).scope
        namespace = scope.namespace
        tenant = scope.tenant
        result = self._agent_service_push_rpc(
            namespace,
            tenant,
            agent,
            task_id,
            "CreateTaskPushNotificationConfig",
            _push_input(config, task_id),
            source,
        )
        parsed = _push_config(result, task_id)
        if config.id is not None and parsed.id != config.id:
            raise ActeonError("agent service A2A push config identity mismatch")
        return parsed

    def agent_service_get_push_config(
        self, agent: str, task_id: str, config_id: str, *, source: AgentServiceReceipt | None = None
    ) -> AgentServicePushConfig:
        scope = (self.identity()).scope
        namespace = scope.namespace
        tenant = scope.tenant
        result = self._agent_service_push_rpc(
            namespace,
            tenant,
            agent,
            task_id,
            "GetTaskPushNotificationConfig",
            {"taskId": task_id, "id": config_id},
            source,
        )
        parsed = _push_config(result, task_id)
        if parsed.id != config_id:
            raise ActeonError("agent service A2A push config identity mismatch")
        return parsed

    def agent_service_list_push_configs(
        self,
        agent: str,
        task_id: str,
        *,
        page_size: int | None = None,
        page_token: str | None = None,
        source: AgentServiceReceipt | None = None,
    ) -> AgentServicePushConfigPage:
        scope = (self.identity()).scope
        namespace = scope.namespace
        tenant = scope.tenant
        if page_size is not None and not 1 <= page_size <= 100:
            raise ValueError("page_size must be between 1 and 100")
        if page_token is not None and len(page_token) > 8192:
            raise ValueError("page_token is too large")
        params: dict[str, Any] = {"taskId": task_id}
        if page_size is not None:
            params["pageSize"] = page_size
        if page_token is not None:
            params["pageToken"] = page_token
        return _push_page(
            self._agent_service_push_rpc(
                namespace,
                tenant,
                agent,
                task_id,
                "ListTaskPushNotificationConfigs",
                params,
                source,
            ),
            task_id,
        )

    def agent_service_delete_push_config(
        self, agent: str, task_id: str, config_id: str, *, source: AgentServiceReceipt | None = None
    ) -> None:
        scope = (self.identity()).scope
        namespace = scope.namespace
        tenant = scope.tenant
        result = self._agent_service_push_rpc(
            namespace,
            tenant,
            agent,
            task_id,
            "DeleteTaskPushNotificationConfig",
            {"taskId": task_id, "id": config_id},
            source,
        )
        if result:
            raise ActeonError("agent service A2A delete result is invalid")

    def agent_service_send_peer(
        self,
        source: AgentServiceReceipt,
        target: str,
        skill: str,
        message: dict[str, Any],
    ) -> AgentPeerSendReceipt:
        """Submit once from an accepted source task; sends no authority fields."""
        response = self._request(
            "POST",
            _base(source.agent)
            + "/tasks/"
            + _segment(source.task_id)
            + "/peers/"
            + _segment(target)
            + "/"
            + _segment(skill)
            + "/message:send",
            json={"message": message},
            extra_headers=dict(_A2A_HEADERS),
        )
        return _peer_receipt(response, source.namespace, source.tenant)

    def agent_service_discover_peers(
        self, source: AgentServiceReceipt, skill: str
    ) -> tuple[AgentPeerSelectionOption, ...]:
        """List safe current options; registry descriptions remain untrusted."""
        if not _peer_token(skill) or skill == "*":
            raise ValueError("invalid exact peer skill")
        response = self._request(
            "GET",
            _base(source.agent) + "/tasks/" + _segment(source.task_id) + "/peers",
            params={"skill": skill},
            extra_headers=dict(_A2A_HEADERS),
        )
        return _peer_options(response, skill)

    def agent_service_refresh_peer(
        self,
        source: AgentServiceReceipt,
        target: str,
        skill: str,
        peer: AgentPeerSendReceipt,
    ) -> AgentPeerSendReceipt:
        """Refresh one accepted remote task without resubmitting its message."""
        submission = _submission(peer.submission_id)
        response = self._request(
            "POST",
            _base(source.agent)
            + "/tasks/"
            + _segment(source.task_id)
            + "/peers/"
            + _segment(target)
            + "/"
            + _segment(skill)
            + "/submissions/"
            + submission
            + ":refresh",
            extra_headers=dict(_A2A_HEADERS),
        )
        refreshed = _peer_receipt(response, source.namespace, source.tenant)
        if refreshed.submission_id != submission:
            raise ActeonError("agent peer submission identity mismatch")
        same_disposition = (
            peer.state == refreshed.state == "uncertain"
            or (
                peer.state == refreshed.state == "accepted"
                and peer.task is not None
                and refreshed.task is not None
                and peer.task.get("id") == refreshed.task.get("id")
            )
            or (peer.state == refreshed.state == "rejected" and peer.code == refreshed.code)
        )
        if not same_disposition:
            raise ActeonError("agent peer refresh changed durable disposition")
        return refreshed

    def agent_service_cancel_peer(
        self,
        source: AgentServiceReceipt,
        target: str,
        skill: str,
        peer: AgentPeerSendReceipt,
    ) -> AgentPeerCancelReceipt:
        """Persist and deliver at most one cancellation; never retries ambiguity."""
        submission = _submission(peer.submission_id)
        if peer.state != "accepted" or peer.task is None:
            raise ActeonError("agent peer cancellation requires an accepted peer receipt")
        _task_value(peer.task, source.namespace, source.tenant)
        response = self._request(
            "POST",
            _base(source.agent)
            + "/tasks/"
            + _segment(source.task_id)
            + "/peers/"
            + _segment(target)
            + "/"
            + _segment(skill)
            + "/submissions/"
            + submission
            + ":cancel",
            extra_headers=dict(_A2A_HEADERS),
        )
        return _peer_cancel_receipt(response, source, peer)

    def agent_service_continue_peer(
        self,
        source: AgentServiceReceipt,
        target: str,
        skill: str,
        peer: AgentPeerSendReceipt,
        message: dict[str, Any],
    ) -> AgentPeerContinuationReceipt:
        """Respond once to the accepted peer task's active challenge."""
        submission = _submission(peer.submission_id)
        if peer.state != "accepted" or peer.task is None:
            raise ActeonError("agent peer continuation requires an accepted peer receipt")
        _task_value(peer.task, source.namespace, source.tenant)
        _unbound_peer_response(message)
        response = self._request(
            "POST",
            _base(source.agent)
            + "/tasks/"
            + _segment(source.task_id)
            + "/peers/"
            + _segment(target)
            + "/"
            + _segment(skill)
            + "/submissions/"
            + submission
            + "/message:send",
            json={"message": message},
            extra_headers=dict(_A2A_HEADERS),
        )
        return _peer_continuation_receipt(response, source, peer)

    def agent_service_authorize_peer(
        self,
        source: AgentServiceReceipt,
        target: str,
        skill: str,
        peer: AgentPeerSendReceipt,
        challenge_id: str,
    ) -> AgentPeerAuthorizationReceipt:
        """Resolve one remote challenge without accepting credentials."""
        submission = _submission(peer.submission_id)
        if peer.state != "accepted" or peer.task is None or not _challenge_id(challenge_id):
            raise ActeonError("agent peer authorization requires an accepted peer and challenge")
        _task_value(peer.task, source.namespace, source.tenant)
        response = self._request(
            "POST",
            _base(source.agent)
            + "/tasks/"
            + _segment(source.task_id)
            + "/peers/"
            + _segment(target)
            + "/"
            + _segment(skill)
            + "/submissions/"
            + submission
            + "/authorization:resolve",
            json={"challengeId": challenge_id},
            extra_headers=dict(_A2A_HEADERS),
        )
        return _peer_authorization_receipt(response, source, peer, challenge_id)

    def agent_service_stop_task(self, receipt: AgentServiceReceipt) -> AgentServiceStopReceipt:
        """Stop future starts; repeat the same receipt explicitly after response loss."""
        response = self._request(
            "POST",
            _base(receipt.agent) + "/tasks/" + _segment(receipt.task_id) + "/stop",
            extra_headers={
                **_A2A_HEADERS,
                AGENT_SOURCE_CONTEXT_HEADER: _source(receipt.source_context),
            },
        )
        return _stop(response, receipt)

    def agent_service_get_task(self, receipt: AgentServiceReceipt) -> dict[str, Any]:
        """Observe the retained job without starting work or changing client defaults."""
        response = self._request(
            "GET",
            _base(receipt.agent) + "/tasks/" + _segment(receipt.task_id),
            extra_headers={
                **_A2A_HEADERS,
                AGENT_SOURCE_CONTEXT_HEADER: _source(receipt.source_context),
            },
        )
        return _task(response, receipt.namespace, receipt.tenant, receipt.task_id)

    def agent_service_continue_task(
        self, receipt: AgentServiceReceipt, message: dict[str, Any]
    ) -> dict[str, Any]:
        """Continue the retained task with an exact challenge-bound response."""
        response = self._request(
            "POST",
            _base(receipt.agent) + "/tasks/" + _segment(receipt.task_id) + "/message:send",
            json={"message": message},
            extra_headers={
                **_A2A_HEADERS,
                AGENT_SOURCE_CONTEXT_HEADER: _source(receipt.source_context),
            },
        )
        return _task(response, receipt.namespace, receipt.tenant, receipt.task_id)

    def agent_service_request_authorization(
        self, agent: str, task_id: str, authorization_request_id: str
    ) -> dict[str, Any]:
        """Open the service's fixed authorization profile with an opaque handle."""
        scope = (self.identity()).scope
        namespace = scope.namespace
        tenant = scope.tenant
        response = self._request(
            "POST",
            _base(agent) + "/tasks/" + _segment(task_id) + "/authorization:request",
            json={"authorizationRequestId": authorization_request_id},
            extra_headers=_A2A_HEADERS,
        )
        return _task(response, namespace, tenant, task_id)

    def agent_service_resolve_authorization(
        self,
        receipt: AgentServiceReceipt,
        challenge_id: str,
    ) -> dict[str, Any]:
        """Resolve an exact challenge; verifier credentials never enter this call."""
        response = self._request(
            "POST",
            _base(receipt.agent) + "/tasks/" + _segment(receipt.task_id) + "/authorization:resolve",
            json={"challengeId": challenge_id},
            extra_headers={
                **_A2A_HEADERS,
                AGENT_SOURCE_CONTEXT_HEADER: _source(receipt.source_context),
            },
        )
        return _task(response, receipt.namespace, receipt.tenant, receipt.task_id)
