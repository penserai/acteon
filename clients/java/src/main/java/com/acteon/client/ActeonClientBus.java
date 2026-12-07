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


abstract class ActeonClientBus extends ActeonClientObservability {
    protected ActeonClientBus(String baseUrl, String apiKey, Duration timeout) {
        super(baseUrl, apiKey, timeout);
    }

    protected ActeonClientBus(String baseUrl, String apiKey, Duration timeout, ActeonClient.TlsConfig tlsConfig) {
        super(baseUrl, apiKey, timeout, tlsConfig);
    }

    // =========================================================================
    // Phase 8d: Agentic bus surface (Phases 1-6c)
    // =========================================================================

    /**
     * Percent-encode a single path segment so reserved characters
     * like {@code /} don't slip into the URL grammar. Acteon's bus
     * REST surface treats namespace / tenant / name slots as opaque
     * strings.
     */
    private static String busSeg(String s) {
        return URLEncoder.encode(s, StandardCharsets.UTF_8);
    }

    /**
     * Send a bus request, parse the response into {@code clazz}, or
     * throw a typed {@link ApiException} when the server returns a
     * structured Acteon-shaped error body.
     */
    private <T> T busSend(String method, String path, Object body, Class<T> clazz) throws ActeonException {
        HttpResponse<String> response = busExecute(method, path, body);
        return busDecode(response, clazz);
    }

    private <T> T busSend(String method, String path, Object body, TypeReference<T> typeRef) throws ActeonException {
        HttpResponse<String> response = busExecute(method, path, body);
        try {
            return objectMapper.readValue(response.body(), typeRef);
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        }
    }

    private void busSendVoid(String method, String path, Object body) throws ActeonException {
        busExecute(method, path, body);
    }

