package com.acteon.client;

import com.acteon.client.exceptions.*;
import com.acteon.client.models.*;
import com.fasterxml.jackson.core.type.TypeReference;
import com.fasterxml.jackson.databind.ObjectMapper;

import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.URI;
import java.security.KeyStore;
import java.security.cert.CertificateFactory;
import java.net.URLEncoder;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Optional;
import javax.net.ssl.KeyManager;
import javax.net.ssl.KeyManagerFactory;
import javax.net.ssl.SSLContext;
import javax.net.ssl.TrustManager;
import javax.net.ssl.TrustManagerFactory;
import javax.net.ssl.X509TrustManager;

/**
 * HTTP client for the Acteon action gateway.
 *
 * <p>Example usage:</p>
 * <pre>{@code
 * ActeonClient client = new ActeonClient("http://localhost:8080");
 *
 * if (client.health()) {
 *     Action action = new Action("ns", "tenant", "email", "send", Map.of("to", "user@example.com"));
 *     ActionOutcome outcome = client.dispatch(action);
 *     System.out.println("Outcome: " + outcome.getType());
 * }
 * }</pre>
 */
public class ActeonClient extends ActeonClientBus {
    /** Complete finite HTTP API. Uses server wire names and never auto-retries. */
    /** Append one timeline event without CDC envelope fields. */
    public com.fasterxml.jackson.databind.JsonNode appendTimelineEvent(java.util.Map<String, Object> event) throws ActeonException {
        return platformRequest(PlatformOperation.TIMELINE_APPEND, null, null, java.util.Map.of("event", event));
    }
    /** Append 1-500 timeline events without CDC envelope fields. */
    public com.fasterxml.jackson.databind.JsonNode appendTimelineEvents(java.util.List<java.util.Map<String, Object>> events) throws ActeonException {
        return platformRequest(PlatformOperation.TIMELINE_APPEND_BATCH, null, null, java.util.Map.of("events", events));
    }
    /** Preserve changeId and revision when retrying CDC ingestion. */
    public com.fasterxml.jackson.databind.JsonNode ingestTimelineChange(java.util.Map<String, Object> change) throws ActeonException {
        return platformRequest(PlatformOperation.TIMELINE_INGEST, null, null, java.util.Map.of("change", change));
    }
    /** Search current events; the query map may contain a CEL "filter" string. */
    public com.fasterxml.jackson.databind.JsonNode queryTimeline(java.util.Map<String, Object> query) throws ActeonException {
        return platformRequest(PlatformOperation.TIMELINE_QUERY, null, null, java.util.Map.of("query", query));
    }
    public com.fasterxml.jackson.databind.JsonNode getTimelineEvent(String source, String eventId) throws ActeonException {
        return platformRequest(PlatformOperation.TIMELINE_GET, java.util.Map.of("source", source, "eventId", eventId), null, null);
    }

