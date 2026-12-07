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


abstract class ActeonClientObservability extends ActeonClientPolicies {
    protected ActeonClientObservability(String baseUrl, String apiKey, Duration timeout) {
        super(baseUrl, apiKey, timeout);
    }

    protected ActeonClientObservability(String baseUrl, String apiKey, Duration timeout, ActeonClient.TlsConfig tlsConfig) {
        super(baseUrl, apiKey, timeout, tlsConfig);
    }

    // =========================================================================
    // Provider Health
    // =========================================================================

    /**
     * Lists health and metrics for all providers.
     *
     * @return health status and metrics for all registered providers
     * @throws ActeonException if the request fails
     */
    public ListProviderHealthResponse listProviderHealth() throws ActeonException {
        try {
            HttpRequest request = requestBuilder("/v1/providers/health")
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return objectMapper.readValue(response.body(), ListProviderHealthResponse.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to list provider health");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    // =========================================================================
    // WASM Plugins
    // =========================================================================

    /**
     * Lists all registered WASM plugins.
     */
    public ListPluginsResponse listPlugins() throws ActeonException {
        try {
            HttpRequest request = requestBuilder("/v1/plugins")
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return objectMapper.readValue(response.body(), ListPluginsResponse.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to list plugins");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Registers a new WASM plugin.
     */
    public WasmPlugin registerPlugin(RegisterPluginRequest req) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(req);
            HttpRequest request = requestBuilder("/v1/plugins")
                .POST(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200 || response.statusCode() == 201) {
                return objectMapper.readValue(response.body(), WasmPlugin.class);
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

    /**
     * Gets details of a registered WASM plugin by name.
     */
    public Optional<WasmPlugin> getPlugin(String name) throws ActeonException {
        try {
            String path = "/v1/plugins/" + URLEncoder.encode(name, StandardCharsets.UTF_8);

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return Optional.of(objectMapper.readValue(response.body(), WasmPlugin.class));
            } else if (response.statusCode() == 404) {
                return Optional.empty();
            } else {
                throw new HttpException(response.statusCode(), "Failed to get plugin");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Unregisters (deletes) a WASM plugin by name.
     */
    public void deletePlugin(String name) throws ActeonException {
        try {
            String path = "/v1/plugins/" + URLEncoder.encode(name, StandardCharsets.UTF_8);

            HttpRequest request = requestBuilder(path)
                .DELETE()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 204) {
                return;
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Plugin not found: " + name);
            } else {
                throw new HttpException(response.statusCode(), "Failed to delete plugin");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Test-invokes a WASM plugin.
     */
    public PluginInvocationResponse invokePlugin(String name, PluginInvocationRequest req) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(req);
            String path = "/v1/plugins/" + URLEncoder.encode(name, StandardCharsets.UTF_8) + "/invoke";
            HttpRequest request = requestBuilder(path)
                .POST(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return objectMapper.readValue(response.body(), PluginInvocationResponse.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Plugin not found: " + name);
            } else {
                throw new HttpException(response.statusCode(), "Failed to invoke plugin: " + name);
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    // =========================================================================
    // Compliance (SOC2/HIPAA)
    // =========================================================================

    /**
     * Gets the current compliance configuration status.
     *
     * @return the compliance status
     */
    public ComplianceStatus getComplianceStatus() throws ActeonException {
        try {
            HttpRequest request = requestBuilder("/v1/compliance/status")
                    .GET()
                    .build();
            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());
            if (response.statusCode() == 200) {
                return objectMapper.readValue(response.body(), ComplianceStatus.class);
            }
            throw new HttpException(response.statusCode(), "Failed to get compliance status");
        } catch (IOException e) {
            throw new ConnectionException("Failed to connect: " + e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Verifies the integrity of the audit hash chain for a namespace/tenant pair.
     *
     * @param req the verification request
     * @return the verification result
     */
    public HashChainVerification verifyAuditChain(VerifyHashChainRequest req) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(req);
            HttpRequest request = requestBuilder("/v1/audit/verify")
                    .POST(HttpRequest.BodyPublishers.ofString(body))
                    .header("Content-Type", "application/json")
                    .build();
            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());
            if (response.statusCode() == 200) {
                return objectMapper.readValue(response.body(), HashChainVerification.class);
            }
            throw new HttpException(response.statusCode(), "Failed to verify audit chain");
        } catch (IOException e) {
            throw new ConnectionException("Failed to connect: " + e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    // =========================================================================
    // Chains (Task Chain Orchestration)
    // =========================================================================

    /**
     * Lists chain executions filtered by optional status within the credential context.
     *
     * @param status    optional status filter ({@code "running"}, {@code "completed"},
     *                  {@code "failed"}, {@code "cancelled"}, {@code "timed_out"})
     */
    public ListChainsResponse listChains(String status) throws ActeonException {
        try {
            List<String> params = new ArrayList<>();

            if (status != null) {
                params.add("status=" + URLEncoder.encode(status, StandardCharsets.UTF_8));
            }

            String path = "/v1/chains?" + String.join("&", params);
            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, ListChainsResponse.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to list chains");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Gets full details of a chain execution including step results.
     *
     * @param chainId   chain execution ID
     */
    public Optional<ChainDetailResponse> getChain(String chainId) throws ActeonException {
        try {
            String path = "/v1/chains/" + URLEncoder.encode(chainId, StandardCharsets.UTF_8)
                ;

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return Optional.of(parseResponse(response, ChainDetailResponse.class));
            } else if (response.statusCode() == 404) {
                return Optional.empty();
            } else {
                throw new HttpException(response.statusCode(), "Failed to get chain");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Cancels a running chain execution.
     *
     * @param chainId chain execution ID
     * @param request cancel request containing namespace, tenant, and optional reason
     */
    public ChainDetailResponse cancelChain(String chainId, CancelChainRequest request) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(request);
            HttpRequest httpReq = requestBuilder("/v1/chains/" + URLEncoder.encode(chainId, StandardCharsets.UTF_8) + "/cancel")
                .POST(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(httpReq, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, ChainDetailResponse.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Chain not found: " + chainId);
            } else if (response.statusCode() == 409) {
                throw new HttpException(response.statusCode(), "Chain is not running");
            } else {
                throw new HttpException(response.statusCode(), "Failed to cancel chain");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Gets the DAG representation for a running chain instance.
     *
     * @param chainId   chain execution ID
     */
    public DagResponse getChainDag(String chainId) throws ActeonException {
        try {
            String path = "/v1/chains/" + URLEncoder.encode(chainId, StandardCharsets.UTF_8)
                + "/dag";

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, DagResponse.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Chain not found: " + chainId);
            } else {
                throw new HttpException(response.statusCode(), "Failed to get chain DAG");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Gets the DAG representation for a chain definition (config only).
     *
     * @param name chain configuration name
     */
    public DagResponse getChainDefinitionDag(String name) throws ActeonException {
        try {
            String path = "/v1/chains/definitions/" + URLEncoder.encode(name, StandardCharsets.UTF_8) + "/dag";

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, DagResponse.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Chain definition not found: " + name);
            } else {
                throw new HttpException(response.statusCode(), "Failed to get chain definition DAG");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Gets the retry history for a chain execution.
     *
     * @param chainId   chain execution ID
     */
    public ChainHistoryResponse getChainHistory(String chainId) throws ActeonException {
        try {
            String path = "/v1/chains/" + URLEncoder.encode(chainId, StandardCharsets.UTF_8)
                + "/history";

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, ChainHistoryResponse.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Chain not found: " + chainId);
            } else {
                throw new HttpException(response.statusCode(), "Failed to get chain history");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    // =========================================================================
    // Dead-Letter Queue (DLQ)
    // =========================================================================

    /** Follow nextCursor even when a bounded page contains no matching entries. */
    public DlqRecovery.Page dlqEntries(String cursor, int limit, boolean includeResolved) throws ActeonException {
        String path = "/v1/dlq/entries?limit=" + limit + "&include_resolved=" + includeResolved;
        if (cursor != null) path += "&cursor=" + java.net.URLEncoder.encode(cursor, java.nio.charset.StandardCharsets.UTF_8);
        return dlqRequest(path, null, null, DlqRecovery.Page.class);
    }
    public DlqRecovery.Entry dlqEntry(String id) throws ActeonException {
        return dlqRequest(dlqEntryPath(id), null, null, DlqRecovery.Entry.class);
    }
    /** Reuse requestId to recover a lost claim response before expiry. */
    public DlqRecovery.Claim dlqClaim(String id, DlqRecovery.ClaimRequest request) throws ActeonException {
        return dlqRequest(dlqEntryPath(id) + "/claim", request, null, DlqRecovery.Claim.class);
    }
    /** Uses current dispatch admission. Inspect/reconcile uncertain attempts. */
    public DlqRecovery.Entry dlqReplay(String id, String claimToken, List<PermitReference> permits) throws ActeonException {
        return dlqRequest(dlqEntryPath(id) + "/replay", Map.of("claim_token", claimToken), permits, DlqRecovery.Entry.class);
    }
    public DlqRecovery.Entry dlqAcknowledge(String id, DlqRecovery.AcknowledgeRequest request) throws ActeonException {
        return dlqRequest(dlqEntryPath(id) + "/acknowledge", request, null, DlqRecovery.Entry.class);
    }
    public DlqRecovery.Entry dlqDiscard(String id, DlqRecovery.DiscardRequest request) throws ActeonException {
        return dlqRequest(dlqEntryPath(id) + "/discard", request, null, DlqRecovery.Entry.class);
    }
    /** Records independent evidence without dispatching an action. */
    public DlqRecovery.Entry dlqResolve(String id, DlqRecovery.ResolveRequest request) throws ActeonException {
        return dlqRequest(dlqEntryPath(id) + "/resolve", request, null, DlqRecovery.Entry.class);
    }
    private String dlqEntryPath(String id) {
        if (id == null || id.isEmpty() || id.equals(".") || id.equals("..")) throw new IllegalArgumentException("invalid dead-letter ID");
        return "/v1/dlq/entries/" + java.net.URLEncoder.encode(id, java.nio.charset.StandardCharsets.UTF_8).replace("+", "%20");
    }
    private <T> T dlqRequest(String path, Object body, List<PermitReference> permits, Class<T> type) throws ActeonException {
        try {
            var builder = requestBuilder(path);
            if (body == null) builder.GET();
            else builder.POST(HttpRequest.BodyPublishers.ofString(objectMapper.writeValueAsString(body)));
            if (permits != null) builder.header("x-acteon-execution-permits", objectMapper.writeValueAsString(permits));
            var response = httpClient.send(builder.build(), HttpResponse.BodyHandlers.ofString());
            if (response.statusCode() != 200) throw new HttpException(response.statusCode(), response.body());
            return parseResponse(response, type);
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Gets dead-letter queue statistics.
     */
    public DlqStatsResponse dlqStats() throws ActeonException {
        try {
            HttpRequest request = requestBuilder("/v1/dlq/stats")
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, DlqStatsResponse.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to get DLQ stats");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Legacy endpoint: current servers return 410. Use explicit recovery operations.
     */
    public DlqDrainResponse dlqDrain() throws ActeonException {
        try {
            HttpRequest request = requestBuilder("/v1/dlq/drain")
                .POST(HttpRequest.BodyPublishers.noBody())
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, DlqDrainResponse.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Dead-letter queue is not enabled");
            } else {
                throw new HttpException(response.statusCode(), "Failed to drain DLQ");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    // =========================================================================
    // Subscribe (SSE -- Entity-specific)
    // =========================================================================

    /**
     * Subscribes to real-time events for a specific entity via Server-Sent Events.
     *
     * <p>Returns an {@link SseEventIterator} that lazily reads SSE events from the
     * server. The iterator should be closed when no longer needed.</p>
     *
     * <p>Example usage:</p>
     * <pre>{@code
     * SubscribeOptions opts = new SubscribeOptions("ns", "tenant-1");
     * try (SseEventIterator events = client.subscribe("chain", "chain-42", opts)) {
     *     while (events.hasNext()) {
     *         SseEvent event = events.next();
     *         System.out.println(event.getEvent() + ": " + event.getData());
     *     }
     * }
     * }</pre>
     *
     * @param entityType entity type ({@code "chain"}, {@code "group"}, or {@code "action"})
     * @param entityId   entity identifier
     * @param options    subscribe options (namespace, tenant, include_history)
     */
    public SseEventIterator subscribe(String entityType, String entityId, SubscribeOptions options) throws ActeonException {
        try {
            List<String> params = new ArrayList<>();
            if (options != null) {

                if (options.getIncludeHistory() != null) {
                    params.add("include_history=" + options.getIncludeHistory());
                }
            }

            String path = "/v1/subscribe/"
                + URLEncoder.encode(entityType, StandardCharsets.UTF_8) + "/"
                + URLEncoder.encode(entityId, StandardCharsets.UTF_8);
            if (!params.isEmpty()) {
                path += "?" + String.join("&", params);
            }

            HttpRequest.Builder builder = HttpRequest.newBuilder()
                .uri(URI.create(baseUrl + path))
                .header("Accept", "text/event-stream");

            if (apiKey != null && !apiKey.isEmpty()) {
                builder.header("Authorization", "Bearer " + apiKey);
            }

            HttpRequest request = builder.GET().build();

            HttpResponse<InputStream> response = httpClient.send(request, HttpResponse.BodyHandlers.ofInputStream());

            if (response.statusCode() == 200) {
                return new SseEventIterator(response.body());
            } else {
                // Read the error body and close the stream.
                try (InputStream body = response.body()) {
                    String errorBody = new String(body.readAllBytes(), StandardCharsets.UTF_8);
                    throw new HttpException(response.statusCode(), "Subscribe failed: " + errorBody);
                }
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    // =========================================================================
    // Analytics
    // =========================================================================

    /**
     * Queries analytics data from the Acteon server.
     *
     * @param query analytics query parameters including the required metric
     * @return analytics response with time-series buckets and/or top entries
     */
    public AnalyticsResponse queryAnalytics(AnalyticsQuery query) throws ActeonException {
        try {
            StringBuilder path = new StringBuilder("/v1/analytics");
            List<String> params = new ArrayList<>();

            if (query != null) {
                if (query.getMetric() != null) {
                    params.add("metric=" + URLEncoder.encode(query.getMetric(), StandardCharsets.UTF_8));
                }

                if (query.getProvider() != null) {
                    params.add("provider=" + URLEncoder.encode(query.getProvider(), StandardCharsets.UTF_8));
                }
                if (query.getActionType() != null) {
                    params.add("action_type=" + URLEncoder.encode(query.getActionType(), StandardCharsets.UTF_8));
                }
                if (query.getOutcome() != null) {
                    params.add("outcome=" + URLEncoder.encode(query.getOutcome(), StandardCharsets.UTF_8));
                }
                if (query.getInterval() != null) {
                    params.add("interval=" + URLEncoder.encode(query.getInterval(), StandardCharsets.UTF_8));
                }
                if (query.getFrom() != null) {
                    params.add("from=" + URLEncoder.encode(query.getFrom(), StandardCharsets.UTF_8));
                }
                if (query.getTo() != null) {
                    params.add("to=" + URLEncoder.encode(query.getTo(), StandardCharsets.UTF_8));
                }
                if (query.getGroupBy() != null) {
                    params.add("group_by=" + URLEncoder.encode(query.getGroupBy(), StandardCharsets.UTF_8));
                }
                if (query.getTopN() != null) {
                    params.add("top_n=" + query.getTopN());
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
                return objectMapper.readValue(response.body(), AnalyticsResponse.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to query analytics");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    // =========================================================================
    // Rule Coverage
    // =========================================================================

    /**
     * Analyzes rule coverage by querying the server's aggregation endpoint.
     *
     * <p>The server groups audit records by
     * (namespace, tenant, provider, action_type, matched_rule) and
     * cross-references the result with the currently-loaded rule set.
     * No raw audit records are transferred over the wire.</p>
     *
     * @param query Coverage query options (may be null for defaults).
     * @return A coverage report with per-combination statistics.
     * @throws ActeonException If a network or server error occurs.
     */
    public CoverageReport rulesCoverage(CoverageQuery query) throws ActeonException {
        try {
            StringBuilder path = new StringBuilder("/v1/rules/coverage");
            List<String> params = new ArrayList<>();

            if (query != null) {

                if (query.getFrom() != null) {
                    params.add("from=" + URLEncoder.encode(query.getFrom(), StandardCharsets.UTF_8));
                }
                if (query.getTo() != null) {
                    params.add("to=" + URLEncoder.encode(query.getTo(), StandardCharsets.UTF_8));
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
                return parseResponse(response, CoverageReport.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to get rule coverage");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    // =========================================================================
    // Stream (SSE -- General)
    // =========================================================================

    /**
     * Opens a general-purpose SSE stream for real-time action outcomes.
     *
     * <p>Returns an {@link SseEventIterator} that lazily reads SSE events from the
     * server. The iterator should be closed when no longer needed.</p>
     *
     * <p>Example usage:</p>
     * <pre>{@code
     * StreamOptions opts = new StreamOptions();
     * opts.setNamespace("alerts");
     * opts.setOutcome("failed");
     * try (SseEventIterator events = client.stream(opts)) {
     *     while (events.hasNext()) {
     *         SseEvent event = events.next();
     *         System.out.println(event.getEvent() + ": " + event.getData());
     *     }
     * }
     * }</pre>
     *
     * @param options stream filter options (namespace, action_type, outcome, event_type, etc.)
     */
    public SseEventIterator stream(StreamOptions options) throws ActeonException {
        try {
            List<String> params = new ArrayList<>();
            String lastEventId = null;

            if (options != null) {

                if (options.getActionType() != null) {
                    params.add("action_type=" + URLEncoder.encode(options.getActionType(), StandardCharsets.UTF_8));
                }
                if (options.getOutcome() != null) {
                    params.add("outcome=" + URLEncoder.encode(options.getOutcome(), StandardCharsets.UTF_8));
                }
                if (options.getEventType() != null) {
                    params.add("event_type=" + URLEncoder.encode(options.getEventType(), StandardCharsets.UTF_8));
                }
                if (options.getChainId() != null) {
                    params.add("chain_id=" + URLEncoder.encode(options.getChainId(), StandardCharsets.UTF_8));
                }
                if (options.getGroupId() != null) {
                    params.add("group_id=" + URLEncoder.encode(options.getGroupId(), StandardCharsets.UTF_8));
                }
                if (options.getActionId() != null) {
                    params.add("action_id=" + URLEncoder.encode(options.getActionId(), StandardCharsets.UTF_8));
                }
                lastEventId = options.getLastEventId();
            }

            String path = "/v1/stream";
            if (!params.isEmpty()) {
                path += "?" + String.join("&", params);
            }

            HttpRequest.Builder builder = HttpRequest.newBuilder()
                .uri(URI.create(baseUrl + path))
                .header("Accept", "text/event-stream");

            if (apiKey != null && !apiKey.isEmpty()) {
                builder.header("Authorization", "Bearer " + apiKey);
            }

            if (lastEventId != null) {
                builder.header("Last-Event-ID", lastEventId);
            }

            HttpRequest request = builder.GET().build();

            HttpResponse<InputStream> response = httpClient.send(request, HttpResponse.BodyHandlers.ofInputStream());

            if (response.statusCode() == 200) {
                return new SseEventIterator(response.body());
            } else {
                // Read the error body and close the stream.
                try (InputStream body = response.body()) {
                    String errorBody = new String(body.readAllBytes(), StandardCharsets.UTF_8);
                    throw new HttpException(response.statusCode(), "Stream failed: " + errorBody);
                }
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

}
