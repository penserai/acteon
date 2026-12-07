package acteon

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"time"
)

// =============================================================================
// Provider Health
// =============================================================================

// ListProviderHealth lists health and metrics for all providers.
func (c *Client) ListProviderHealth(ctx context.Context) (*ListProviderHealthResponse, error) {
	resp, err := c.doRequest(ctx, http.MethodGet, "/v1/providers/health", nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to list provider health"}
	}

	var result ListProviderHealthResponse
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, fmt.Errorf("failed to decode provider health response: %w", err)
	}
	return &result, nil
}

// =============================================================================
// WASM Plugins
// =============================================================================

// ListPlugins lists all registered WASM plugins.
func (c *Client) ListPlugins(ctx context.Context) (*ListPluginsResponse, error) {
	resp, err := c.doRequest(ctx, http.MethodGet, "/v1/plugins", nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to list plugins"}
	}

	var result ListPluginsResponse
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// RegisterPlugin registers a new WASM plugin.
func (c *Client) RegisterPlugin(ctx context.Context, req *RegisterPluginRequest) (*WasmPlugin, error) {
	resp, err := c.doRequest(ctx, http.MethodPost, "/v1/plugins", req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK || resp.StatusCode == http.StatusCreated {
		var result WasmPlugin
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(body, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to register plugin"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// GetPlugin gets details of a registered WASM plugin by name.
func (c *Client) GetPlugin(ctx context.Context, name string) (*WasmPlugin, error) {
	path := fmt.Sprintf("/v1/plugins/%s", name)

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNotFound {
		return nil, nil
	}

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get plugin"}
	}

	var result WasmPlugin
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// DeletePlugin unregisters (deletes) a WASM plugin by name.
func (c *Client) DeletePlugin(ctx context.Context, name string) error {
	path := fmt.Sprintf("/v1/plugins/%s", name)

	resp, err := c.doRequest(ctx, http.MethodDelete, path, nil)
	if err != nil {
		return err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNoContent {
		return nil
	}
	if resp.StatusCode == http.StatusNotFound {
		return &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Plugin not found: %s", name)}
	}
	return &HTTPError{Status: resp.StatusCode, Message: "Failed to delete plugin"}
}

// InvokePlugin test-invokes a WASM plugin.
func (c *Client) InvokePlugin(ctx context.Context, name string, req *PluginInvocationRequest) (*PluginInvocationResponse, error) {
	path := fmt.Sprintf("/v1/plugins/%s/invoke", name)

	resp, err := c.doRequest(ctx, http.MethodPost, path, req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusOK {
		var result PluginInvocationResponse
		if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Plugin not found: %s", name)}
	}
	return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Failed to invoke plugin: %s", name)}
}

// =============================================================================
// Rule Evaluation (Rule Playground)
// =============================================================================

// EvaluateRules evaluates rules against a test action without dispatching.
func (c *Client) EvaluateRules(ctx context.Context, req EvaluateRulesRequest) (*EvaluateRulesResponse, error) {
	resp, err := c.doRequest(ctx, http.MethodPost, "/v1/rules/evaluate", req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var result EvaluateRulesResponse
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(body, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to evaluate rules"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// =============================================================================
// Compliance (SOC2/HIPAA)
// =============================================================================

// GetComplianceStatus returns the current compliance configuration status.
func (c *Client) GetComplianceStatus(ctx context.Context) (*ComplianceStatus, error) {
	resp, err := c.doRequest(ctx, "GET", "/v1/compliance/status", nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, fmt.Errorf("reading response body: %w", err)
	}

	if resp.StatusCode == 200 {
		var result ComplianceStatus
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, fmt.Errorf("decoding compliance status: %w", err)
		}
		return &result, nil
	}
	return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get compliance status"}
}

// VerifyAuditChain verifies the integrity of the audit hash chain for a namespace/tenant pair.
func (c *Client) VerifyAuditChain(ctx context.Context, req *VerifyHashChainRequest) (*HashChainVerification, error) {
	resp, err := c.doRequest(ctx, "POST", "/v1/audit/verify", req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, fmt.Errorf("reading response body: %w", err)
	}

	if resp.StatusCode == 200 {
		var result HashChainVerification
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, fmt.Errorf("decoding verification result: %w", err)
		}
		return &result, nil
	}
	return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to verify audit chain"}
}

// =============================================================================
// Chains
// =============================================================================

// ListChains lists chain executions filtered by optional status within the credential context.
func (c *Client) ListChains(ctx context.Context, status *string) (*ListChainsResponse, error) {
	params := url.Values{}

	if status != nil {
		params.Set("status", *status)
	}
	path := "/v1/chains?" + params.Encode()

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to list chains"}
	}

	var result ListChainsResponse
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// GetChain gets the full details of a chain execution by ID.
func (c *Client) GetChain(ctx context.Context, chainID string) (*ChainDetailResponse, error) {
	params := url.Values{}

	path := fmt.Sprintf("/v1/chains/%s?%s", chainID, params.Encode())

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Chain not found: %s", chainID)}
	}

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get chain"}
	}

	var detail ChainDetailResponse
	if err := json.NewDecoder(resp.Body).Decode(&detail); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &detail, nil
}

// CancelChain cancels a running chain execution.
func (c *Client) CancelChain(ctx context.Context, chainID string, req *CancelChainRequest) (*ChainDetailResponse, error) {
	resp, err := c.doRequest(ctx, http.MethodPost, fmt.Sprintf("/v1/chains/%s/cancel", chainID), req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var detail ChainDetailResponse
		if err := json.Unmarshal(body, &detail); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &detail, nil
	}

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Chain not found: %s", chainID)}
	}
	if resp.StatusCode == http.StatusConflict {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Chain is not running"}
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(body, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to cancel chain"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// GetChainDag returns the DAG representation for a running chain instance.
func (c *Client) GetChainDag(ctx context.Context, chainID string) (*DagResponse, error) {
	params := url.Values{}

	resp, err := c.doRequest(ctx, http.MethodGet, fmt.Sprintf("/v1/chains/%s/dag?%s", chainID, params.Encode()), nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Chain not found: %s", chainID)}
	}

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get chain DAG"}
	}

	var dag DagResponse
	if err := json.NewDecoder(resp.Body).Decode(&dag); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &dag, nil
}

// GetChainDefinitionDag returns the DAG representation for a chain definition (config only).
func (c *Client) GetChainDefinitionDag(ctx context.Context, name string) (*DagResponse, error) {
	resp, err := c.doRequest(ctx, http.MethodGet, fmt.Sprintf("/v1/chains/definitions/%s/dag", name), nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Chain definition not found: %s", name)}
	}

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get chain definition DAG"}
	}

	var dag DagResponse
	if err := json.NewDecoder(resp.Body).Decode(&dag); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &dag, nil
}

// GetChainHistory returns the retry history for a chain execution.
func (c *Client) GetChainHistory(ctx context.Context, chainID string) (*ChainHistoryResponse, error) {
	params := url.Values{}

	path := fmt.Sprintf("/v1/chains/%s/history?%s", chainID, params.Encode())

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Chain not found: %s", chainID)}
	}

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get chain history"}
	}

	var history ChainHistoryResponse
	if err := json.NewDecoder(resp.Body).Decode(&history); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &history, nil
}

// =============================================================================
// Dead Letter Queue (DLQ)
// =============================================================================

// DlqStats returns dead-letter queue statistics.
func (c *Client) DlqStats(ctx context.Context) (*DlqStatsResponse, error) {
	resp, err := c.doRequest(ctx, http.MethodGet, "/v1/dlq/stats", nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get DLQ stats"}
	}

	var stats DlqStatsResponse
	if err := json.NewDecoder(resp.Body).Decode(&stats); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &stats, nil
}

// DlqDrain calls the removed legacy endpoint.
// Deprecated: Current servers return 410; use DlqEntries and explicit recovery.
func (c *Client) DlqDrain(ctx context.Context) (*DlqDrainResponse, error) {
	resp, err := c.doRequest(ctx, http.MethodPost, "/v1/dlq/drain", nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var result DlqDrainResponse
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "DLQ is not enabled"}
	}
	return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to drain DLQ"}
}

// =============================================================================
// Analytics
// =============================================================================

// QueryAnalytics queries analytics data from the Acteon server.
func (c *Client) QueryAnalytics(ctx context.Context, query *AnalyticsQuery) (*AnalyticsResponse, error) {
	path := "/v1/analytics"
	if query != nil {
		params := url.Values{}
		if query.Metric != "" {
			params.Set("metric", query.Metric)
		}

		if query.Provider != "" {
			params.Set("provider", query.Provider)
		}
		if query.ActionType != "" {
			params.Set("action_type", query.ActionType)
		}
		if query.Outcome != "" {
			params.Set("outcome", query.Outcome)
		}
		if query.Interval != "" {
			params.Set("interval", query.Interval)
		}
		if query.From != "" {
			params.Set("from", query.From)
		}
		if query.To != "" {
			params.Set("to", query.To)
		}
		if query.GroupBy != "" {
			params.Set("group_by", query.GroupBy)
		}
		if query.TopN > 0 {
			params.Set("top_n", strconv.Itoa(query.TopN))
		}
		if len(params) > 0 {
			path += "?" + params.Encode()
		}
	}

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to query analytics"}
	}

	var result AnalyticsResponse
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// =============================================================================
// Rules Coverage
// =============================================================================

// RulesCoverage analyzes rule coverage by querying the server's aggregation
// endpoint. The server groups audit records by
// (namespace, tenant, provider, action_type, matched_rule) and cross-references
// the result with the currently-loaded rule set. No raw audit records are
// transferred over the wire.
func (c *Client) RulesCoverage(ctx context.Context, query *CoverageQuery) (*CoverageReport, error) {
	path := "/v1/rules/coverage"
	if query != nil {
		params := url.Values{}

		if query.From != nil {
			params.Set("from", query.From.Format(time.RFC3339))
		}
		if query.To != nil {
			params.Set("to", query.To.Format(time.RFC3339))
		}
		if len(params) > 0 {
			path = path + "?" + params.Encode()
		}
	}

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get rule coverage"}
	}

	var report CoverageReport
	if err := json.NewDecoder(resp.Body).Decode(&report); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &report, nil
}

// =============================================================================
// Subscribe (SSE)
// =============================================================================

// Subscribe opens an SSE stream for a specific entity (chain, group, or action).
// It returns a channel that receives SseEvent values. The channel is closed when
// the context is cancelled, the connection drops, or the server closes the stream.
func (c *Client) Subscribe(ctx context.Context, entityType, entityID string, opts *SubscribeOptions) (<-chan *SseEvent, error) {
	params := url.Values{}
	if opts != nil {

		if opts.IncludeHistory != nil {
			params.Set("include_history", strconv.FormatBool(*opts.IncludeHistory))
		}
	}

	path := fmt.Sprintf("/v1/subscribe/%s/%s", entityType, entityID)
	if len(params) > 0 {
		path += "?" + params.Encode()
	}

	ch, err := c.openSSE(ctx, path, nil)
	if err != nil {
		return nil, err
	}
	return ch, nil
}

// =============================================================================
// Stream (SSE)
// =============================================================================

// Stream opens the general SSE event stream with optional filters.
// It returns a channel that receives SseEvent values. The channel is closed when
// the context is cancelled, the connection drops, or the server closes the stream.
func (c *Client) Stream(ctx context.Context, opts *StreamOptions) (<-chan *SseEvent, error) {
	params := url.Values{}
	var lastEventID *string
	if opts != nil {

		if opts.ActionType != nil {
			params.Set("action_type", *opts.ActionType)
		}
		if opts.Outcome != nil {
			params.Set("outcome", *opts.Outcome)
		}
		if opts.EventType != nil {
			params.Set("event_type", *opts.EventType)
		}
		if opts.ChainID != nil {
			params.Set("chain_id", *opts.ChainID)
		}
		if opts.GroupID != nil {
			params.Set("group_id", *opts.GroupID)
		}
		if opts.ActionID != nil {
			params.Set("action_id", *opts.ActionID)
		}
		lastEventID = opts.LastEventID
	}

	path := "/v1/stream"
	if len(params) > 0 {
		path += "?" + params.Encode()
	}

	ch, err := c.openSSE(ctx, path, lastEventID)
	if err != nil {
		return nil, err
	}
	return ch, nil
}

// openSSE opens an SSE connection to the given path and returns a channel of events.
func (c *Client) openSSE(ctx context.Context, path string, lastEventID *string) (<-chan *SseEvent, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, c.baseURL+path, nil)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	req.Header.Set("Accept", "text/event-stream")
	req.Header.Set("Cache-Control", "no-cache")
	if c.apiKey != "" {
		req.Header.Set("Authorization", "Bearer "+c.apiKey)
	}
	if lastEventID != nil {
		req.Header.Set("Last-Event-ID", *lastEventID)
	}

	// Use a separate client without timeout for SSE (long-lived connection).
	sseClient := &http.Client{
		// No timeout -- the connection stays open until context cancellation.
	}

	resp, err := sseClient.Do(req)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode != http.StatusOK {
		body, _ := io.ReadAll(resp.Body)
		resp.Body.Close()
		return nil, &HTTPError{
			Status:  resp.StatusCode,
			Message: fmt.Sprintf("SSE connection failed: %s", string(body)),
		}
	}

	ch := make(chan *SseEvent, 64)

	go func() {
		defer close(ch)
		defer resp.Body.Close()

		scanner := bufio.NewScanner(resp.Body)

		var currentID string
		var currentEvent string
		var dataLines []string

		for scanner.Scan() {
			line := scanner.Text()

			if line == "" {
				// Empty line means end of event.
				if len(dataLines) > 0 {
					event := &SseEvent{
						ID:    currentID,
						Event: currentEvent,
						Data:  strings.Join(dataLines, "\n"),
					}
					select {
					case ch <- event:
					case <-ctx.Done():
						return
					}
				}
				currentID = ""
				currentEvent = ""
				dataLines = nil
				continue
			}

			if strings.HasPrefix(line, "id:") {
				currentID = strings.TrimSpace(strings.TrimPrefix(line, "id:"))
			} else if strings.HasPrefix(line, "event:") {
				currentEvent = strings.TrimSpace(strings.TrimPrefix(line, "event:"))
			} else if strings.HasPrefix(line, "data:") {
				dataLines = append(dataLines, strings.TrimSpace(strings.TrimPrefix(line, "data:")))
			}
			// Lines starting with ":" are comments (e.g., keep-alive pings); ignore them.
		}
	}()

	return ch, nil
}

// -----------------------------------------------------------------------
// Swarm runs
// -----------------------------------------------------------------------

// ListSwarmRuns returns all swarm runs known to the server, optionally filtered.
func (c *Client) ListSwarmRuns(ctx context.Context, filter *SwarmRunFilter) (*ListSwarmRunsResponse, error) {
	path := "/v1/swarm/runs"
	if filter != nil {
		q := url.Values{}

		if filter.Status != "" {
			q.Set("status", filter.Status)
		}
		if filter.Limit > 0 {
			q.Set("limit", fmt.Sprintf("%d", filter.Limit))
		}
		if filter.Offset > 0 {
			q.Set("offset", fmt.Sprintf("%d", filter.Offset))
		}
		if encoded := q.Encode(); encoded != "" {
			path += "?" + encoded
		}
	}
	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	if resp.StatusCode == http.StatusOK {
		var out ListSwarmRunsResponse
		if err := json.NewDecoder(resp.Body).Decode(&out); err != nil {
			return nil, fmt.Errorf("decode list swarm runs: %w", err)
		}
		return &out, nil
	}
	return nil, fmt.Errorf("list swarm runs failed: status %d", resp.StatusCode)
}

// GetSwarmRun fetches one swarm run by ID. Returns (nil, nil) if unknown.
func (c *Client) GetSwarmRun(ctx context.Context, runID string) (*SwarmRunSnapshot, error) {
	// PathEscape so a maliciously crafted runID with '/', '?', or '#'
	// cannot escape the path segment into query/fragment territory.
	resp, err := c.doRequest(ctx, http.MethodGet, "/v1/swarm/runs/"+url.PathEscape(runID), nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	if resp.StatusCode == http.StatusOK {
		var out SwarmRunSnapshot
		if err := json.NewDecoder(resp.Body).Decode(&out); err != nil {
			return nil, fmt.Errorf("decode swarm run: %w", err)
		}
		return &out, nil
	}
	if resp.StatusCode == http.StatusNotFound {
		return nil, nil
	}
	return nil, fmt.Errorf("get swarm run failed: status %d", resp.StatusCode)
}

// CancelSwarmRun requests cancellation of an inflight swarm run. Returns (nil, nil) if unknown.
func (c *Client) CancelSwarmRun(ctx context.Context, runID string) (*SwarmRunSnapshot, error) {
	resp, err := c.doRequest(ctx, http.MethodPost, "/v1/swarm/runs/"+url.PathEscape(runID)+"/cancel", nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	if resp.StatusCode == http.StatusOK {
		var out SwarmRunSnapshot
		if err := json.NewDecoder(resp.Body).Decode(&out); err != nil {
			return nil, fmt.Errorf("decode swarm run: %w", err)
		}
		return &out, nil
	}
	if resp.StatusCode == http.StatusNotFound {
		return nil, nil
	}
	return nil, fmt.Errorf("cancel swarm run failed: status %d", resp.StatusCode)
}