    /** Submit once and retain host provenance. Preserve message ID after response loss. */
    public AgentServiceReceipt agentServiceSendMessage(String agent, Map<String, Object> message) throws ActeonException {
        return agentServiceSendMessage(agent, message, null);
    }
    /** Submit as a governed child of an existing execution context. */
    public AgentServiceReceipt agentServiceSendMessage(String agent, Map<String, Object> message, AgentServiceParent parent) throws ActeonException {
        var scope = identity().scope();
        String namespace = scope.namespace();
        String tenant = scope.tenant();
        var response = agentServiceRequest("POST", AgentServiceReceipt.base(agent)+"/message:send", Map.of("message", message), null, parent);
        try {
            var task = AgentServiceReceipt.verifyTask(objectMapper.readTree(response.body()), namespace, tenant, null);
            var source = AgentServiceReceipt.source(response.headers().firstValue(AgentServiceReceipt.SOURCE_CONTEXT_HEADER).orElse(null));
            return new AgentServiceReceipt(namespace, tenant, agent, task.path("id").asText(), source, task);
        } catch (IOException e) { throw new ActeonException("invalid agent service response", e); }
    }
    /** Invoke one exact governed agent through official A2A streaming. */
    public AgentServiceA2aStream agentServiceSendStreamingMessage(String agent, Map<String, Object> message) throws ActeonException {
        return agentServiceSendStreamingMessage(agent, message, null);
    }
    /** Invoke one exact governed child through official A2A streaming. */
    public AgentServiceA2aStream agentServiceSendStreamingMessage(String agent, Map<String, Object> message, AgentServiceParent parent) throws ActeonException {
        Object messageId = message.get("messageId");
        if (!(messageId instanceof String id) || id.isEmpty())
            throw new IllegalArgumentException("streaming message requires messageId");
        String requestId = "stream:" + id;
        return agentServiceA2aStreamRequest(
            AgentServiceReceipt.rpcBase(agent), requestId,
            Map.of("jsonrpc", "2.0", "id", requestId, "method", "SendStreamingMessage",
                "params", Map.of("message", message)), null, parent, true);
    }
    /** Subscribe to one retained governed Task through official A2A streaming. */
    public AgentServiceA2aStream agentServiceSubscribeTask(AgentServiceReceipt receipt) throws ActeonException {
        String requestId = "subscribe:" + receipt.taskId();
        return agentServiceA2aStreamRequest(
            AgentServiceReceipt.rpcBase(receipt.agent()),
            requestId, Map.of("jsonrpc", "2.0", "id", requestId, "method", "SubscribeToTask",
                "params", Map.of("id", receipt.taskId())),
            AgentServiceReceipt.source(receipt.sourceContext()), null, false);
    }
    /** Request official A2A cancellation while preserving pending finality metadata. */
    public com.fasterxml.jackson.databind.JsonNode agentServiceCancelTask(AgentServiceReceipt receipt) throws ActeonException {
        String requestId = "cancel:" + receipt.taskId();
        var response = agentServiceRequest(
            "POST", AgentServiceReceipt.rpcBase(receipt.agent()),
            Map.of("jsonrpc", "2.0", "id", requestId, "method", "CancelTask",
                "params", Map.of("id", receipt.taskId())),
            AgentServiceReceipt.source(receipt.sourceContext()), null);
        try {
            var rpc = objectMapper.readTree(response.body());
            if (!"2.0".equals(rpc.path("jsonrpc").asText()) || !requestId.equals(rpc.path("id").asText()))
                throw new ActeonException("agent service A2A response request identity mismatch");
            if (rpc.path("error").isObject())
                throw new ActeonException("A2A error " + rpc.path("error").path("code") + ": " + rpc.path("error").path("message").asText());
            var task = rpc.path("result");
            if (!task.isObject() || !receipt.taskId().equals(task.path("id").asText()) || !task.path("status").isObject())
                throw new ActeonException("agent service A2A cancellation task identity mismatch");
            return task;
        } catch (IOException e) { throw new ActeonException("invalid agent service A2A response", e); }
    }
    /** List only Tasks visible to the current source through one exact governed agent. */
    public AgentServiceTaskPage agentServiceListTasks(String agent, AgentServiceListOptions options) throws ActeonException {
        var scope = identity().scope();
        String namespace = scope.namespace();
        String tenant = scope.tenant();
        if (options == null) options = AgentServiceListOptions.defaults();
        if (options.pageSize() != null && (options.pageSize() < 1 || options.pageSize() > 100))
            throw new IllegalArgumentException("pageSize must be between 1 and 100");
        if (options.historyLength() != null && options.historyLength() < 0)
            throw new IllegalArgumentException("historyLength must be non-negative");
        if (options.pageToken() != null && options.pageToken().length() > 8192)
            throw new IllegalArgumentException("pageToken is too large");
        String source = null;
        if (options.source() != null) {
            var receipt = options.source();
            if (!namespace.equals(receipt.namespace()) || !tenant.equals(receipt.tenant())
                || !agent.equals(receipt.agent()))
                throw new IllegalArgumentException("agent service ListTasks receipt does not match the route");
            source = AgentServiceReceipt.source(receipt.sourceContext());
        }
        var params = new HashMap<String, Object>();
        if (options.contextId() != null) params.put("contextId", options.contextId());
        if (options.status() != null) params.put("status", options.status().wire());
        if (options.pageSize() != null) params.put("pageSize", options.pageSize());
        if (options.pageToken() != null) params.put("pageToken", options.pageToken());
        if (options.historyLength() != null) params.put("historyLength", options.historyLength());
        if (options.statusTimestampAfter() != null)
            params.put("statusTimestampAfter", options.statusTimestampAfter().toString());
        if (options.includeArtifacts()) params.put("includeArtifacts", true);
        String requestId = "list:" + agent;
        var envelope = new HashMap<String, Object>();
        envelope.put("jsonrpc", "2.0"); envelope.put("id", requestId);
        envelope.put("method", "ListTasks"); envelope.put("params", params);
        var response = agentServiceRequest(
            "POST", AgentServiceReceipt.rpcBase(agent), envelope, source, null);
        try {
            var rpc = objectMapper.readTree(response.body());
            if (!"2.0".equals(rpc.path("jsonrpc").asText()) || !requestId.equals(rpc.path("id").asText()))
                throw new ActeonException("agent service A2A response request identity mismatch");
            if (rpc.path("error").isObject())
                throw new ActeonException("A2A error " + rpc.path("error").path("code") + ": " + rpc.path("error").path("message").asText());
            return AgentServiceTaskPage.parse(rpc.path("result"));
        } catch (IOException e) { throw new ActeonException("invalid agent service A2A response", e); }
        catch (IllegalArgumentException e) { throw new ActeonException(e.getMessage(), e); }
    }
    /** Create or update one official A2A push configuration under task authority. */
    public AgentServicePushConfig agentServiceCreatePushConfig(String agent, String taskId, AgentServicePushConfigInput input, AgentServiceReceipt source) throws ActeonException {
        var params = pushConfigInput(taskId, input);
        return AgentServicePushConfig.parse(agentServicePushRpc(agent, taskId, "CreateTaskPushNotificationConfig", params, source), taskId, input.id());
    }
    /** Read one management-only push configuration, including secret material. */
    public AgentServicePushConfig agentServiceGetPushConfig(String agent, String taskId, String configId, AgentServiceReceipt source) throws ActeonException {
        return AgentServicePushConfig.parse(agentServicePushRpc(agent, taskId, "GetTaskPushNotificationConfig", Map.of("taskId", taskId, "id", configId), source), taskId, configId);
    }
    /** List exact-agent push configurations under the original task authority. */
    public AgentServicePushConfigPage agentServiceListPushConfigs(String agent, String taskId, Integer pageSize, String pageToken, AgentServiceReceipt source) throws ActeonException {
        if (pageSize != null && (pageSize < 1 || pageSize > 100))
            throw new IllegalArgumentException("pageSize must be between 1 and 100");
        if (pageToken != null && pageToken.length() > 8192)
            throw new IllegalArgumentException("pageToken is too large");
        var params = new HashMap<String, Object>(); params.put("taskId", taskId);
        if (pageSize != null) params.put("pageSize", pageSize);
        if (pageToken != null) params.put("pageToken", pageToken);
        return AgentServicePushConfigPage.parse(agentServicePushRpc(agent, taskId, "ListTaskPushNotificationConfigs", params, source), taskId);
    }
    /** Delete one exact-agent push configuration. Repeating deletion is safe. */
    public void agentServiceDeletePushConfig(String agent, String taskId, String configId, AgentServiceReceipt source) throws ActeonException {
        var result = agentServicePushRpc(agent, taskId, "DeleteTaskPushNotificationConfig", Map.of("taskId", taskId, "id", configId), source);
        if (!result.isObject() || result.size() != 0)
            throw new ActeonException("agent service A2A delete result is invalid");
    }
    private Map<String, Object> pushConfigInput(String taskId, AgentServicePushConfigInput input) {
        if (taskId == null || taskId.isEmpty() || input == null)
            throw new IllegalArgumentException("task ID and push configuration are required");
        var params = new HashMap<String, Object>(); params.put("taskId", taskId); params.put("url", input.url());
        if (input.id() != null) params.put("id", input.id());
        if (input.token() != null) params.put("token", input.token());
        if (input.authentication() != null) {
            var auth = new HashMap<String, Object>(); auth.put("scheme", input.authentication().scheme());
            if (input.authentication().credentials() != null) auth.put("credentials", input.authentication().credentials());
            if (input.authentication().credentialsRef() != null) auth.put("credentialsRef", input.authentication().credentialsRef());
            params.put("authentication", auth);
        }
        if (input.tokenRef() != null) params.put("tokenRef", input.tokenRef());
        return params;
    }
    private com.fasterxml.jackson.databind.JsonNode agentServicePushRpc(String agent, String taskId, String method, Map<String, Object> params, AgentServiceReceipt source) throws ActeonException {
        var scope = identity().scope();
        String namespace = scope.namespace();
        String tenant = scope.tenant();
        String sourceContext = null;
        if (source != null) {
            if (!namespace.equals(source.namespace()) || !tenant.equals(source.tenant())
                || !agent.equals(source.agent()) || !taskId.equals(source.taskId()))
                throw new IllegalArgumentException("agent service push receipt does not match the route or task");
            sourceContext = AgentServiceReceipt.source(source.sourceContext());
        }
        String requestId = "push:" + method + ":" + taskId;
        var response = agentServiceRequest("POST", AgentServiceReceipt.rpcBase(agent),
            Map.of("jsonrpc", "2.0", "id", requestId, "method", method, "params", params), sourceContext, null);
        try {
            var rpc = objectMapper.readTree(response.body());
            if (!"2.0".equals(rpc.path("jsonrpc").asText()) || !requestId.equals(rpc.path("id").asText()))
                throw new ActeonException("agent service A2A response request identity mismatch");
            if (rpc.path("error").isObject())
                throw new ActeonException("A2A error " + rpc.path("error").path("code") + ": " + rpc.path("error").path("message").asText());
            if (!rpc.path("result").isObject()) throw new ActeonException("agent service A2A response has no object result");
            return rpc.path("result");
        } catch (IOException e) { throw new ActeonException("invalid agent service A2A response", e); }
    }
    /** List current source-authorized registry options. Descriptions are untrusted data. */
    public List<AgentPeerSelectionOption> agentServiceDiscoverPeers(AgentServiceReceipt source, String skill) throws ActeonException {
        if (source == null) throw new IllegalArgumentException("agent service source receipt required");
        if (skill == null || skill.equals("*") || !skill.matches("[A-Za-z0-9._-]{1,120}"))
            throw new IllegalArgumentException("invalid exact peer skill");
        String path = AgentServiceReceipt.base(source.agent())
            + "/tasks/" + AgentServiceReceipt.segment(source.taskId()) + "/peers?skill="
            + URLEncoder.encode(skill, StandardCharsets.UTF_8);
        var response = agentServiceRequest("GET", path, null, null, null);
        try { return AgentPeerSelectionOption.parse(objectMapper.readTree(response.body()), skill); }
        catch (IOException e) { throw new ActeonException("invalid agent peer discovery response", e); }
    }
    /** Submit from an accepted source-agent task without sending authority fields. */
    public AgentPeerSendReceipt agentServiceSendPeer(AgentServiceReceipt source, String target, String skill, Map<String, Object> message) throws ActeonException {
        if (source == null) throw new IllegalArgumentException("agent service source receipt required");
        String path = AgentServiceReceipt.base(source.agent())
            + "/tasks/" + AgentServiceReceipt.segment(source.taskId())
            + "/peers/" + AgentServiceReceipt.segment(target)
            + "/" + AgentServiceReceipt.segment(skill) + "/message:send";
        var response = agentServiceRequest("POST", path, Map.of("message", message), null, null);
        try { return AgentPeerSendReceipt.parse(objectMapper.readTree(response.body()), source.namespace(), source.tenant()); }
        catch (IOException e) { throw new ActeonException("invalid agent peer response", e); }
    }
    /** Observe and journal an accepted remote task without resubmitting work. */
    public AgentPeerSendReceipt agentServiceRefreshPeer(AgentServiceReceipt source, String target, String skill, AgentPeerSendReceipt peer) throws ActeonException {
        if (source == null || peer == null) throw new IllegalArgumentException("agent peer source and receipt required");
        if (peer.submissionId() == null || !peer.submissionId().matches("[0-9a-f]{8}-[0-9a-f]{4}-5[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}"))
            throw new IllegalArgumentException("invalid agent peer submission identity");
        AgentServiceReceipt.verifyTask(peer.task(), source.namespace(), source.tenant(), null);
        String path = AgentServiceReceipt.base(source.agent())
            + "/tasks/" + AgentServiceReceipt.segment(source.taskId())
            + "/peers/" + AgentServiceReceipt.segment(target)
            + "/" + AgentServiceReceipt.segment(skill)
            + "/submissions/" + peer.submissionId() + ":refresh";
        var response = agentServiceRequest("POST", path, null, null, null);
        try {
            var refreshed = AgentPeerSendReceipt.parse(objectMapper.readTree(response.body()), source.namespace(), source.tenant());
            if (!refreshed.submissionId().equals(peer.submissionId())) throw new IllegalArgumentException("agent peer submission identity mismatch");
            boolean sameDisposition = refreshed.state().equals(peer.state()) && switch (peer.state()) {
                case "uncertain" -> true;
                case "accepted" -> peer.task() != null && refreshed.task() != null
                    && peer.task().path("id").asText().equals(refreshed.task().path("id").asText());
                case "rejected" -> java.util.Objects.equals(peer.code(), refreshed.code());
                default -> false;
            };
            if (!sameDisposition) throw new IllegalArgumentException("agent peer refresh changed durable disposition");
            return refreshed;
        } catch (IOException e) { throw new ActeonException("invalid agent peer response", e); }
    }
    /** Persist and deliver at most one remote cancellation; never retry ambiguity automatically. */
    public AgentPeerCancelReceipt agentServiceCancelPeer(AgentServiceReceipt source, String target, String skill, AgentPeerSendReceipt peer) throws ActeonException {
        if (source == null || peer == null || !"accepted".equals(peer.state()) || peer.task() == null)
            throw new IllegalArgumentException("agent peer cancellation requires an accepted peer receipt");
        if (peer.submissionId() == null || !peer.submissionId().matches("[0-9a-f]{8}-[0-9a-f]{4}-5[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}"))
            throw new IllegalArgumentException("invalid agent peer submission identity");
        String path = AgentServiceReceipt.base(source.agent())
            + "/tasks/" + AgentServiceReceipt.segment(source.taskId())
            + "/peers/" + AgentServiceReceipt.segment(target)
            + "/" + AgentServiceReceipt.segment(skill)
            + "/submissions/" + peer.submissionId() + ":cancel";
        var response = agentServiceRequest("POST", path, null, null, null);
        try { return AgentPeerCancelReceipt.parse(objectMapper.readTree(response.body()), source, peer); }
        catch (IOException e) { throw new ActeonException("invalid agent peer cancellation response", e); }
    }
    /** Deliver exactly one unbound user response to an accepted peer challenge. */
    public AgentPeerContinuationReceipt agentServiceContinuePeer(AgentServiceReceipt source, String target, String skill, AgentPeerSendReceipt peer, Map<String, Object> message) throws ActeonException {
        if (source == null || peer == null || !"accepted".equals(peer.state()) || peer.task() == null
                || peer.submissionId() == null || !peer.submissionId().matches("[0-9a-f]{8}-[0-9a-f]{4}-5[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}"))
            throw new IllegalArgumentException("agent peer continuation requires an accepted peer receipt");
        AgentServiceReceipt.verifyTask(peer.task(), source.namespace(), source.tenant(), null);
        Object metadata = message.get("metadata");
        boolean challengeBound = metadata instanceof Map<?, ?> values && values.containsKey("acteon.challengeId");
        if (!"user".equals(message.get("role")) || message.get("taskId") != null
                || message.get("contextId") != null || challengeBound)
            throw new IllegalArgumentException("agent peer continuation requires an unbound user response");
        String path = AgentServiceReceipt.base(source.agent())
            + "/tasks/" + AgentServiceReceipt.segment(source.taskId())
            + "/peers/" + AgentServiceReceipt.segment(target)
            + "/" + AgentServiceReceipt.segment(skill)
            + "/submissions/" + peer.submissionId() + "/message:send";
        var response = agentServiceRequest("POST", path, Map.of("message", message), null, null);
        try { return AgentPeerContinuationReceipt.parse(objectMapper.readTree(response.body()), source, peer); }
        catch (IOException e) { throw new ActeonException("invalid agent peer continuation response", e); }
    }
    /** Resolve one exact remote authorization challenge; credentials remain at the target. */
    public AgentPeerAuthorizationReceipt agentServiceAuthorizePeer(AgentServiceReceipt source, String target, String skill, AgentPeerSendReceipt peer, String challengeId) throws ActeonException {
        if (source == null || peer == null || !"accepted".equals(peer.state()) || peer.task() == null
                || peer.submissionId() == null || !peer.submissionId().matches("[0-9a-f]{8}-[0-9a-f]{4}-5[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}")
                || challengeId == null || challengeId.isEmpty() || challengeId.length() > 1024
                || !challengeId.equals(challengeId.trim()) || "*".equals(challengeId)
                || challengeId.chars().anyMatch(Character::isISOControl))
            throw new IllegalArgumentException("agent peer authorization requires an accepted peer and challenge");
        AgentServiceReceipt.verifyTask(peer.task(), source.namespace(), source.tenant(), null);
        String path = AgentServiceReceipt.base(source.agent())
            + "/tasks/" + AgentServiceReceipt.segment(source.taskId())
            + "/peers/" + AgentServiceReceipt.segment(target)
            + "/" + AgentServiceReceipt.segment(skill)
            + "/submissions/" + peer.submissionId() + "/authorization:resolve";
        var response = agentServiceRequest("POST", path, Map.of("challengeId", challengeId), null, null);
        try { return AgentPeerAuthorizationReceipt.parse(objectMapper.readTree(response.body()), source, peer, challengeId); }
        catch (IOException e) { throw new ActeonException("invalid agent peer authorization response", e); }
    }
    /** Stop future starts; explicitly retry the original receipt after response loss. */
    public AgentServiceStopReceipt agentServiceStopTask(AgentServiceReceipt receipt) throws ActeonException {
        var response = agentServiceRequest("POST", AgentServiceReceipt.base(receipt.agent())+"/tasks/"+AgentServiceReceipt.segment(receipt.taskId())+"/stop", null, AgentServiceReceipt.source(receipt.sourceContext()), null);
        try {
            var value = objectMapper.readTree(response.body());
            if (value == null || !value.path("future_starts_blocked").isBoolean() || !value.path("future_starts_blocked").booleanValue()
                    || !value.path("cancellation_confirmed").isBoolean())
                throw new ActeonException("agent service stop acknowledgement missing or malformed");
            var task = AgentServiceReceipt.verifyTask(value.path("task"), receipt.namespace(), receipt.tenant(), receipt.taskId());
            boolean confirmed = value.path("cancellation_confirmed").booleanValue();
            if (confirmed && !"canceled".equals(task.path("status").path("state").asText()))
                throw new ActeonException("agent service stop acknowledgement missing or malformed");
            return new AgentServiceStopReceipt(task, true, confirmed, AgentServiceProviderAbort.parse(value.path("provider_abort")));
        } catch (IOException e) { throw new ActeonException("invalid agent service response", e); }
    }