    private HttpResponse<String> busExecute(String method, String path, Object body) throws ActeonException {
        try {
            String requestBody = body == null ? null : objectMapper.writeValueAsString(body);
            HttpRequest.Builder builder = requestBuilder(path);
            HttpRequest request = switch (method) {
                case "POST" -> builder.POST(requestBody == null
                    ? HttpRequest.BodyPublishers.noBody()
                    : HttpRequest.BodyPublishers.ofString(requestBody)).build();
                case "PUT" -> builder.PUT(requestBody == null
                    ? HttpRequest.BodyPublishers.noBody()
                    : HttpRequest.BodyPublishers.ofString(requestBody)).build();
                case "PATCH" -> builder.method("PATCH", requestBody == null
                    ? HttpRequest.BodyPublishers.noBody()
                    : HttpRequest.BodyPublishers.ofString(requestBody)).build();
                case "DELETE" -> builder.DELETE().build();
                case "GET" -> builder.GET().build();
                default -> throw new IllegalArgumentException("unsupported method: " + method);
            };
            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());
            if (response.statusCode() < 200 || response.statusCode() >= 300) {
                throw busError(response);
            }
            return response;
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    private <T> T busDecode(HttpResponse<String> response, Class<T> clazz) throws ActeonException {
        try {
            return objectMapper.readValue(response.body(), clazz);
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        }
    }

    /**
     * Map an Acteon-shaped error body to a typed exception. The bus
     * handlers emit either {@code {"code":..., "message":...}} (the
     * generic shape) or {@code {"error":"..."}} (the bus-specific
     * shape); accept both.
     */
    private ActeonException busError(HttpResponse<String> response) {
        try {
            Map<String, Object> errorBody = objectMapper.readValue(response.body(),
                new TypeReference<Map<String, Object>>() {});
            String message = (String) errorBody.getOrDefault("error",
                errorBody.getOrDefault("message", "bus error"));
            String code = (String) errorBody.getOrDefault("code", "BUS");
            return new ApiException(code, message, false);
        } catch (IOException e) {
            return new HttpException(response.statusCode(), response.body());
        }
    }

    private static String appendQuery(String path, Map<String, String> params) {
        if (params == null || params.isEmpty()) {
            return path;
        }
        StringBuilder sb = new StringBuilder(path);
        sb.append('?');
        boolean first = true;
        for (var e : params.entrySet()) {
            if (!first) sb.append('&');
            first = false;
            sb.append(URLEncoder.encode(e.getKey(), StandardCharsets.UTF_8))
              .append('=')
              .append(URLEncoder.encode(e.getValue(), StandardCharsets.UTF_8));
        }
        return sb.toString();
    }

    // --------------- Phase 1: Topics + publish ---------------

    public Bus.BusTopic createBusTopic(Bus.CreateBusTopic req) throws ActeonException {
        return busSend("POST", "/v1/bus/topics", req, Bus.BusTopic.class);
    }

    public List<Bus.BusTopic> listBusTopics() throws ActeonException {
        java.util.LinkedHashMap<String, String> params = new java.util.LinkedHashMap<>();

        Bus.ListBusTopicsResponse resp = busSend("GET", appendQuery("/v1/bus/topics", params),
            null, Bus.ListBusTopicsResponse.class);
        return resp.topics() == null ? List.of() : resp.topics();
    }

    public Bus.BusTopic getBusTopic(String name) throws ActeonException {
        var scope = identity().scope();
        String namespace = scope.namespace();
        String tenant = scope.tenant();
        return listBusTopics().stream()
            .filter(t -> namespace.equals(t.namespace()) && tenant.equals(t.tenant()) && name.equals(t.name()))
            .findFirst().orElseThrow(() -> new HttpException(404, "Bus topic not found"));
    }

    public void deleteBusTopic(String name) throws ActeonException {
        Bus.BusTopic topic = getBusTopic(name);
        busSendVoid("DELETE", "/v1/bus/topics/" + busSeg(topic.kafkaName()), null);
    }

    public Bus.PublishReceipt publishBusMessage(Bus.PublishBusMessage req) throws ActeonException {
        return busSend("POST", "/v1/bus/publish", req, Bus.PublishReceipt.class);
    }

    // --------------- Phase 2: Subscriptions + lag ---------------

    public Bus.BusSubscription createBusSubscription(Bus.CreateBusSubscription req) throws ActeonException {
        return busSend("POST", "/v1/bus/subscriptions", req, Bus.BusSubscription.class);
    }

    public List<Bus.BusSubscription> listBusSubscriptions(String topic) throws ActeonException {
        java.util.LinkedHashMap<String, String> params = new java.util.LinkedHashMap<>();

        if (topic != null) params.put("topic", topic);
        Bus.ListBusSubscriptionsResponse resp = busSend("GET", appendQuery("/v1/bus/subscriptions", params),
            null, Bus.ListBusSubscriptionsResponse.class);
        return resp.subscriptions() == null ? List.of() : resp.subscriptions();
    }

    public Bus.BusSubscription getBusSubscription(String subId) throws ActeonException {
        var scope = identity().scope();
        String namespace = scope.namespace();
        String tenant = scope.tenant();
        return listBusSubscriptions(null).stream()
            .filter(s -> namespace.equals(s.namespace()) && tenant.equals(s.tenant()) && subId.equals(s.id()))
            .findFirst().orElseThrow(() -> new HttpException(404, "Bus subscription not found"));
    }

    public void deleteBusSubscription(String subId) throws ActeonException {
        busSendVoid("DELETE",
            "/v1/bus/subscriptions/" + "" + busSeg(subId), null);
    }

    public Bus.BusLag getBusSubscriptionLag(String subId) throws ActeonException {
        return busSend("GET",
            "/v1/bus/subscriptions/" + "" + busSeg(subId) + "/lag",
            null, Bus.BusLag.class);
    }

    // --------------- Phase 3: Schemas ---------------

    public Bus.BusSchema registerBusSchema(Bus.RegisterBusSchema req) throws ActeonException {
        return busSend("POST", "/v1/bus/schemas", req, Bus.BusSchema.class);
    }

    public List<Bus.BusSchema> listBusSchemas(String subject, boolean latestOnly) throws ActeonException {
        java.util.LinkedHashMap<String, String> params = new java.util.LinkedHashMap<>();

        if (subject != null) params.put("subject", subject);
        if (latestOnly) params.put("latest_only", "true");
        Bus.ListBusSchemasResponse resp = busSend("GET", appendQuery("/v1/bus/schemas", params),
            null, Bus.ListBusSchemasResponse.class);
        return resp.schemas() == null ? List.of() : resp.schemas();
    }

    public Bus.BusSchema getBusSchema(String subject, int version) throws ActeonException {
        return busSend("GET",
            "/v1/bus/schemas/" + "" + busSeg(subject) + "/" + version,
            null, Bus.BusSchema.class);
    }

    public void deleteBusSchema(String subject, int version) throws ActeonException {
        busSendVoid("DELETE",
            "/v1/bus/schemas/" + "" + busSeg(subject) + "/" + version,
            null);
    }

    // --------------- Phase 4: Agents + heartbeat ---------------

    public Bus.BusAgent registerBusAgent(Bus.RegisterBusAgent req) throws ActeonException {
        return busSend("POST", "/v1/bus/agents", req, Bus.BusAgent.class);
    }

    public List<Bus.BusAgent> listBusAgents() throws ActeonException {
        java.util.LinkedHashMap<String, String> params = new java.util.LinkedHashMap<>();

        Bus.ListBusAgentsResponse resp = busSend("GET", appendQuery("/v1/bus/agents", params),
            null, Bus.ListBusAgentsResponse.class);
        return resp.agents() == null ? List.of() : resp.agents();
    }

    public Bus.BusAgent getBusAgent(String agentId) throws ActeonException {
        return busSend("GET",
            "/v1/bus/agents/" + "" + busSeg(agentId),
            null, Bus.BusAgent.class);
    }

    public void deleteBusAgent(String agentId) throws ActeonException {
        busSendVoid("DELETE",
            "/v1/bus/agents/" + "" + busSeg(agentId),
            null);
    }

    public Bus.BusAgent heartbeatBusAgent(String agentId) throws ActeonException {
        return busSend("PATCH",
            "/v1/bus/agents/" + "" + busSeg(agentId) + "/heartbeat",
            null, Bus.BusAgent.class);
    }

    /**
     * Set the operator admin state on an agent (active / suspended
     * / banned). Requires the standard {@code ManageAgent}
     * permission. The server returns 400 if
     * {@code req.expiresAt()} is set on anything other than
     * {@code "suspended"}.
     */
    public Bus.BusAgent setBusAgentAdminState(String agentId, Bus.SetBusAgentAdminState req) throws ActeonException {
        return busSend("PUT",
            "/v1/bus/agents/" + "" + busSeg(agentId) + "/admin-state",
            req, Bus.BusAgent.class);
    }

    // --------------- Phase 5: Conversations ---------------

    public Bus.BusConversation createBusConversation(Bus.CreateBusConversation req) throws ActeonException {
        return busSend("POST", "/v1/bus/conversations", req, Bus.BusConversation.class);
    }

    public List<Bus.BusConversation> listBusConversations(String state, String participant) throws ActeonException {
        java.util.LinkedHashMap<String, String> params = new java.util.LinkedHashMap<>();

        if (state != null) params.put("state", state);
        if (participant != null) params.put("participant", participant);
        Bus.ListBusConversationsResponse resp = busSend("GET", appendQuery("/v1/bus/conversations", params),
            null, Bus.ListBusConversationsResponse.class);
        return resp.conversations() == null ? List.of() : resp.conversations();
    }

    public Bus.BusConversation getBusConversation(String conversationId) throws ActeonException {
        return busSend("GET",
            "/v1/bus/conversations/" + "" + busSeg(conversationId),
            null, Bus.BusConversation.class);
    }

    public void deleteBusConversation(String conversationId) throws ActeonException {
        busSendVoid("DELETE",
            "/v1/bus/conversations/" + "" + busSeg(conversationId),
            null);
    }

    public Bus.BusConversation transitionBusConversation(String conversationId, String targetState) throws ActeonException {
        return busSend("POST",
            "/v1/bus/conversations/" + "" + busSeg(conversationId) + "/transition",
            new Bus.TransitionBusConversationRequest(targetState),
            Bus.BusConversation.class);
    }

    public Map<String, Object> appendBusConversationMessage(String conversationId, Bus.AppendBusConversationMessage req) throws ActeonException {
        return busSend("POST",
            "/v1/bus/conversations/" + "" + busSeg(conversationId) + "/messages",
            req, new TypeReference<Map<String, Object>>() {});
    }

    public Bus.BusReplayResponse replayBusConversationMessages(String conversationId, Integer limit, String cursor) throws ActeonException {
        java.util.LinkedHashMap<String, String> params = new java.util.LinkedHashMap<>();
        if (limit != null) params.put("limit", limit.toString());
        if (cursor != null) params.put("cursor", cursor);
        String path = appendQuery(
            "/v1/bus/conversations/" + "" + busSeg(conversationId) + "/messages",
            params);
        return busSend("GET", path, null, Bus.BusReplayResponse.class);
    }

    // --------------- Phase 6a: Tool envelopes ---------------

    /**
     * Append a tool-call envelope.
     *
     * <p>Returns a sealed {@link Bus.PostBusToolCallOutcome}: a
     * {@code Produced} record when the call landed on Kafka, a
     * {@code Parked} record when the server parked it under a
     * Phase 6c HITL approval (driven by
     * {@code req.requireApproval()}). Pattern-match with
     * {@code switch} to handle both branches.
     */
    public Bus.PostBusToolCallOutcome postBusToolCall(String conversationId, Bus.PostBusToolCall req) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(req);
            HttpRequest request = requestBuilder(
                "/v1/bus/conversations/" + "" + busSeg(conversationId) + "/tool-calls"
            ).POST(HttpRequest.BodyPublishers.ofString(body)).build();
            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());
            if (response.statusCode() < 200 || response.statusCode() >= 300) {
                throw busError(response);
            }
            if (response.statusCode() == 202) {
                return new Bus.PostBusToolCallOutcome.Parked(
                    objectMapper.readValue(response.body(), Bus.BusApprovalParkedReceipt.class));
            }
            return new Bus.PostBusToolCallOutcome.Produced(
                objectMapper.readValue(response.body(), Bus.BusToolEnvelopeReceipt.class));
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    public Bus.BusToolEnvelopeReceipt postBusToolResult(String conversationId, Bus.PostBusToolResult req) throws ActeonException {
        return busSend("POST",
            "/v1/bus/conversations/" + "" + busSeg(conversationId) + "/tool-results",
            req, Bus.BusToolEnvelopeReceipt.class);
    }

