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


abstract class ActeonClientOperations extends ActeonClientBase {
    protected ActeonClientOperations(String baseUrl, String apiKey, Duration timeout) {
        super(baseUrl, apiKey, timeout);
    }

    protected ActeonClientOperations(String baseUrl, String apiKey, Duration timeout, ActeonClient.TlsConfig tlsConfig) {
        super(baseUrl, apiKey, timeout, tlsConfig);
    }

    // =========================================================================
    // Events (State Machine Lifecycle)
    // =========================================================================

    /**
     * Lists events filtered by optional status within the credential context.
     */
    public EventListResponse listEvents(EventQuery query) throws ActeonException {
        try {
            List<String> params = new ArrayList<>();

            if (query.getStatus() != null) {
                params.add("status=" + URLEncoder.encode(query.getStatus(), StandardCharsets.UTF_8));
            }
            if (query.getLimit() != null) {
                params.add("limit=" + query.getLimit());
            }

            if (query.getCursor() != null) {
                params.add("cursor=" + URLEncoder.encode(query.getCursor(), StandardCharsets.UTF_8));
            }

            String path = "/v1/events?" + String.join("&", params);
            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, EventListResponse.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to list events");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Gets the current state of an event by fingerprint.
     */
    public Optional<EventState> getEvent(String fingerprint) throws ActeonException {
        try {
            String path = "/v1/events/" + URLEncoder.encode(fingerprint, StandardCharsets.UTF_8)
                ;

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return Optional.of(parseResponse(response, EventState.class));
            } else if (response.statusCode() == 404) {
                return Optional.empty();
            } else {
                throw new HttpException(response.statusCode(), "Failed to get event");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Transitions an event to a new state.
     */
    public TransitionResponse transitionEvent(String fingerprint, String toState) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(Map.of("to", toState));
            HttpRequest request = requestBuilder("/v1/events/" + URLEncoder.encode(fingerprint, StandardCharsets.UTF_8) + "/transition")
                .PUT(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, TransitionResponse.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Event not found: " + fingerprint);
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
    // Approvals (Human-in-the-Loop)
    // =========================================================================

    /**
     * Approves a pending action by ID in the authenticated credential context.
     * Requires an authenticated operator or admin credential.
     */

    /**
     * Approves a pending action by ID in the authenticated credential context.
     * Requires an authenticated operator or admin credential.
     *
     */
    public ApprovalActionResponse approve(String id) throws ActeonException {
        try {
            String path = "/v1/approvals/"
                + URLEncoder.encode(id, StandardCharsets.UTF_8) + "/approve";

            HttpRequest request = requestBuilder(path)
                .POST(HttpRequest.BodyPublishers.noBody())
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, ApprovalActionResponse.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Approval not found or expired");
            } else if (response.statusCode() == 410) {
                throw new HttpException(response.statusCode(), "Approval already decided");
            } else {
                throw new HttpException(response.statusCode(), "Failed to approve");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Rejects a pending action by ID in the authenticated credential context.
     * Requires an authenticated operator or admin credential.
     */

    /**
     * Rejects a pending action by ID in the authenticated credential context.
     * Requires an authenticated operator or admin credential.
     *
     */
    public ApprovalActionResponse reject(String id) throws ActeonException {
        try {
            String path = "/v1/approvals/"
                + URLEncoder.encode(id, StandardCharsets.UTF_8) + "/reject";

            HttpRequest request = requestBuilder(path)
                .POST(HttpRequest.BodyPublishers.noBody())
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, ApprovalActionResponse.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Approval not found or expired");
            } else if (response.statusCode() == 410) {
                throw new HttpException(response.statusCode(), "Approval already decided");
            } else {
                throw new HttpException(response.statusCode(), "Failed to reject");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Gets the status of an approval by ID in the authenticated credential context.
     * Returns empty if not found or expired.
     */

    /**
     * Gets the status of an approval by ID in the authenticated credential context.
     * Returns empty if not found or expired.
     *
     */
    public Optional<ApprovalStatus> getApproval(String id) throws ActeonException {
        try {
            String path = "/v1/approvals/"
                + URLEncoder.encode(id, StandardCharsets.UTF_8);

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return Optional.of(parseResponse(response, ApprovalStatus.class));
            } else if (response.statusCode() == 404) {
                return Optional.empty();
            } else {
                throw new HttpException(response.statusCode(), "Failed to get approval");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Lists pending approvals within the credential context.
     * Requires authentication.
     */
    public ApprovalListResponse listApprovals() throws ActeonException {
        try {
            String path = "/v1/approvals"
                ;

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, ApprovalListResponse.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to list approvals");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    // =========================================================================
    // Groups (Event Batching)
    // =========================================================================

    /**
     * Lists all active event groups.
     */
    public GroupListResponse listGroups() throws ActeonException {
        try {
            HttpRequest request = requestBuilder("/v1/groups")
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, GroupListResponse.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to list groups");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Gets details of a specific group.
     */
    public Optional<GroupDetail> getGroup(String groupKey) throws ActeonException {
        try {
            HttpRequest request = requestBuilder("/v1/groups/" + URLEncoder.encode(groupKey, StandardCharsets.UTF_8))
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return Optional.of(parseResponse(response, GroupDetail.class));
            } else if (response.statusCode() == 404) {
                return Optional.empty();
            } else {
                throw new HttpException(response.statusCode(), "Failed to get group");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Forces a group to flush, triggering immediate notification.
     */
    public FlushGroupResponse flushGroup(String groupKey) throws ActeonException {
        try {
            HttpRequest request = requestBuilder("/v1/groups/" + URLEncoder.encode(groupKey, StandardCharsets.UTF_8))
                .DELETE()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, FlushGroupResponse.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Group not found: " + groupKey);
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
    // Recurring Actions
    // =========================================================================

    /**
     * Creates a recurring action.
     */
    public CreateRecurringResponse createRecurring(CreateRecurringAction recurring) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(recurring);
            HttpRequest request = requestBuilder("/v1/recurring")
                .POST(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 201) {
                return parseResponse(response, CreateRecurringResponse.class);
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
     * Lists recurring actions with optional filters.
     */
    public ListRecurringResponse listRecurring(RecurringFilter filter) throws ActeonException {
        try {
            StringBuilder path = new StringBuilder("/v1/recurring");
            List<String> params = new ArrayList<>();

            if (filter != null) {

                if (filter.getStatus() != null) {
                    params.add("status=" + URLEncoder.encode(filter.getStatus(), StandardCharsets.UTF_8));
                }
                if (filter.getLimit() != null) {
                    params.add("limit=" + filter.getLimit());
                }
                if (filter.getOffset() != null) {
                    params.add("offset=" + filter.getOffset());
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
                return parseResponse(response, ListRecurringResponse.class);
            } else {
                throw new HttpException(response.statusCode(), "Failed to list recurring actions");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Gets details of a specific recurring action.
     */
    public Optional<RecurringDetail> getRecurring(String recurringId) throws ActeonException {
        try {
            String path = "/v1/recurring/" + URLEncoder.encode(recurringId, StandardCharsets.UTF_8)
                ;

            HttpRequest request = requestBuilder(path)
                .GET()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return Optional.of(parseResponse(response, RecurringDetail.class));
            } else if (response.statusCode() == 404) {
                return Optional.empty();
            } else {
                throw new HttpException(response.statusCode(), "Failed to get recurring action");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Updates a recurring action.
     */
    public RecurringDetail updateRecurring(String recurringId, UpdateRecurringAction update) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(update);
            HttpRequest request = requestBuilder("/v1/recurring/" + URLEncoder.encode(recurringId, StandardCharsets.UTF_8))
                .PUT(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, RecurringDetail.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Recurring action not found: " + recurringId);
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
     * Deletes a recurring action.
     */
    public void deleteRecurring(String recurringId) throws ActeonException {
        try {
            String path = "/v1/recurring/" + URLEncoder.encode(recurringId, StandardCharsets.UTF_8)
                ;

            HttpRequest request = requestBuilder(path)
                .DELETE()
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 204) {
                return;
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Recurring action not found: " + recurringId);
            } else {
                throw new HttpException(response.statusCode(), "Failed to delete recurring action");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Pauses a recurring action.
     */
    public RecurringDetail pauseRecurring(String recurringId) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(Map.of());
            HttpRequest request = requestBuilder("/v1/recurring/" + URLEncoder.encode(recurringId, StandardCharsets.UTF_8) + "/pause")
                .POST(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, RecurringDetail.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Recurring action not found: " + recurringId);
            } else if (response.statusCode() == 409) {
                throw new HttpException(response.statusCode(), "Recurring action is already paused");
            } else {
                throw new HttpException(response.statusCode(), "Failed to pause recurring action");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Resumes a paused recurring action.
     */
    public RecurringDetail resumeRecurring(String recurringId) throws ActeonException {
        try {
            String body = objectMapper.writeValueAsString(Map.of());
            HttpRequest request = requestBuilder("/v1/recurring/" + URLEncoder.encode(recurringId, StandardCharsets.UTF_8) + "/resume")
                .POST(HttpRequest.BodyPublishers.ofString(body))
                .build();

            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());

            if (response.statusCode() == 200) {
                return parseResponse(response, RecurringDetail.class);
            } else if (response.statusCode() == 404) {
                throw new HttpException(response.statusCode(), "Recurring action not found: " + recurringId);
            } else if (response.statusCode() == 409) {
                throw new HttpException(response.statusCode(), "Recurring action is already active");
            } else {
                throw new HttpException(response.statusCode(), "Failed to resume recurring action");
            }
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    // =========================================================================
    // Swarm runs
    // =========================================================================

    /**
     * Lists swarm runs tracked by the server-side registry.
     */
    public ListSwarmRunsResponse listSwarmRuns(SwarmRunFilter filter) throws ActeonException {
        try {
            StringBuilder path = new StringBuilder("/v1/swarm/runs");
            List<String> params = new ArrayList<>();
            if (filter != null) {

                if (filter.getStatus() != null) {
                    params.add("status=" + URLEncoder.encode(filter.getStatus(), StandardCharsets.UTF_8));
                }
                if (filter.getLimit() != null) {
                    params.add("limit=" + filter.getLimit());
                }
                if (filter.getOffset() != null) {
                    params.add("offset=" + filter.getOffset());
                }
            }
            if (!params.isEmpty()) {
                path.append("?").append(String.join("&", params));
            }

            HttpRequest request = requestBuilder(path.toString()).GET().build();
            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());
            if (response.statusCode() == 200) {
                return parseResponse(response, ListSwarmRunsResponse.class);
            }
            throw new HttpException(response.statusCode(), "Failed to list swarm runs");
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Fetches a single swarm run snapshot. Returns empty when unknown.
     */
    public Optional<SwarmRunSnapshot> getSwarmRun(String runId) throws ActeonException {
        try {
            HttpRequest request = requestBuilder(
                "/v1/swarm/runs/" + URLEncoder.encode(runId, StandardCharsets.UTF_8)
            ).GET().build();
            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());
            if (response.statusCode() == 200) {
                return Optional.of(parseResponse(response, SwarmRunSnapshot.class));
            }
            if (response.statusCode() == 404) {
                return Optional.empty();
            }
            throw new HttpException(response.statusCode(), "Failed to fetch swarm run");
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

    /**
     * Requests cancellation of an inflight swarm run. Returns empty when unknown.
     */
    public Optional<SwarmRunSnapshot> cancelSwarmRun(String runId) throws ActeonException {
        try {
            HttpRequest request = requestBuilder(
                "/v1/swarm/runs/" + URLEncoder.encode(runId, StandardCharsets.UTF_8) + "/cancel"
            ).POST(HttpRequest.BodyPublishers.noBody()).build();
            HttpResponse<String> response = httpClient.send(request, HttpResponse.BodyHandlers.ofString());
            if (response.statusCode() == 200) {
                return Optional.of(parseResponse(response, SwarmRunSnapshot.class));
            }
            if (response.statusCode() == 404) {
                return Optional.empty();
            }
            throw new HttpException(response.statusCode(), "Failed to cancel swarm run");
        } catch (IOException e) {
            throw new ConnectionException(e.getMessage(), e);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new ConnectionException("Request interrupted", e);
        }
    }

}