    /** Observe the retained job without provider execution or global header mutation. */
    public com.fasterxml.jackson.databind.JsonNode agentServiceGetTask(AgentServiceReceipt receipt) throws ActeonException {
        var response = agentServiceRequest("GET", AgentServiceReceipt.base(receipt.agent())+"/tasks/"+AgentServiceReceipt.segment(receipt.taskId()), null, AgentServiceReceipt.source(receipt.sourceContext()), null);
        try { return AgentServiceReceipt.verifyTask(objectMapper.readTree(response.body()), receipt.namespace(), receipt.tenant(), receipt.taskId()); }
        catch (IOException e) { throw new ActeonException("invalid agent service response", e); }
    }
    /** Continue the retained task with an exact challenge-bound response. */
    public com.fasterxml.jackson.databind.JsonNode agentServiceContinueTask(AgentServiceReceipt receipt, Map<String, Object> message) throws ActeonException {
        var response = agentServiceRequest("POST", AgentServiceReceipt.base(receipt.agent())+"/tasks/"+AgentServiceReceipt.segment(receipt.taskId())+"/message:send", Map.of("message", message), AgentServiceReceipt.source(receipt.sourceContext()), null);
        try { return AgentServiceReceipt.verifyTask(objectMapper.readTree(response.body()), receipt.namespace(), receipt.tenant(), receipt.taskId()); }
        catch (IOException e) { throw new ActeonException("invalid agent service response", e); }
    }
    /** Open the recipient service's fixed authorization profile. */
    public com.fasterxml.jackson.databind.JsonNode agentServiceRequestAuthorization(String agent, String taskId, String authorizationRequestId) throws ActeonException {
        var scope = identity().scope();
        String namespace = scope.namespace();
        String tenant = scope.tenant();
        var body = Map.of("authorizationRequestId", authorizationRequestId);
        var response = agentServiceRequest("POST", AgentServiceReceipt.base(agent)+"/tasks/"+AgentServiceReceipt.segment(taskId)+"/authorization:request", body, null, null);
        try { return AgentServiceReceipt.verifyTask(objectMapper.readTree(response.body()), namespace, tenant, taskId); }
        catch (IOException e) { throw new ActeonException("invalid agent service response", e); }
    }
    /** Resolve one exact authorization challenge through the host verifier. */
    public com.fasterxml.jackson.databind.JsonNode agentServiceResolveAuthorization(AgentServiceReceipt receipt, String challengeId) throws ActeonException {
        var response = agentServiceRequest("POST", AgentServiceReceipt.base(receipt.agent())+"/tasks/"+AgentServiceReceipt.segment(receipt.taskId())+"/authorization:resolve", Map.of("challengeId", challengeId), AgentServiceReceipt.source(receipt.sourceContext()), null);
        try { return AgentServiceReceipt.verifyTask(objectMapper.readTree(response.body()), receipt.namespace(), receipt.tenant(), receipt.taskId()); }
        catch (IOException e) { throw new ActeonException("invalid agent service response", e); }
    }
    private HttpResponse<String> agentServiceRequest(String method, String path, Object body, String source, AgentServiceParent parent) throws ActeonException {
        if (httpClient.followRedirects() != HttpClient.Redirect.NEVER) throw new ActeonException("agent services require redirects disabled");
        try {
            var builder = requestBuilder(path).header(A2A.VERSION_HEADER, A2A.PROTOCOL_VERSION);
            if (source != null) builder.header(AgentServiceReceipt.SOURCE_CONTEXT_HEADER, source);
            if (parent != null) {
                String context = parent.executionContext();
                if (context == null || context.isEmpty() || context.length() > 8192 || !context.matches("[A-Za-z0-9_-]+"))
                    throw new IllegalArgumentException("parent execution context is malformed");
                if (parent.permits().isEmpty()) throw new IllegalArgumentException("parent permits are required");
                builder.header("x-acteon-execution-context", context);
                builder.header("x-acteon-execution-permits", objectMapper.writeValueAsString(parent.permits()));
            }
            var response = httpClient.send(builder.method(method, body == null ? HttpRequest.BodyPublishers.noBody() : HttpRequest.BodyPublishers.ofString(objectMapper.writeValueAsString(body))).build(), HttpResponse.BodyHandlers.ofString());
            if (response.statusCode() < 200 || response.statusCode() >= 300) throw new HttpException(response.statusCode(), response.body());
            if (!response.headers().firstValue(A2A.VERSION_HEADER).orElse("").equals(A2A.PROTOCOL_VERSION)) throw new ActeonException("agent service response version missing or unsupported");
            return response;
        } catch (IOException e) { throw new ConnectionException(e.getMessage(), e); }
        catch (InterruptedException e) { Thread.currentThread().interrupt(); throw new ConnectionException("Request interrupted", e); }
    }