    public Bus.BusToolResultLookup lookupBusToolResult(String callId, Bus.BusToolResultLookupParams params) throws ActeonException {
        java.util.LinkedHashMap<String, String> q = new java.util.LinkedHashMap<>();
        q.put("conversation_id", params.conversationId());
        if (params.cursor() != null) q.put("cursor", params.cursor());
        if (params.timeoutMs() != null) q.put("timeout_ms", params.timeoutMs().toString());
        String path = appendQuery(
            "/v1/bus/tool-calls/" + "" + busSeg(callId) + "/result",
            q);
        return busSend("GET", path, null, Bus.BusToolResultLookup.class);
    }

    // --------------- Phase 6b: Stream envelopes ---------------

    public Bus.BusStreamEnvelopeReceipt postBusStreamChunk(String conversationId, Bus.PostBusStreamChunk req) throws ActeonException {
        return busSend("POST",
            "/v1/bus/conversations/" + "" + busSeg(conversationId) + "/stream-chunks",
            req, Bus.BusStreamEnvelopeReceipt.class);
    }

    public Bus.BusStreamEnvelopeReceipt postBusStreamEnd(String conversationId, Bus.PostBusStreamEnd req) throws ActeonException {
        return busSend("POST",
            "/v1/bus/conversations/" + "" + busSeg(conversationId) + "/stream-end",
            req, Bus.BusStreamEnvelopeReceipt.class);
    }

