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


abstract class ActeonClientPolicies extends ActeonClientOperations {
    protected ActeonClientPolicies(String baseUrl, String apiKey, Duration timeout) {
        super(baseUrl, apiKey, timeout);
    }

    protected ActeonClientPolicies(String baseUrl, String apiKey, Duration timeout, ActeonClient.TlsConfig tlsConfig) {
        super(baseUrl, apiKey, timeout, tlsConfig);
    }

    // =========================================================================
    // Quotas
    // =========================================================================

    /**
     * Creates a quota policy.
     */
    public QuotaPolicy createQuota(CreateQuotaRequest req) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(req);
            HttpRequest request = requestBuilder("/v1/quotas")
                .POST(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 201) {
                return parseResponse(response, QuotaPolicy.class);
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
     * Fetches the first bounded quota page in the credential scope.
     * Follow getNextCursor() even on empty pages using the paging overload. Pass "generic" as the provider filter to
     * match only policies without a provider scope, or a provider
     * name (e.g. "slack") to match only per-provider policies. The
     * principal filter matches policies scoped to a given caller.
     */
    public ListQuotasResponse listQuotas(String provider, String principal) throws ActeonException {
        return listQuotas(provider, principal, null, null, null);
    }

    /** Fetch one bounded page; follow nextCursor even on empty pages, preserving filters and limits. */
    public ListQuotasResponse listQuotas(String provider, String principal, Integer limit, Integer offset, String cursor) throws ActeonException {
        try {
            List<String> params = new ArrayList<>();
            if (limit != null) params.add("limit=" + limit);
            if (offset != null) params.add("offset=" + offset);
            if (cursor != null) params.add("cursor=" + URLEncoder.encode(cursor, StandardCharsets.UTF_8));

            if (provider != null) {
                params.add("provider=" + URLEncoder.encode(provider, StandardCharsets.UTF_8));
            }
            if (principal != null) {
                params.add("principal=" + URLEncoder.encode(principal, StandardCharsets.UTF_8));
            }

            String path = "/v1/quotas";
            if (!params.isEmpty()) {
                path += "?" + String.join("&", params);
            }

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, ListQuotasResponse.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to list quotas");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Gets a single quota policy by ID.
     */
    public Optional<QuotaPolicy> getQuota(String quotaId) throws ActeonException {
        try {
            String path = "/v1/quotas/" + URLEncoder.encode(quotaId, StandardCharsets.UTF_8);

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return Optional.of(parseResponse(response, QuotaPolicy.class));
            } else if (response.statusCode() == 404) {
                return Optional.empty();
            } else {
                throw new HttpException(response.statusCode(), "Failed to get quota");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Updates a quota policy.
     */
    public QuotaPolicy updateQuota(String quotaId, UpdateQuotaRequest update) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(update);
            HttpRequest request = requestBuilder("/v1/quotas/" + URLEncoder.encode(quotaId, StandardCharsets.UTF_8))
                .PUT(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, QuotaPolicy.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Quota not found: " + quotaId);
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
     * Deletes a quota policy.
     */
    public void deleteQuota(String quotaId) throws ActeonException {
        try {
            String path = "/v1/quotas/" + URLEncoder.encode(quotaId, StandardCharsets.UTF_8)
                ;

            HttpRequest request = requestBuilder(path)
                .DELETE()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 204) {
                return;
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Quota not found: " + quotaId);
            } else {
                throw new HttpException(response.statusCode(), "Failed to delete quota");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Gets current usage statistics for a quota policy.
     */
    public QuotaUsage getQuotaUsage(String quotaId) throws ActeonException {
        try {
            String path = "/v1/quotas/" + URLEncoder.encode(quotaId, StandardCharsets.UTF_8) + "/usage";

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, QuotaUsage.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Quota not found: " + quotaId);
            } else {
                throw new HttpException(response.statusCode(), "Failed to get quota usage");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    // =========================================================================
    // Silences
    // =========================================================================

    /**
     * Creates a silence. Supply either {@code endsAt} or
     * {@code durationSeconds} on the request.
     */
    public Silence createSilence(CreateSilenceRequest req) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(req);
            HttpRequest request = requestBuilder("/v1/silences")
                .POST(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 201) {
                return parseResponse(response, Silence.class);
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
     * Lists silences, optionally filtered by namespace, tenant, or
     * whether to include expired silences.
     */
    public ListSilencesResponse listSilences(boolean includeExpired) throws ActeonException {
        try {
            List<String> params = new ArrayList<>();

            if (includeExpired) {
                params.add("include_expired=true");
            }

            String path = "/v1/silences";
            if (!params.isEmpty()) {
                path += "?" + String.join("&", params);
            }

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, ListSilencesResponse.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to list silences");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Fetches a single silence by ID. Returns an empty Optional if
     * the silence does not exist (404).
     */
    public Optional<Silence> getSilence(String silenceId) throws ActeonException {
        try {
            String path = "/v1/silences/" + URLEncoder.encode(silenceId, StandardCharsets.UTF_8);

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return Optional.of(parseResponse(response, Silence.class));
            } else if (response.statusCode() == 404) {
                return Optional.empty();
            } else {
                throw new HttpException(response.statusCode(), "Failed to get silence");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Extends a silence or edits its comment. Matchers are immutable
     * — to change them, expire the silence and create a new one.
     */
    public Silence updateSilence(String silenceId, UpdateSilenceRequest update) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(update);
            HttpRequest request = requestBuilder("/v1/silences/" + URLEncoder.encode(silenceId, StandardCharsets.UTF_8))
                .PUT(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, Silence.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Silence not found: " + silenceId);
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
     * Expires a silence immediately (soft-expire). The record stays
     * queryable for audit-trail purposes.
     */
    public void deleteSilence(String silenceId) throws ActeonException {
        try {
            String path = "/v1/silences/" + URLEncoder.encode(silenceId, StandardCharsets.UTF_8);

            HttpRequest request = requestBuilder(path)
                .DELETE()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 204) {
                return;
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Silence not found: " + silenceId);
            } else {
                throw new HttpException(response.statusCode(), "Failed to delete silence");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    // =========================================================================
    // Time Intervals
    // =========================================================================

    /**
     * Creates a tenant-scoped time interval that rules can reference
     * via {@code mute_time_intervals} or {@code active_time_intervals}.
     */
    public TimeInterval createTimeInterval(CreateTimeIntervalRequest req) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(req);
            HttpRequest request = requestBuilder("/v1/time-intervals")
                .POST(HttpRequest.BodyPublishers.ofString(body))
                .build();
            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());
            if (response.statusCode() == 201) {
                return parseResponse(response, TimeInterval.class);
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
     * Lists time intervals filtered by namespace and/or tenant.
     */
    public ListTimeIntervalsResponse listTimeIntervals() throws ActeonException {
        try {
            List<String> params = new ArrayList<>();

            String path = "/v1/time-intervals";
            if (!params.isEmpty()) {
                path += "?" + String.join("&", params);
            }
            HttpRequest request = requestBuilder(path).GET().build();
            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());
            if (response.statusCode() == 200) {
                return parseResponse(response, ListTimeIntervalsResponse.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to list time intervals");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Fetches a single time interval. Returns an empty Optional on 404.
     */
    public Optional<TimeInterval> getTimeInterval(String name) throws ActeonException {
        try {
            String path = "/v1/time-intervals/"
                + URLEncoder.encode(name, StandardCharsets.UTF_8);
            HttpRequest request = requestBuilder(path).GET().build();
            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());
            if (response.statusCode() == 200) {
                return Optional.of(parseResponse(response, TimeInterval.class));
            } else if (response.statusCode() == 404) {
                return Optional.empty();
            } else {
                throw new HttpException(response.statusCode(), "Failed to get time interval");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Updates a time interval's ranges, location, or description.
     */
    public TimeInterval updateTimeInterval(String name, UpdateTimeIntervalRequest update) throws ActeonException {
        try {
            String path = "/v1/time-intervals/"
                + URLEncoder.encode(name, StandardCharsets.UTF_8);
            String body = objectMapper.writeValueAsString(update);
            HttpRequest request = requestBuilder(path)
                .PUT(HttpRequest.BodyPublishers.ofString(body))
                .build();
            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());
            if (response.statusCode() == 200) {
                return parseResponse(response, TimeInterval.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Time interval not found: " + name);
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
     * Deletes a time interval.
     */
    public void deleteTimeInterval(String name) throws ActeonException {
        try {
            String path = "/v1/time-intervals/"
                + URLEncoder.encode(name, StandardCharsets.UTF_8);
            HttpRequest request = requestBuilder(path).DELETE().build();
            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());
            if (response.statusCode() == 204) {
                return;
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Time interval not found: " + name);
            } else {
                throw new HttpException(response.statusCode(), "Failed to delete time interval");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    // =========================================================================
    // Retention Policies
    // =========================================================================

    /**
     * Creates a retention policy.
     */
    public RetentionPolicy createRetention(CreateRetentionRequest req) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(req);
            HttpRequest request = requestBuilder("/v1/retention")
                .POST(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 201) {
                return parseResponse(response, RetentionPolicy.class);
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
     * Fetches the first bounded page. Follow getNextCursor() even when policies is empty.
     */
    public ListRetentionResponse listRetention(Integer limit, Integer offset) throws ActeonException {
        return listRetention(limit, offset, null);
    }

    /** Fetches one bounded page; keep limit and offset unchanged with a cursor. */
    public ListRetentionResponse listRetention(Integer limit, Integer offset, String cursor) throws ActeonException {
        try {
            List<String> params = new ArrayList<>();
            if (cursor != null) params.add("cursor=" + java.net.URLEncoder.encode(cursor, java.nio.charset.StandardCharsets.UTF_8));

            if (limit != null) {
                params.add("limit=" + limit);
            }
            if (offset != null) {
                params.add("offset=" + offset);
            }

            String path = "/v1/retention";
            if (!params.isEmpty()) {
                path += "?" + String.join("&", params);
            }

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, ListRetentionResponse.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to list retention policies");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Gets a single retention policy by ID.
     */
    public Optional<RetentionPolicy> getRetention(String retentionId) throws ActeonException {
        try {
            String path = "/v1/retention/" + URLEncoder.encode(retentionId, StandardCharsets.UTF_8);

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return Optional.of(parseResponse(response, RetentionPolicy.class));
            } else if (response.statusCode() == 404) {
                return Optional.empty();
            } else {
                throw new HttpException(response.statusCode(), "Failed to get retention policy");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Updates a retention policy.
     */
    public RetentionPolicy updateRetention(String retentionId, UpdateRetentionRequest update) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(update);
            HttpRequest request = requestBuilder("/v1/retention/" + URLEncoder.encode(retentionId, StandardCharsets.UTF_8))
                .PUT(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, RetentionPolicy.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Retention policy not found: " + retentionId);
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
     * Deletes a retention policy.
     */
    public void deleteRetention(String retentionId) throws ActeonException {
        try {
            String path = "/v1/retention/" + URLEncoder.encode(retentionId, StandardCharsets.UTF_8);

            HttpRequest request = requestBuilder(path)
                .DELETE()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 204) {
                return;
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Retention policy not found: " + retentionId);
            } else {
                throw new HttpException(response.statusCode(), "Failed to delete retention policy");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    // =========================================================================
    // Payload Templates
    // =========================================================================

    /**
     * Creates a payload template.
     */
    public TemplateInfo createTemplate(CreateTemplateRequest req) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(req);
            HttpRequest request = requestBuilder("/v1/templates")
                .POST(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 201) {
                return parseResponse(response, TemplateInfo.class);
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
     * Lists the first template page in the authenticated scope.
     */
    public ListTemplatesResponse listTemplates() throws ActeonException {
        return listTemplates(null, null, null);
    }

    /** Fetch one bounded page. Follow nextCursor even when empty, preserving limit and offset. */
    public ListTemplatesResponse listTemplates(Integer limit, Integer offset, String cursor) throws ActeonException {
        try {
            List<String> params = new ArrayList<>();
            if (limit != null) params.add("limit=" + limit);
            if (offset != null) params.add("offset=" + offset);
            if (cursor != null) params.add("cursor=" + URLEncoder.encode(cursor, StandardCharsets.UTF_8));

            String path = "/v1/templates";
            if (!params.isEmpty()) {
                path += "?" + String.join("&", params);
            }

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, ListTemplatesResponse.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to list templates");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Gets a single template by ID.
     */
    public Optional<TemplateInfo> getTemplate(String templateId) throws ActeonException {
        try {
            String path = "/v1/templates/" + URLEncoder.encode(templateId, StandardCharsets.UTF_8);

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return Optional.of(parseResponse(response, TemplateInfo.class));
            } else if (response.statusCode() == 404) {
                return Optional.empty();
            } else {
                throw new HttpException(response.statusCode(), "Failed to get template");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Updates a payload template.
     */
    public TemplateInfo updateTemplate(String templateId, UpdateTemplateRequest update) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(update);
            HttpRequest request = requestBuilder("/v1/templates/" + URLEncoder.encode(templateId, StandardCharsets.UTF_8))
                .PUT(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, TemplateInfo.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Template not found: " + templateId);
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
     * Deletes a payload template.
     */
    public void deleteTemplate(String templateId) throws ActeonException {
        try {
            String path = "/v1/templates/" + URLEncoder.encode(templateId, StandardCharsets.UTF_8);

            HttpRequest request = requestBuilder(path)
                .DELETE()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 204) {
                return;
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Template not found: " + templateId);
            } else {
                throw new HttpException(response.statusCode(), "Failed to delete template");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Creates a template profile.
     */
    public TemplateProfileInfo createProfile(CreateProfileRequest req) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(req);
            HttpRequest request = requestBuilder("/v1/templates/profiles")
                .POST(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 201) {
                return parseResponse(response, TemplateProfileInfo.class);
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
     * Lists the first profile page in the authenticated scope.
     */
    public ListProfilesResponse listProfiles() throws ActeonException {
        return listProfiles(null, null, null);
    }

    /** Fetch one bounded page. Follow nextCursor even when empty, preserving limit and offset. */
    public ListProfilesResponse listProfiles(Integer limit, Integer offset, String cursor) throws ActeonException {
        try {
            List<String> params = new ArrayList<>();
            if (limit != null) params.add("limit=" + limit);
            if (offset != null) params.add("offset=" + offset);
            if (cursor != null) params.add("cursor=" + URLEncoder.encode(cursor, StandardCharsets.UTF_8));

            String path = "/v1/templates/profiles";
            if (!params.isEmpty()) {
                path += "?" + String.join("&", params);
            }

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, ListProfilesResponse.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to list profiles");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Gets a single template profile by ID.
     */
    public Optional<TemplateProfileInfo> getProfile(String profileId) throws ActeonException {
        try {
            String path = "/v1/templates/profiles/" + URLEncoder.encode(profileId, StandardCharsets.UTF_8);

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return Optional.of(parseResponse(response, TemplateProfileInfo.class));
            } else if (response.statusCode() == 404) {
                return Optional.empty();
            } else {
                throw new HttpException(response.statusCode(), "Failed to get profile");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Updates a template profile.
     */
    public TemplateProfileInfo updateProfile(String profileId, UpdateProfileRequest update) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(update);
            HttpRequest request = requestBuilder("/v1/templates/profiles/" + URLEncoder.encode(profileId, StandardCharsets.UTF_8))
                .PUT(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, TemplateProfileInfo.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Profile not found: " + profileId);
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
     * Deletes a template profile.
     */
    public void deleteProfile(String profileId) throws ActeonException {
        try {
            String path = "/v1/templates/profiles/" + URLEncoder.encode(profileId, StandardCharsets.UTF_8);

            HttpRequest request = requestBuilder(path)
                .DELETE()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 204) {
                return;
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Profile not found: " + profileId);
            } else {
                throw new HttpException(response.statusCode(), "Failed to delete profile");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Renders a template profile with payload data.
     */
    public RenderPreviewResponse renderPreview(RenderPreviewRequest req) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(req);
            HttpRequest request = requestBuilder("/v1/templates/render")
                .POST(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, RenderPreviewResponse.class);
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

}