    private AgentServiceA2aStream agentServiceA2aStreamRequest(
            String path, String requestId, Object body, String source,
            AgentServiceParent parent, boolean requireSource) throws ActeonException {
        if (httpClient.followRedirects() != HttpClient.Redirect.NEVER)
            throw new ActeonException("agent services require redirects disabled");
        try {
            var builder = requestBuilder(path)
                .header(A2A.VERSION_HEADER, A2A.PROTOCOL_VERSION)
                .header("Accept", "text/event-stream");
            if (source != null) builder.header(AgentServiceReceipt.SOURCE_CONTEXT_HEADER, source);
            if (parent != null) {
                String context = parent.executionContext();
                if (context == null || context.isEmpty() || context.length() > 8192
                        || !context.matches("[A-Za-z0-9_-]+"))
                    throw new IllegalArgumentException("parent execution context is malformed");
                if (parent.permits().isEmpty()) throw new IllegalArgumentException("parent permits are required");
                builder.header("x-acteon-execution-context", context);
                builder.header("x-acteon-execution-permits", objectMapper.writeValueAsString(parent.permits()));
            }
            var request = builder.POST(HttpRequest.BodyPublishers.ofString(objectMapper.writeValueAsString(body))).build();
            var response = httpClient.send(request, HttpResponse.BodyHandlers.ofInputStream());
            if (response.statusCode() != 200) {
                try (var stream = response.body()) {
                    throw new HttpException(response.statusCode(), new String(stream.readAllBytes(), StandardCharsets.UTF_8));
                }
            }
            if (!response.headers().firstValue(A2A.VERSION_HEADER).orElse("").equals(A2A.PROTOCOL_VERSION)) {
                response.body().close();
                throw new ActeonException("agent service A2A stream version missing or unsupported");
            }
            if (!response.headers().firstValue("Content-Type").orElse("").toLowerCase().startsWith("text/event-stream")) {
                response.body().close();
                throw new ActeonException("agent service did not return an A2A SSE stream");
            }
            String returnedSource;
            try {
                returnedSource = requireSource
                    ? AgentServiceReceipt.source(response.headers().firstValue(AgentServiceReceipt.SOURCE_CONTEXT_HEADER).orElse(null))
                    : null;
            } catch (RuntimeException error) {
                response.body().close();
                throw error;
            }
            return new AgentServiceA2aStream(response.body(), requestId, returnedSource);
        } catch (IOException e) { throw new ConnectionException(e.getMessage(), e); }
        catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Creates a new Acteon client with default settings.
     */
    public ActeonClient(String baseUrl) {
        this(baseUrl, null, Duration.ofSeconds(30));
    }

    /**
     * Creates a new Acteon client with an API key.
     */
    public ActeonClient(String baseUrl, String apiKey) {
        this(baseUrl, apiKey, Duration.ofSeconds(30));
    }

    /**
     * Creates a new Acteon client with custom settings.
     */
    public ActeonClient(String baseUrl, String apiKey, Duration timeout) {
        super(baseUrl, apiKey, timeout);
    }

    /**
     * Creates a new Acteon client with TLS configuration for mTLS.
     */
    public ActeonClient(String baseUrl, String apiKey, Duration timeout, TlsConfig tlsConfig) {
        super(baseUrl, apiKey, timeout, tlsConfig);
    }

    /**
     * TLS configuration for connecting to an mTLS-enabled Acteon server.
     */
    public static class TlsConfig {
        final String caCertPath;
        final String clientCertPath;
        final String clientKeyPath;
        final boolean trustAllCerts;

        private TlsConfig(Builder builder) {
            this.caCertPath = builder.caCertPath;
            this.clientCertPath = builder.clientCertPath;
            this.clientKeyPath = builder.clientKeyPath;
            this.trustAllCerts = builder.trustAllCerts;
        }

        public static Builder builder() {
            return new Builder();
        }

        public static class Builder {
            private String caCertPath;
            private String clientCertPath;
            private String clientKeyPath;
            private boolean trustAllCerts = false;

            /** Set path to custom CA certificate file (PEM) for server verification. */
            public Builder caCertPath(String path) {
                this.caCertPath = path;
                return this;
            }

            /** Set path to client certificate file (PEM) for mTLS. */
            public Builder clientCertPath(String path) {
                this.clientCertPath = path;
                return this;
            }

            /** Set path to client private key file (PEM) for mTLS. */
            public Builder clientKeyPath(String path) {
                this.clientKeyPath = path;
                return this;
            }

            /** Skip certificate verification (dev/test only). */
            public Builder trustAllCerts(boolean trustAll) {
                this.trustAllCerts = trustAll;
                return this;
            }

            public TlsConfig build() {
                return new TlsConfig(this);
            }
        }
    }

    // =========================================================================
    // Health
    // =========================================================================

    public Workforce.ScopeView workforce() throws ActeonException {
        var node = platformRequest(PlatformOperation.WORKFORCE_INSPECT, null, Map.of(), null);
        try { return objectMapper.treeToValue(node, Workforce.ScopeView.class); }
        catch (IOException e) { throw new ConnectionException("Malformed workforce response",e); }
    }
    public Governance.ChangeReceipt changeWorkforce(Workforce.ChangeRequest request) throws ActeonException {
        var node = platformRequest(PlatformOperation.WORKFORCE_CHANGE, null, null, request);
        try { return objectMapper.treeToValue(node, Governance.ChangeReceipt.class); }
        catch (IOException e) { throw new ConnectionException("Malformed workforce response",e); }
    }

    public Governance.ScopeView governance() throws ActeonException {
        var node = platformRequest(PlatformOperation.GOVERNANCE_INSPECT, null,
            Map.of(), null);
        try { return objectMapper.treeToValue(node, Governance.ScopeView.class); }
        catch (IOException e) { throw new ConnectionException("Malformed governance response", e); }
    }
    /** Inspect retained evidence using independently authorized management credentials. */
    public ProviderExecutionHistory providerExecutionHistory(String executionId) throws ActeonException {
        var node = platformRequest(PlatformOperation.GOVERNANCE_PROVIDER_HISTORY,
            Map.of("execution_id", executionId), Map.of(), null);
        try { return objectMapper.treeToValue(node, ProviderExecutionHistory.class); }
        catch (IOException e) { throw new ConnectionException("Malformed provider history response", e); }
    }
    public ProviderReconciliation.Correlation providerReconciliationCorrelation(String executionId, long ordinal) throws ActeonException {
        var node = platformRequest(PlatformOperation.GOVERNANCE_RECONCILIATION_CORRELATION,
            Map.of("execution_id", executionId, "ordinal", Long.toString(ordinal)), Map.of(), null);
        try { return objectMapper.treeToValue(node, ProviderReconciliation.Correlation.class); }
        catch (IOException e) { throw new ConnectionException("Malformed reconciliation correlation", e); }
    }
    public ProviderExecutionHistory.Receipt acceptProviderReconciliation(String executionId, long ordinal, ProviderReconciliation.Request request) throws ActeonException {
        var node = platformRequest(PlatformOperation.GOVERNANCE_ACCEPT_RECONCILIATION,
            Map.of("execution_id", executionId, "ordinal", Long.toString(ordinal)), Map.of(), request);
        try { return objectMapper.treeToValue(node, ProviderExecutionHistory.Receipt.class); }
        catch (IOException e) { throw new ConnectionException("Malformed reconciliation receipt", e); }
    }
    public Governance.RegistryProjectionView registryProjection(String agentId, String projection) throws ActeonException {
        var scope = identity().scope();
        String namespace = scope.namespace();
        String tenant = scope.tenant();
        var node = platformRequest(PlatformOperation.GOVERNANCE_REGISTRY_PROJECTION, Map.of("agent_id", agentId),
            Map.of("projection", List.of(projection)), null);
        try {
            var r = objectMapper.treeToValue(node, Governance.RegistryProjectionView.class);
            if (!namespace.equals(r.namespace()) || !tenant.equals(r.tenant()) || !agentId.equals(r.agentId()) || !projection.equals(r.projection())
                || !new Governance.Resource("agent", namespace, tenant, agentId).equals(r.agentResource())
                || !node.path("registry_revision").isIntegralNumber() || !node.path("registry_revision").canConvertToLong() || r.registryRevision() < 0
                || (!node.path("qualification_retired").isNull() && !node.path("qualification_retired").isBoolean())
                || (r.registryRevision() == 0) != (r.qualificationRetired() == null)
                || (!node.path("version").isNull() && (!node.path("version").isIntegralNumber() || !node.path("version").canConvertToLong()))
                || !node.has("value") || (r.version() != null && r.version() <= 0) || (r.version() == null) != (r.value() == null || r.value().isNull())
                || (r.value() != null && !r.value().isNull() && !r.value().isObject()))
                throw new ConnectionException("Registry observation identity or version mismatch", null);
            return r;
        } catch (IOException e) { throw new ConnectionException("Malformed registry observation", e); }
    }
    /** Send once; preserve the same request and change ID for explicit recovery. */
    public Governance.RegistryMutationReceipt mutateRegistry(Governance.RegistryMutationRequest request) throws ActeonException {
        var scope = identity().scope();
        var node = platformRequest(PlatformOperation.GOVERNANCE_MUTATE_REGISTRY, null, null, request);
        try {
            var r = objectMapper.treeToValue(node, Governance.RegistryMutationReceipt.class);
            if (!scope.namespace().equals(r.namespace()) || !scope.tenant().equals(r.tenant()) || !request.agentId().equals(r.agentId())
                || !request.changeId().equals(r.changeId()) || !request.projection().equals(r.projection())
                || !node.path("expected_registry_revision").isIntegralNumber() || !node.path("expected_registry_revision").canConvertToLong()
                || r.expectedRegistryRevision() < 0 || r.expectedRegistryRevision() != request.expectedRegistryRevision()
                || !node.path("delivery_complete").isBoolean() || !node.path("applied").isBoolean() || !r.deliveryComplete() || !r.applied()
                || r.actor() == null || r.actor().isEmpty() || r.inputDigest() == null || !r.inputDigest().matches("[0-9a-f]{64}"))
                throw new ConnectionException("Unmatched or incomplete registry mutation receipt", null);
            return r;
        } catch (IOException e) { throw new ConnectionException("Malformed registry mutation receipt", e); }
    }
    public Governance.ChangeReceipt publishGovernancePermit(Governance.PublishPermitRequest request) throws ActeonException {
        var node = platformRequest(PlatformOperation.GOVERNANCE_PUBLISH_PERMIT, null, null, request);
        try { return objectMapper.treeToValue(node, Governance.ChangeReceipt.class); }
        catch (IOException e) { throw new ConnectionException("Malformed governance response", e); }
    }
    public Governance.ChangeReceipt publishFederationTrust(Governance.PublishFederationTrustRequest request) throws ActeonException {
        var node = platformRequest(PlatformOperation.GOVERNANCE_PUBLISH_FEDERATION_TRUST, null, null, request);
        try { return objectMapper.treeToValue(node, Governance.ChangeReceipt.class); }
        catch (IOException e) { throw new ConnectionException("Malformed federation response", e); }
    }
    public Governance.ChangeReceipt revokeFederationTrust(Governance.RevokeFederationTrustRequest request) throws ActeonException {
        var node = platformRequest(PlatformOperation.GOVERNANCE_REVOKE_FEDERATION_TRUST, null, null, request);
        try { return objectMapper.treeToValue(node, Governance.ChangeReceipt.class); }
        catch (IOException e) { throw new ConnectionException("Malformed federation response", e); }
    }
    /** List sanitized outbound delivery evidence under reconciliation authority. */
    public Governance.FederationDeliveryEvidencePage federationDeliveryEvidence(String after, Integer limit) throws ActeonException {
        Map<String, List<String>> query = new HashMap<>();

        if (after != null) query.put("after", List.of(after));
        if (limit != null) query.put("limit", List.of(limit.toString()));
        var node = platformRequest(PlatformOperation.GOVERNANCE_FEDERATION_DELIVERY_EVIDENCE,
            null, query, null);
        try {
            var page = objectMapper.treeToValue(node, Governance.FederationDeliveryEvidencePage.class);
            if (page.deliveries() == null || page.deliveries().stream().anyMatch(delivery ->
                delivery.deliveryId() == null || delivery.deliveryId().isEmpty()
                    || delivery.parentExecutionId() == null || delivery.parentExecutionId().isEmpty())) {
                throw new ConnectionException("Federation delivery evidence identity mismatch", null);
            }
            return page;
        } catch (IOException e) {
            throw new ConnectionException("Malformed federation delivery evidence", e);
        }
    }
    /** Stop local recovery without asserting peer success or rejection. */
    public Governance.FederationDeliveryEvidence abandonFederationDelivery(String deliveryId,
        Governance.AbandonFederationDeliveryRequest request) throws ActeonException {
        var node = platformRequest(PlatformOperation.GOVERNANCE_ABANDON_FEDERATION_DELIVERY,
            Map.of("delivery_id", deliveryId), null, request);
        try {
            return objectMapper.treeToValue(node, Governance.FederationDeliveryEvidence.class);
        } catch (IOException e) {
            throw new ConnectionException("Malformed federation abandonment evidence", e);
        }
    }
    /** Return immutable correlation for the currently ambiguous peer stage. */
    public Governance.FederationFinalityCorrelation federationFinalityCorrelation(String deliveryId) throws ActeonException {
        var node = platformRequest(PlatformOperation.GOVERNANCE_FEDERATION_FINALITY_CORRELATION,
            Map.of("delivery_id", deliveryId),
            Map.of(), null);
        try {
            var correlation = objectMapper.treeToValue(node, Governance.FederationFinalityCorrelation.class);
            if (!deliveryId.equals(correlation.deliveryId())
                || !("import".equals(correlation.stage()) || "invoke".equals(correlation.stage()))) {
                throw new ConnectionException("Federation finality correlation identity mismatch", null);
            }
            return correlation;
        } catch (IOException e) {
            throw new ConnectionException("Malformed federation finality correlation", e);
        }
    }
    /** Accept qualified peer finality without sending or replaying the delivery. */
    public Governance.FederationDeliveryEvidence reconcileFederationDelivery(String deliveryId,
        Governance.ReconcileFederationDeliveryRequest request) throws ActeonException {
        var node = platformRequest(PlatformOperation.GOVERNANCE_RECONCILE_FEDERATION_DELIVERY,
            Map.of("delivery_id", deliveryId), null, request);
        try {
            var evidence = objectMapper.treeToValue(node, Governance.FederationDeliveryEvidence.class);
            if (!deliveryId.equals(evidence.deliveryId())) {
                throw new ConnectionException("Federation reconciliation evidence identity mismatch", null);
            }
            return evidence;
        } catch (IOException e) {
            throw new ConnectionException("Malformed federation reconciliation evidence", e);
        }
    }
    /** Fetch the audience-bound signed capability card for one current peer agent. */
    public Governance.SignedFederationCapabilityCard federationCapabilities(String agent) throws ActeonException {
        var node = platformRequest(PlatformOperation.FEDERATION_CAPABILITIES,
            Map.of("agent", agent), null, null);
        try {
            var card = objectMapper.treeToValue(node, Governance.SignedFederationCapabilityCard.class);
            if (card.payload() == null || card.payload().isEmpty()
                || card.signature() == null || card.signature().length() != 128) {
                throw new ConnectionException("Invalid signed federation capability card", null);
            }
            return card;
        } catch (IOException e) {
            throw new ConnectionException("Malformed federation capability card", e);
        }
    }
    /** Authenticate as a configured peer and retain imported authority without executing it. */
    public Governance.FederationImportReceipt importFederationEnvelope(Governance.SignedFederationEnvelopeDeclaration envelope) throws ActeonException {
        var scope = identity().scope();
        String namespace = scope.namespace();
        String tenant = scope.tenant();
        var node = platformRequest(PlatformOperation.FEDERATION_IMPORT_ENVELOPE,
            Map.of(), null, Map.of("envelope", envelope));
        try {
            var receipt = objectMapper.treeToValue(node, Governance.FederationImportReceipt.class);
            if (!namespace.equals(receipt.namespace()) || !tenant.equals(receipt.tenant()) || receipt.executionStarted()) {
                throw new ConnectionException("Federation import receipt identity or execution state mismatch", null);
            }
            return receipt;
        } catch (IOException e) { throw new ConnectionException("Malformed federation response", e); }
    }
    /** Execute or replay one exact message under signed imported federation authority. */
    public com.fasterxml.jackson.databind.JsonNode invokeFederatedAgent(String agent, Governance.SignedFederationInvocationDeclaration invocation, Map<String, Object> message) throws ActeonException {
        var scope = identity().scope();
        String namespace = scope.namespace();
        String tenant = scope.tenant();
        var task = platformRequest(PlatformOperation.FEDERATION_INVOKE_AGENT,
            Map.of("agent", agent), null,
            Map.of("invocation", invocation, "message", message));
        if (!namespace.equals(task.path("namespace").asText())
            || !tenant.equals(task.path("tenant").asText())
            || task.path("id").asText().isEmpty()) {
            throw new ConnectionException("Federated task receipt identity mismatch", null);
        }
        return task;
    }
    /** Submit one host-qualified export from an accepted local agent task. */
    public Governance.FederationExportReceipt exportFederatedMessage(String agent, String taskId, String profile, Map<String, Object> message) throws ActeonException {
        return federationExportRequest(PlatformOperation.FEDERATION_EXPORT_MESSAGE, agent, taskId, profile, message);
    }
    /** Observe retained export evidence without issuing network traffic. */
    public Governance.FederationExportReceipt observeFederatedExport(String agent, String taskId, String profile, Map<String, Object> message) throws ActeonException {
        return federationExportRequest(PlatformOperation.FEDERATION_OBSERVE_EXPORT_MESSAGE, agent, taskId, profile, message);
    }
    /** Explicitly replay the exact request through a qualified idempotent destination. */
    public Governance.FederationExportReceipt replayFederatedExport(String agent, String taskId, String profile, Map<String, Object> message) throws ActeonException {
        return federationExportRequest(PlatformOperation.FEDERATION_REPLAY_EXPORT_MESSAGE, agent, taskId, profile, message);
    }
    private Governance.FederationExportReceipt federationExportRequest(PlatformOperation operation, String agent, String taskId, String profile, Map<String, Object> message) throws ActeonException {
        var node = platformRequest(operation,
            Map.of("agent", agent, "task_id", taskId, "profile", profile), null, Map.of("message", message));
        try {
            var receipt = objectMapper.treeToValue(node, Governance.FederationExportReceipt.class);
            var attempt = receipt.attemptStatus();
            var delivery = receipt.delivery();
            if (receipt.attemptId() == null || receipt.attemptId().isEmpty()
                || receipt.deliveryId() == null || receipt.deliveryId().isEmpty()
                || !("in_flight".equals(attempt) || "settled".equals(attempt) || "uncertain".equals(attempt))
                || delivery == null || delivery.path("status").asText().isEmpty()) {
                throw new ConnectionException("Federation export receipt identity mismatch", null);
            }
            return receipt;
        } catch (IOException e) { throw new ConnectionException("Malformed federation export response", e); }
    }
    public Governance.ChangeReceipt interveneGovernance(Governance.InterventionRequest request) throws ActeonException {
        var node = platformRequest(PlatformOperation.GOVERNANCE_INTERVENE, null, null, request);
        try { return objectMapper.treeToValue(node, Governance.ChangeReceipt.class); }
        catch (IOException e) { throw new ConnectionException("Malformed governance response", e); }
    }


    /** Check if the server is healthy. */
    public boolean health() {
        try {
            HttpRequest request = requestBuilder("/health")
                .GET()
                .build();
            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());
            return response.statusCode() == 200;
        } catch (Exception e) {
            return false;
        }
    }