    /**
     * Build the SSE consume URL for a stream. Plug it into your
     * preferred SSE client. Path segments are encoded the same way
     * the Rust + Python + Node + Go SDKs encode them.
     */
    public String busStreamConsumeUrl(String conversationId, String streamId) {
        return baseUrl + "/v1/bus/streams/"
            + ""
            + busSeg(conversationId) + "/" + busSeg(streamId);
    }

    /**
     * Consume a bus subscription via SSE
     * ({@code GET /v1/bus/subscribe/{subscriptionId}}). Returns a
     * {@link BusSseIterator} that yields typed
     * {@link Bus.BusConsumeItem}s. Server-side {@code bus.error}
     * events surface as {@code BusConsumeItem.Error}; SSE keep-alive
     * comments surface as {@code BusConsumeItem.KeepAlive} so callers
     * can use them as a liveness signal.
     *
     * <pre>{@code
     * try (BusSseIterator iter = client.consumeBusSubscription(
     *         "agent-A", "agents.demo.events", "earliest")) {
     *     while (iter.hasNext()) {
     *         switch (iter.next()) {
     *             case Bus.BusConsumeItem.Message m -> System.out.println(m.message().offset());
     *             case Bus.BusConsumeItem.Error e -> System.err.println(e.message());
     *             case Bus.BusConsumeItem.KeepAlive __ -> {}
     *         }
     *     }
     * }
     * }</pre>
     *
     * @param subscriptionId Subscription id (Kafka consumer group).
     * @param topic Full Kafka topic name ({@code namespace.tenant.name}).
     * @param from {@code "earliest"} or {@code "latest"}, or {@code null} for the server default.
     */
    public BusSseIterator consumeBusSubscription(
        String subscriptionId, String topic, String from
    ) throws ActeonException {
        java.util.LinkedHashMap<String, String> params = new java.util.LinkedHashMap<>();
        params.put("topic", topic);
        if (from != null) params.put("from", from);
        String path = appendQuery("/v1/bus/subscribe/" + busSeg(subscriptionId), params);
        InputStream body = openSseStream(path);
        return new BusSseIterator(body);
    }

    /**
     * Consume a bus subscription with best-effort reconnect on
     * disconnect. The caller iterates a single
     * {@link ReconnectingBusSseIterator} that transparently opens
     * fresh SSE streams from {@code latest} between connections,
     * yielding a {@link Bus.BusConsumeItem.Reconnected} boundary
     * item so callers can resync state.
     *
     * <p>Resume from {@code latest} means messages produced during
     * the disconnect window are dropped — workloads that need
     * lossless delivery should use Phase 2 durable subscriptions
     * with manual ack instead.
     *
     * @param subscriptionId Subscription id (Kafka consumer group).
     * @param topic Full Kafka topic name ({@code namespace.tenant.name}).
     * @param from {@code "earliest"} or {@code "latest"} for the first
     *     attempt; subsequent attempts always use {@code "latest"}.
     * @param reconnect Reconnect policy. Use {@link Bus.ReconnectConfig#defaults()}
     *     for the standard 500ms / 30s / forever shape.
     */
    public ReconnectingBusSseIterator consumeBusSubscription(
        String subscriptionId, String topic, String from, Bus.ReconnectConfig reconnect
    ) throws ActeonException {
        ReconnectingBusSseIterator.InnerOpener opener = (firstAttempt) -> {
            String effectiveFrom = firstAttempt ? from : "latest";
            return consumeBusSubscription(subscriptionId, topic, effectiveFrom);
        };
        return new ReconnectingBusSseIterator(opener, reconnect);
    }