    // =========================================================================
    // Signing key discovery (JWKS-style)
    // =========================================================================

    /**
     * Fetches the server's active signing keyring.
     *
     * <p>Calls {@code GET /.well-known/acteon-signing-keys}, a public,
     * unauthenticated endpoint that publishes the public half of
     * every {@code (signer_id, kid)} pair the server will accept
     * signatures from. Useful for:
     *
     * <ul>
     *   <li>verifying dispatched actions independently without pinning
     *       public keys at deploy time, or</li>
     *   <li>detecting a rotation in progress — a signer with more
     *       than one entry in the response means the operator is
     *       staging a rotation and the client should start sending
     *       the new {@code kid}.</li>
     * </ul>
     *
     * <p>Returns a response with an empty {@code keys} list when
     * signing is disabled on the server.
     *
     * @throws ActeonException if the server returns a non-200 status
     *         or the response cannot be parsed.
     */
    public SigningKeysResponse fetchSigningKeys() throws ActeonException {
        HttpResponse<String> response;
        try {
            HttpRequest request = requestBuilder("/.well-known/acteon-signing-keys")
                .GET()
                .build();
            response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }

        if (response.statusCode() != 200) {
            throw new HttpException(response.statusCode(), "Failed to fetch signing keys");
        }

        // Wrap JSON parse errors so upstream callers see a typed
        // "malformed response" signal instead of a raw Jackson
        // exception — which is what they'd see if a proxy or
        // waiting-room page returned 200 OK with an HTML body.
        try {
            return objectMapper.readValue(response.body(), SigningKeysResponse.class);
        } catch (IOException e) {
            throw new ConnectionException(
                "malformed signing keys response: " + e.getMessage(), e);
        }
    }

    // =========================================================================
    // Action Dispatch
    // =========================================================================

    /** Preserve typed API errors and HTTP refusals from dispatch. */
    private ActeonException dispatchError(HttpResponse<String> response) {
        try {
            var data = objectMapper.readTree(response.body());
            if (data != null && data.hasNonNull("code") && data.hasNonNull("message")) {
                return new ApiException(data.get("code").asText(), data.get("message").asText(),
                    data.path("retryable").asBoolean(false));
            }
        } catch (IOException ignored) { /* Preserve the HTTP status and raw error. */ }
        return new HttpException(response.statusCode(), response.body());
    }

    /** Dispatches a single action. */
    public ActionOutcome dispatch(Action action) throws ActeonException {
        return dispatch(action, null);
    }

    /** Dispatch with explicit issued permits and the configured credentials. */
    public ActionOutcome dispatch(Action action, List<PermitReference> permits) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(action);
            HttpRequest.Builder builder = requestBuilder("/v1/dispatch")
                .POST(HttpRequest.BodyPublishers.ofString(body));
            if (permits != null) {
                builder.header("x-acteon-execution-permits", objectMapper.writeValueAsString(permits));
            }
            HttpRequest request = builder.build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return objectMapper.readValue(response.body(), ActionOutcome.class);
            } else {
                throw dispatchError(response);
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Dispatches a single action in dry-run mode.
     * Rules are evaluated but the action is not executed and no state is mutated.
     */
    public ActionOutcome dispatchDryRun(Action action) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(action);
            HttpRequest request = requestBuilder("/v1/dispatch?dry_run=true")
                .POST(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return objectMapper.readValue(response.body(), ActionOutcome.class);
            } else {
                throw dispatchError(response);
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Dispatches multiple actions in a single request.
     */
    public List<BatchResult> dispatchBatch(List<Action> actions) throws ActeonException {
        return dispatchBatch(actions, null);
    }

    /** Dispatch with explicit issued permits and the configured credentials. */
    public List<BatchResult> dispatchBatch(List<Action> actions, List<PermitReference> permits) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(actions);
            HttpRequest.Builder builder = requestBuilder("/v1/dispatch/batch")
                .POST(HttpRequest.BodyPublishers.ofString(body));
            if (permits != null) {
                builder.header("x-acteon-execution-permits", objectMapper.writeValueAsString(permits));
            }
            HttpRequest request = builder.build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return objectMapper.readValue(
                    response.body(),
                    new TypeReference<List<BatchResult>>() {}
                );
            } else {
                throw dispatchError(response);
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Dispatches multiple actions in dry-run mode.
     * Rules are evaluated for each action but none are executed and no state is mutated.
     */
    public List<BatchResult> dispatchBatchDryRun(List<Action> actions) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(actions);
            HttpRequest request = requestBuilder("/v1/dispatch/batch?dry_run=true")
                .POST(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return objectMapper.readValue(
                    response.body(),
                    new TypeReference<List<BatchResult>>() {}
                );
            } else {
                throw dispatchError(response);
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    // =========================================================================
    // Rules Management
    // =========================================================================

    /**
     * Lists all loaded rules.
     */
    public List<RuleInfo> listRules() throws ActeonException {
        try {
            HttpRequest request = requestBuilder("/v1/rules")
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, new TypeReference<List<RuleInfo>>() {});
            } else {
                throw new HttpException(response.statusCode(), "Failed to list rules");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Reloads rules from the configured directory.
     */
    public ReloadResult reloadRules() throws ActeonException {
        try {
            HttpRequest request = requestBuilder("/v1/rules/reload")
                .POST(HttpRequest.BodyPublishers.noBody())
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, ReloadResult.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to reload rules");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Enables or disables a specific rule.
     */
    public void setRuleEnabled(String ruleName, boolean enabled) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(Map.of("enabled", enabled));
            HttpRequest request = requestBuilder("/v1/rules/" + URLEncoder.encode(ruleName, StandardCharsets.UTF_8) + "/enabled")
                .PUT(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() != 200) {
                throw new HttpException(response.statusCode(), "Failed to set rule enabled");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Evaluates rules against a test action without dispatching (Rule Playground).
     * Returns detailed trace information about each rule's evaluation.
     */
    public EvaluateRulesResponse evaluateRules(EvaluateRulesRequest request) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(request);
            HttpRequest httpReq = requestBuilder("/v1/rules/evaluate")
                .POST(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(httpReq, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, EvaluateRulesResponse.class);
            } else {
                ErrorResponse error = parseResponse(response, ErrorResponse.class);
                throw new ApiException(error.getCode(), error.getMessage(), error.isRetryable());
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    // =========================================================================
    // Audit Trail
    // =========================================================================

    /**
     * Queries audit records.
     */
    public AuditPage queryAudit(AuditQuery query) throws ActeonException {
        try {
            StringBuilder path = new StringBuilder("/v1/audit");
            List<String> params = new ArrayList<>();

            if (query != null) {

                if (query.getProvider() != null) {
                    params.add("provider=" + URLEncoder.encode(query.getProvider(), StandardCharsets.UTF_8));
                }
                if (query.getActionType() != null) {
                    params.add("action_type=" + URLEncoder.encode(query.getActionType(), StandardCharsets.UTF_8));
                }
                if (query.getOutcome() != null) {
                    params.add("outcome=" + URLEncoder.encode(query.getOutcome(), StandardCharsets.UTF_8));
                }
                if (query.getLimit() != null) {
                    params.add("limit=" + query.getLimit());
                }
                if (query.getOffset() != null) {
                    params.add("offset=" + query.getOffset());
                }
                if (query.getCursor() != null) {
                    params.add("cursor=" + URLEncoder.encode(query.getCursor(), StandardCharsets.UTF_8));
                }
            }

            if (!params.isEmpty()) {
                path.append("?").append(String.join("&", params));
            }

            HttpRequest request = requestBuilder(path.toString())
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, AuditPage.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to query audit");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Gets a specific audit record by action ID.
     */
    public Optional<AuditRecord> getAuditRecord(String actionId) throws ActeonException {
        try {
            HttpRequest request = requestBuilder("/v1/audit/" + URLEncoder.encode(actionId, StandardCharsets.UTF_8))
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return Optional.of(parseResponse(response, AuditRecord.class));
            } else if (response.statusCode() == 404) {
                return Optional.empty();
            } else {
                throw new HttpException(response.statusCode(), "Failed to get audit record");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    // =========================================================================
    // Audit Replay
    // =========================================================================

    /**
     * Replays a single action from the audit trail by its action ID.
     * The action is reconstructed from the stored payload and dispatched with a new ID.
     */
    public ReplayResult replayAction(String actionId) throws ActeonException {
        try {
            HttpRequest request = requestBuilder("/v1/audit/" + URLEncoder.encode(actionId, StandardCharsets.UTF_8) + "/replay")
                .POST(HttpRequest.BodyPublishers.noBody())
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, ReplayResult.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Audit record not found: " + actionId);
            } else if (response.statusCode() == 422) {
                throw new HttpException(response.statusCode(), "No stored payload available for replay");
            } else {
                throw new HttpException(response.statusCode(), "Failed to replay action");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Bulk replays actions from the audit trail matching the given query parameters.
     */
    public ReplaySummary replayAudit(AuditQuery query) throws ActeonException {
        try {
            StringBuilder path = new StringBuilder("/v1/audit/replay");
            List<String> params = new ArrayList<>();

            if (query != null) {

                if (query.getProvider() != null) {
                    params.add("provider=" + URLEncoder.encode(query.getProvider(), StandardCharsets.UTF_8));
                }
                if (query.getActionType() != null) {
                    params.add("action_type=" + URLEncoder.encode(query.getActionType(), StandardCharsets.UTF_8));
                }
                if (query.getOutcome() != null) {
                    params.add("outcome=" + URLEncoder.encode(query.getOutcome(), StandardCharsets.UTF_8));
                }
                if (query.getLimit() != null) {
                    params.add("limit=" + query.getLimit());
                }
            }

            if (!params.isEmpty()) {
                path.append("?").append(String.join("&", params));
            }

            HttpRequest request = requestBuilder(path.toString())
                .POST(HttpRequest.BodyPublishers.noBody())
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, ReplaySummary.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to replay audit");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

}