    /**
     * Consume a typed stream via SSE
     * ({@code GET /v1/bus/streams/{ns}/{tenant}/{conversationId}/{streamId}}).
     * The server filters records by
     * {@code (envelope_kind, conversation_id, stream_id)}, so this
     * iterator only yields chunks for the requested stream id and
     * closes after the terminal {@code BusStreamItem.End}.
     *
     * <pre>{@code
     * try (BusStreamSseIterator iter = client.consumeBusStream(
     *         "agents", "demo", "thread-1", "stream-42")) {
     *     while (iter.hasNext()) {
     *         var item = iter.next();
     *         if (item instanceof Bus.BusStreamItem.Chunk c) {
     *             System.out.println(c.chunk().chunkSeq());
     *         } else if (item instanceof Bus.BusStreamItem.End) {
     *             break;
     *         }
     *     }
     * }
     * }</pre>
     */
    public BusStreamSseIterator consumeBusStream(String conversationId, String streamId) throws ActeonException {
        String path = "/v1/bus/streams/" + ""
            + busSeg(conversationId) + "/" + busSeg(streamId);
        InputStream body = openSseStream(path);
        return new BusStreamSseIterator(body);
    }

    /**
     * Open an SSE-flavoured GET against the given path and return the
     * raw response body. Caller wraps it in a typed iterator. Errors
     * surface as {@link HttpException} with the response body inlined.
     */
    private InputStream openSseStream(String path) throws ActeonException {
        try {
            HttpRequest.Builder builder = HttpRequest.newBuilder()
                .uri(URI.create(baseUrl + path))
                .header("Accept", "text/event-stream");
            if (apiKey != null && !apiKey.isEmpty()) {
                builder.header("Authorization", "Bearer " + apiKey);
            }
            HttpRequest request = builder.GET().build();
            HttpResponse<InputStream> response = httpClient.send(
                request, HttpResponse.BodyHandlers.ofInputStream());
            if (response.statusCode() == 200) {
                return response.body();
            }
            try (InputStream body = response.body()) {
                String errorBody = new String(body.readAllBytes(), StandardCharsets.UTF_8);
                throw new HttpException(
                    response.statusCode(), "bus SSE connection failed: " + errorBody);
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    // --------------- Phase 6c: HITL approvals ---------------

    public List<Bus.BusApprovalView> listBusApprovals(String status, String conversationId) throws ActeonException {
        java.util.LinkedHashMap<String, String> params = new java.util.LinkedHashMap<>();
        if (status != null) params.put("status", status);
        if (conversationId != null) params.put("conversation_id", conversationId);
        String path = appendQuery(
            "/v1/bus/approvals/" ,
            params);
        Bus.ListBusApprovalsResponse resp = busSend("GET", path, null, Bus.ListBusApprovalsResponse.class);
        return resp.approvals() == null ? List.of() : resp.approvals();
    }

    public Bus.BusApprovalView getBusApproval(String approvalId) throws ActeonException {
        return busSend("GET",
            "/v1/bus/approvals/" + "" + busSeg(approvalId),
            null, Bus.BusApprovalView.class);
    }

    public Bus.BusApprovalDecisionResponse approveBusApproval(String approvalId, Bus.BusApprovalDecision decision) throws ActeonException {
        return busSend("POST",
            "/v1/bus/approvals/" + "" + busSeg(approvalId) + "/approve",
            decision, Bus.BusApprovalDecisionResponse.class);
    }

    public Bus.BusApprovalDecisionResponse rejectBusApproval(String approvalId, Bus.BusApprovalDecision decision) throws ActeonException {
        return busSend("POST",
            "/v1/bus/approvals/" + "" + busSeg(approvalId) + "/reject",
            decision, Bus.BusApprovalDecisionResponse.class);
    }

    // =========================================================================
    // A2A protocol surface — mirrors the Rust/Python/Node/Go SDKs.
    // =========================================================================

    /**
     * Common A2A request-send path: build a request, send, and
     * dispatch the response either into the typed body or to the
     * structured-error path.
     *
     * @param method  HTTP method
     * @param path    URL path (already segment-encoded by caller)
     * @param body    request body to JSON-encode, or null for no body
     * @param skipAuth suppress the Authorization header
     */
    private <T> T a2aSend(
        String method,
        String path,
        Object body,
        Class<T> responseType,
        boolean skipAuth
    ) throws ActeonException {
        try {
            HttpRequest.Builder builder = a2aRequestBuilder(
                path, A2A.defaultHeaders(), skipAuth);
            HttpRequest.BodyPublisher publisher = (body == null)
                ? HttpRequest.BodyPublishers.noBody()
                : HttpRequest.BodyPublishers.ofString(
                    objectMapper.writeValueAsString(body));
            HttpRequest request = builder.method(method, publisher).build();
            HttpResponse<String> response = httpClient.send(
                request, HttpResponse.BodyHandlers.ofString());
            if (response.statusCode() >= 200 && response.statusCode() < 300) {
                if (responseType == Void.class
                    || response.body() == null
                    || response.body().isEmpty()) {
                    return null;
                }
                return objectMapper.readValue(response.body(), responseType);
            }
            // The A2A REST binding uses the standard
            // {"error": "..."} envelope. Map to ApiException so
            // callers can branch on it.
            String code = "A2A";
            String message = "a2a error (status " + response.statusCode() + ")";
            try {
                @SuppressWarnings("unchecked")
                Map<String, Object> err = objectMapper.readValue(
                    response.body(), Map.class);
                Object e = err.get("error");
                Object m = err.get("message");
                if (e instanceof String) message = (String) e;
                else if (m instanceof String) message = (String) m;
                Object c = err.get("code");
                if (c instanceof String) code = (String) c;
            } catch (IOException ignored) {
                /* fall through with raw status */
            }
            boolean retryable = response.statusCode() == 408
                || response.statusCode() == 425
                || response.statusCode() == 429
                || response.statusCode() >= 500;
            throw new ApiException(code, message, retryable);
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /** Overload of {@link #a2aSend} for the {@code Map<String, Object>}
     *  return type — the default A2A response shape. */
    @SuppressWarnings("unchecked")
    private Map<String, Object> a2aSendMap(
        String method, String path, Object body, boolean skipAuth
    ) throws ActeonException {
        return (Map<String, Object>) a2aSend(method, path, body, Map.class, skipAuth);
    }

    /** {@code POST /a2a/{namespace}/{tenant}/v1/message:send} —
     *  start a new A2A Task or continue an existing one. */
    public Map<String, Object> a2aSendMessage(Map<String, Object> message) throws ActeonException {
        Map<String, Object> body = new HashMap<>();
        body.put("message", message);
        String path = "/a2a/" + "v1/message:send";
        return a2aSendMap("POST", path, body, false);
    }

    /** {@code GET /a2a/{namespace}/{tenant}/v1/tasks/{id}} — read
     *  a Task by id. Throws {@code ApiException} with HTTP 404 when
     *  the task does not exist for the caller. */
    public Map<String, Object> a2aGetTask(String taskId) throws ActeonException {
        String path = "/a2a/" + "v1/tasks/" + A2A.segment(taskId);
        return a2aSendMap("GET", path, null, false);
    }

    /** {@code POST /a2a/{namespace}/{tenant}/v1/tasks/{id}:cancel}.
     *  The {@code :cancel} verb is part of the URL (spec §11) —
     *  the server splits it off in-handler. */
    public Map<String, Object> a2aCancelTask(String taskId) throws ActeonException {
        String path = "/a2a/" + "v1/tasks/"
            + A2A.segment(taskId) + ":cancel";
        return a2aSendMap("POST", path, null, false);
    }

    /** {@code POST .../v1/tasks/{id}/pushNotificationConfigs} —
     *  register or upsert a push-notification webhook for a Task. */
    public Map<String, Object> a2aSetPushConfig(String taskId, Map<String, Object> config) throws ActeonException {
        String path = "/a2a/" + "v1/tasks/" + A2A.segment(taskId)
            + "/pushNotificationConfigs";
        return a2aSendMap("POST", path, config, false);
    }

    /** {@code GET .../v1/tasks/{id}/pushNotificationConfigs} —
     *  list every config registered for the task. */
    @SuppressWarnings("unchecked")
    public List<Map<String, Object>> a2aListPushConfigs(String taskId) throws ActeonException {
        String path = "/a2a/" + "v1/tasks/" + A2A.segment(taskId)
            + "/pushNotificationConfigs";
        return (List<Map<String, Object>>) a2aSend(
            "GET", path, null, List.class, false);
    }

    /** {@code GET …/pushNotificationConfigs/{cfgId}} — read one
     *  config. */
    public Map<String, Object> a2aGetPushConfig(String taskId, String configId) throws ActeonException {
        String path = "/a2a/" + "v1/tasks/" + A2A.segment(taskId)
            + "/pushNotificationConfigs/" + A2A.segment(configId);
        return a2aSendMap("GET", path, null, false);
    }

    /** {@code DELETE …/pushNotificationConfigs/{cfgId}}. Throws
     *  {@code ApiException} with HTTP 404 when the config doesn't
     *  exist — the server never silently no-ops. */
    public void a2aDeletePushConfig(String taskId, String configId) throws ActeonException {
        String path = "/a2a/" + "v1/tasks/" + A2A.segment(taskId)
            + "/pushNotificationConfigs/" + A2A.segment(configId);
        a2aSend("DELETE", path, null, Void.class, false);
    }

    /** {@code GET /a2a/{namespace}/{tenant}/.well-known/agent.json}.
     *  Unauthenticated discovery endpoint — issued *without* the
     *  Authorization header per the A2A spec. */
    public Map<String, Object> a2aDiscoverAgent() throws ActeonException {
        String path = "/a2a/" + ".well-known/agent.json";
        return a2aSendMap("GET", path, null, false);
    }

    /** JSON-RPC {@code agent/getAuthenticatedExtendedCard} —
     *  authenticated discovery variant. Issued through the JSON-RPC
     *  envelope against {@code POST /a2a/{ns}/{tenant}} (the A2A
     *  spec defines no REST counterpart). The returned card has
     *  {@code capabilities.extendedAgentCard = true}. */
    @SuppressWarnings("unchecked")
    public Map<String, Object> a2aGetAuthenticatedExtendedCard() throws ActeonException {
        Map<String, Object> envelope = new HashMap<>();
        envelope.put("jsonrpc", "2.0");
        envelope.put("id", 1);
        envelope.put("method", "agent/getAuthenticatedExtendedCard");
        String path = "/a2a";
        Map<String, Object> reply = a2aSendMap("POST", path, envelope, false);
        // Unwrap the JSON-RPC envelope: error wins; missing result is
        // an error too.
        Object error = reply.get("error");
        if (error instanceof Map) {
            Map<String, Object> err = (Map<String, Object>) error;
            Object code = err.get("code");
            Object message = err.get("message");
            throw new ApiException(
                code != null ? code.toString() : "JSONRPC",
                message != null ? message.toString() : "JSON-RPC error",
                false
            );
        }
        Object result = reply.get("result");
        if (!(result instanceof Map)) {
            throw new ApiException(
                "JSONRPC",
                "JSON-RPC reply had neither result nor error",
                false
            );
        }
        return (Map<String, Object>) result;
    }

    // =========================================================================
    // Worker task queues (`/v1/queues`) — mirrors the Go/Python/Node SDKs.
    // =========================================================================

    /**
     * Percent-encode a single path segment. Mirrors {@code busSeg} /
     * {@code A2A.segment} — queue names and task ids are opaque
     * strings on the queue REST surface.
     */
    private static String queueSeg(String s) {
        return URLEncoder.encode(s, StandardCharsets.UTF_8);
    }

    /**
     * Send a queue request, parse the response into {@code clazz}, or
     * throw a typed {@link ApiException} when the server returns a
     * structured Acteon-shaped error body. Mirrors {@code busSend},
     * but marks transient HTTP statuses (408 / 429 / 5xx) retryable —
     * workers lean on {@code isRetryable} to keep polling through
     * blips.
     */
    private <T> T queueSend(String method, String path, Object body, Class<T> clazz) throws ActeonException {
        HttpResponse<String> response = queueExecute(method, path, body);
        if (response.statusCode() < 200 || response.statusCode() >= 300) {
            throw queueError(response);
        }
        try {
            return objectMapper.readValue(response.body(), clazz);
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        }
    }

    private HttpResponse<String> queueExecute(String method, String path, Object body) throws ActeonException {
        try {
            String requestBody = body == null ? null : objectMapper.writeValueAsString(body);
            HttpRequest.Builder builder = requestBuilder(path);
            HttpRequest request = switch (method) {
                case "POST" -> builder.POST(requestBody == null
                    ? HttpRequest.BodyPublishers.noBody()
                    : HttpRequest.BodyPublishers.ofString(requestBody)).build();
                case "GET" -> builder.GET().build();
                default -> throw new IllegalArgumentException("unsupported method: " + method);
            };
            return httpClient.send(request, HttpResponse.BodyHandlers.ofString());
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Map an Acteon-shaped error body to a typed exception. The queue
     * handlers emit either {@code {"code":..., "message":...}} (the
     * generic shape) or {@code {"error":"..."}}; accept both.
     */
    private ActeonException queueError(HttpResponse<String> response) {
        try {
            Map<String, Object> errorBody = objectMapper.readValue(response.body(),
                new TypeReference<Map<String, Object>>() {});
            String message = (String) errorBody.getOrDefault("error",
                errorBody.getOrDefault("message",
                    "queue error (status " + response.statusCode() + ")"));
            String code = (String) errorBody.getOrDefault("code", "QUEUE");
            boolean retryable = response.statusCode() == 408
                || response.statusCode() == 429
                || response.statusCode() >= 500;
            return new ApiException(code, message, retryable);
        } catch (IOException e) {
            return new HttpException(response.statusCode(), response.body());
        }
    }

    /**
     * Enqueues a task onto a worker queue
     * ({@code POST /v1/queues/{queue}/tasks}). Returns the created
     * task (status {@code pending}).
     */
    public Queues.WorkerTask enqueueTask(String queue, Queues.EnqueueTaskRequest req) throws ActeonException {
        return queueSend("POST", "/v1/queues/" + queueSeg(queue) + "/tasks",
            req, Queues.WorkerTask.class);
    }

    /**
     * Leases up to {@code req.maxTasks()} tasks from a queue
     * ({@code POST /v1/queues/{queue}/poll}). Returns the leased
     * tasks — empty (not an error) when the queue has no leasable
     * tasks. Each returned task carries the {@code leaseToken}
     * required for heartbeat / complete / fail.
     */
    public List<Queues.WorkerTask> pollTasks(String queue, Queues.PollTasksRequest req) throws ActeonException {
        Queues.TaskListResponse resp = queueSend("POST",
            "/v1/queues/" + queueSeg(queue) + "/poll",
            req, Queues.TaskListResponse.class);
        return resp.tasks() == null ? List.of() : resp.tasks();
    }

    /**
     * Extends a leased task's lease
     * ({@code POST /v1/queues/tasks/{taskId}/heartbeat}). Returns the
     * updated task with the new {@code leaseExpiresAt}.
     */
    public Queues.WorkerTask heartbeatTask(String taskId, Queues.HeartbeatTaskRequest req) throws ActeonException {
        return queueSend("POST", "/v1/queues/tasks/" + queueSeg(taskId) + "/heartbeat",
            req, Queues.WorkerTask.class);
    }

    /**
     * Reports a leased task as successfully completed with a result
     * ({@code POST /v1/queues/tasks/{taskId}/complete}).
     */
    public Queues.WorkerTask completeTask(String taskId, Queues.CompleteTaskRequest req) throws ActeonException {
        return queueSend("POST", "/v1/queues/tasks/" + queueSeg(taskId) + "/complete",
            req, Queues.WorkerTask.class);
    }

    /**
     * Reports a leased task as failed
     * ({@code POST /v1/queues/tasks/{taskId}/fail}). Retryable
     * failures within the attempt budget re-queue the task with
     * backoff; non-retryable failures are terminal.
     */
    public Queues.WorkerTask failTask(String taskId, Queues.FailTaskRequest req) throws ActeonException {
        return queueSend("POST", "/v1/queues/tasks/" + queueSeg(taskId) + "/fail",
            req, Queues.WorkerTask.class);
    }

    /**
     * Fetches a single task ({@code GET /v1/queues/tasks/{taskId}}).
     * Returns an empty Optional if the task does not exist (404),
     * matching the {@code getRecurring} convention.
     */
    public Optional<Queues.WorkerTask> getTask(String taskId) throws ActeonException {
        java.util.LinkedHashMap<String, String> params = new java.util.LinkedHashMap<>();

        String path = appendQuery("/v1/queues/tasks/" + queueSeg(taskId), params);

        HttpResponse<String> response = queueExecute("GET", path, null);
        if (response.statusCode() == 404) {
            return Optional.empty();
        }
        if (response.statusCode() < 200 || response.statusCode() >= 300) {
            throw queueError(response);
        }
        try {
            return Optional.of(objectMapper.readValue(response.body(), Queues.WorkerTask.class));
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        }
    }

    /**
     * Lists a queue's tasks ({@code GET /v1/queues/{queue}/tasks}).
     *
     * @param queue queue name
     * @param status optional lifecycle status filter (see the
     *     {@code Queues.TASK_STATUS_*} constants); pass {@code null}
     *     for all statuses
     */
    public List<Queues.WorkerTask> listTasks(String queue, String status) throws ActeonException {
        java.util.LinkedHashMap<String, String> params = new java.util.LinkedHashMap<>();

        if (status != null && !status.isEmpty()) {
            params.put("status", status);
        }
        String path = appendQuery("/v1/queues/" + queueSeg(queue) + "/tasks", params);
        Queues.TaskListResponse resp = queueSend("GET", path, null, Queues.TaskListResponse.class);
        return resp.tasks() == null ? List.of() : resp.tasks();
    }
}
