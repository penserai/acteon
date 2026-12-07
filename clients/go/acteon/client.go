package acteon

import (
	"bytes"
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"strconv"
	"strings"
	"time"
)

// Client is an HTTP client for the Acteon action gateway.
type Client struct {
	baseURL    string
	httpClient *http.Client
	apiKey     string
}

// ClientOption is a function that configures a Client.
type ClientOption func(*Client)

// WithTimeout sets the request timeout.
func WithTimeout(timeout time.Duration) ClientOption {
	return func(c *Client) {
		c.httpClient.Timeout = timeout
	}
}

// WithAPIKey sets the API key for authentication.
func WithAPIKey(apiKey string) ClientOption {
	return func(c *Client) {
		c.apiKey = apiKey
	}
}

// WithHTTPClient sets a custom HTTP client.
func WithHTTPClient(httpClient *http.Client) ClientOption {
	return func(c *Client) {
		c.httpClient = httpClient
	}
}

// TLSConfig configures TLS for the Acteon client.
type TLSConfig struct {
	// CACertPath is the path to a custom CA certificate file (PEM) for server verification.
	// If empty, the system root CAs are used.
	CACertPath string

	// ClientCertPath is the path to the client certificate file (PEM) for mTLS.
	ClientCertPath string

	// ClientKeyPath is the path to the client private key file (PEM) for mTLS.
	ClientKeyPath string

	// InsecureSkipVerify disables certificate verification (dev/test only).
	InsecureSkipVerify bool
}

// WithTLS configures the client with TLS settings including custom CAs and client certificates.
func WithTLS(cfg TLSConfig) ClientOption {
	return func(c *Client) {
		tlsConfig := &tls.Config{
			InsecureSkipVerify: cfg.InsecureSkipVerify,
		}

		if cfg.CACertPath != "" {
			caCert, err := os.ReadFile(cfg.CACertPath)
			if err == nil {
				caCertPool := x509.NewCertPool()
				caCertPool.AppendCertsFromPEM(caCert)
				tlsConfig.RootCAs = caCertPool
			}
		}

		if cfg.ClientCertPath != "" && cfg.ClientKeyPath != "" {
			cert, err := tls.LoadX509KeyPair(cfg.ClientCertPath, cfg.ClientKeyPath)
			if err == nil {
				tlsConfig.Certificates = []tls.Certificate{cert}
			}
		}

		c.httpClient = &http.Client{
			Timeout: c.httpClient.Timeout,
			Transport: &http.Transport{
				TLSClientConfig: tlsConfig,
			},
		}
	}
}

// NewClient creates a new Acteon client.
func NewClient(baseURL string, opts ...ClientOption) *Client {
	c := &Client{
		baseURL: strings.TrimSuffix(baseURL, "/"),
		httpClient: &http.Client{
			Timeout: 30 * time.Second,
		},
	}

	for _, opt := range opts {
		opt(c)
	}

	return c
}

func (c *Client) doRequest(ctx context.Context, method, path string, body any) (*http.Response, error) {
	return c.doRequestExt(ctx, method, path, body, requestOpts{})
}

// requestOpts carries the optional request-shaping flags that
// `doRequestExt` honours on top of the base auth + content-type
// behaviour. Used by the A2A surface to attach `A2A-Version` on
// authenticated calls and to issue the unauthenticated discovery
// endpoint.
type requestOpts struct {
	noRedirect bool
	// extraHeaders are merged on top of the default headers
	// (caller wins on collision).
	extraHeaders map[string]string
	// skipAuth suppresses the Authorization header even when an
	// API key is configured on the client.
	skipAuth bool
}

// doRequestExt is the request workhorse with hook points for
// per-request header overrides. `doRequest` is the thin
// default-opts wrapper that pre-existing callers keep using
// unchanged.
func (c *Client) doRequestExt(
	ctx context.Context,
	method, path string,
	body any,
	opts requestOpts,
) (*http.Response, error) {
	var bodyReader io.Reader
	if body != nil {
		jsonBody, err := json.Marshal(body)
		if err != nil {
			return nil, err
		}
		bodyReader = bytes.NewReader(jsonBody)
	}

	req, err := http.NewRequestWithContext(ctx, method, c.baseURL+path, bodyReader)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	req.Header.Set("Content-Type", "application/json")
	if !opts.skipAuth && c.apiKey != "" {
		req.Header.Set("Authorization", "Bearer "+c.apiKey)
	}
	for k, v := range opts.extraHeaders {
		req.Header.Set(k, v)
	}

	transport := c.httpClient
	if opts.noRedirect {
		guarded := *c.httpClient
		guarded.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }
		transport = &guarded
	}
	resp, err := transport.Do(req)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	return resp, nil
}

// Health checks if the server is healthy.
func (c *Client) Health(ctx context.Context) (bool, error) {
	resp, err := c.doRequest(ctx, http.MethodGet, "/health", nil)
	if err != nil {
		return false, nil
	}
	defer resp.Body.Close()
	return resp.StatusCode == http.StatusOK, nil
}

// FetchSigningKeys returns the server's active signing keyring.
//
// Hits GET /.well-known/acteon-signing-keys, a public, unauthenticated
// endpoint that publishes the public half of every (signer_id, kid)
// pair the server will accept signatures from. Useful for:
//   - verifying dispatched actions independently without pinning
//     public keys at deploy time
//   - detecting a rotation in progress (a signer with more than one
//     entry means the operator is staging a rotation and the client
//     should start sending the new kid).
//
// Returns a response with an empty Keys slice when signing is
// disabled on the server.
func (c *Client) FetchSigningKeys(ctx context.Context) (*SigningKeysResponse, error) {
	resp, err := c.doRequest(ctx, http.MethodGet, "/.well-known/acteon-signing-keys", nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	// Cap the response body. The endpoint is public (no auth) so a
	// malicious or misconfigured upstream could return an arbitrarily
	// large payload and trigger an OOM in the client. A real keyring
	// is tens-to-hundreds of bytes per entry; 1MB is three orders of
	// magnitude of headroom.
	const maxSigningKeysResponseBytes = 1 << 20 // 1 MiB
	body, err := io.ReadAll(io.LimitReader(resp.Body, maxSigningKeysResponseBytes))
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "failed to fetch signing keys"}
	}

	var out SigningKeysResponse
	if err := json.Unmarshal(body, &out); err != nil {
		// Wrap the raw json.Unmarshal error so upstream callers get a
		// clear "malformed response" signal instead of a cryptic
		// "invalid character '<' looking for beginning of value" —
		// which is what they'd see if a proxy or waiting-room page
		// returned 200 OK with an HTML body.
		return nil, &ConnectionError{
			Message: "malformed signing keys response: " + err.Error(),
		}
	}

	// Match the defensive posture of the other SDKs: when the server
	// omits `count` (or sends count=0 with a non-empty keys array
	// due to a shape drift), derive it from len(Keys). The server
	// always emits count today — this is belt-and-braces against a
	// future minor change.
	if out.Count == 0 && len(out.Keys) > 0 {
		out.Count = len(out.Keys)
	}
	return &out, nil
}

// PermitReference selects an explicitly issued permit; it grants no authority itself.
type PermitReference struct {
	ID               string `json:"id"`
	AcceptedRevision uint64 `json:"accepted_revision"`
}

func dispatchResponseError(status int, body []byte) error {
	var errorResponse ErrorResponse
	if err := json.Unmarshal(body, &errorResponse); err == nil && errorResponse.Code != "" {
		return &APIError{Code: errorResponse.Code, Message: errorResponse.Message, Retryable: errorResponse.Retryable}
	}
	return &HTTPError{Status: status, Message: string(body)}
}

func permitRequestOpts(permits []PermitReference) (requestOpts, error) {
	if permits == nil {
		return requestOpts{}, nil
	}
	encoded, err := json.Marshal(permits)
	if err != nil {
		return requestOpts{}, err
	}
	return requestOpts{extraHeaders: map[string]string{
		"x-acteon-execution-permits": string(encoded),
	}}, nil
}

// Dispatch dispatches a single action.
func (c *Client) Dispatch(ctx context.Context, action *Action) (*ActionOutcome, error) {
	return c.DispatchWithPermits(ctx, action, nil)
}

// DispatchWithPermits dispatches with explicit permit references and normal authentication.
func (c *Client) DispatchWithPermits(ctx context.Context, action *Action, permits []PermitReference) (*ActionOutcome, error) {
	opts, err := permitRequestOpts(permits)
	if err != nil {
		return nil, err
	}
	resp, err := c.doRequestExt(ctx, http.MethodPost, "/v1/dispatch", action, opts)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var outcome ActionOutcome
		if err := json.Unmarshal(body, &outcome); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &outcome, nil
	}

	return nil, dispatchResponseError(resp.StatusCode, body)
}

// DispatchDryRun dispatches a single action in dry-run mode.
// Rules are evaluated but the action is not executed and no state is mutated.
func (c *Client) DispatchDryRun(ctx context.Context, action *Action) (*ActionOutcome, error) {
	resp, err := c.doRequest(ctx, http.MethodPost, "/v1/dispatch?dry_run=true", action)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var outcome ActionOutcome
		if err := json.Unmarshal(body, &outcome); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &outcome, nil
	}

	return nil, dispatchResponseError(resp.StatusCode, body)
}

// DispatchBatch dispatches multiple actions in a single request.
func (c *Client) DispatchBatch(ctx context.Context, actions []*Action) ([]BatchResult, error) {
	return c.DispatchBatchWithPermits(ctx, actions, nil)
}

// DispatchBatchWithPermits uses explicit permit references for every action.
func (c *Client) DispatchBatchWithPermits(ctx context.Context, actions []*Action, permits []PermitReference) ([]BatchResult, error) {
	opts, err := permitRequestOpts(permits)
	if err != nil {
		return nil, err
	}
	resp, err := c.doRequestExt(ctx, http.MethodPost, "/v1/dispatch/batch", actions, opts)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var results []BatchResult
		if err := json.Unmarshal(body, &results); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return results, nil
	}

	return nil, dispatchResponseError(resp.StatusCode, body)
}

// DispatchBatchDryRun dispatches multiple actions in dry-run mode.
// Rules are evaluated for each action but none are executed and no state is mutated.
func (c *Client) DispatchBatchDryRun(ctx context.Context, actions []*Action) ([]BatchResult, error) {
	resp, err := c.doRequest(ctx, http.MethodPost, "/v1/dispatch/batch?dry_run=true", actions)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var results []BatchResult
		if err := json.Unmarshal(body, &results); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return results, nil
	}

	return nil, dispatchResponseError(resp.StatusCode, body)
}

// ListRules lists all loaded rules.
func (c *Client) ListRules(ctx context.Context) ([]RuleInfo, error) {
	resp, err := c.doRequest(ctx, http.MethodGet, "/v1/rules", nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to list rules"}
	}

	var rules []RuleInfo
	if err := json.NewDecoder(resp.Body).Decode(&rules); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return rules, nil
}

// ReloadRules reloads rules from the configured directory.
func (c *Client) ReloadRules(ctx context.Context) (*ReloadResult, error) {
	resp, err := c.doRequest(ctx, http.MethodPost, "/v1/rules/reload", nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to reload rules"}
	}

	var result ReloadResult
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// SetRuleEnabled enables or disables a specific rule.
func (c *Client) SetRuleEnabled(ctx context.Context, ruleName string, enabled bool) error {
	body := map[string]bool{"enabled": enabled}
	resp, err := c.doRequest(ctx, http.MethodPut, fmt.Sprintf("/v1/rules/%s/enabled", ruleName), body)
	if err != nil {
		return err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return &HTTPError{Status: resp.StatusCode, Message: "Failed to set rule enabled"}
	}
	return nil
}

// QueryAudit queries audit records.
func (c *Client) QueryAudit(ctx context.Context, query *AuditQuery) (*AuditPage, error) {
	path := "/v1/audit"
	if query != nil {
		params := url.Values{}

		if query.Provider != "" {
			params.Set("provider", query.Provider)
		}
		if query.ActionType != "" {
			params.Set("action_type", query.ActionType)
		}
		if query.Outcome != "" {
			params.Set("outcome", query.Outcome)
		}
		if query.Limit > 0 {
			params.Set("limit", strconv.Itoa(query.Limit))
		}
		if query.Offset > 0 {
			params.Set("offset", strconv.Itoa(query.Offset))
		}
		if query.Cursor != "" {
			params.Set("cursor", query.Cursor)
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
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to query audit"}
	}

	var page AuditPage
	if err := json.NewDecoder(resp.Body).Decode(&page); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &page, nil
}

// GetAuditRecord gets a specific audit record by action ID.
func (c *Client) GetAuditRecord(ctx context.Context, actionID string) (*AuditRecord, error) {
	resp, err := c.doRequest(ctx, http.MethodGet, fmt.Sprintf("/v1/audit/%s", actionID), nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNotFound {
		return nil, nil
	}

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get audit record"}
	}

	var record AuditRecord
	if err := json.NewDecoder(resp.Body).Decode(&record); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &record, nil
}

// =============================================================================
// Audit Replay
// =============================================================================

// ReplayAction replays a single action from the audit trail by its action ID.
// The action is reconstructed from the stored payload and dispatched with a new ID.
func (c *Client) ReplayAction(ctx context.Context, actionID string) (*ReplayResult, error) {
	resp, err := c.doRequest(ctx, http.MethodPost, fmt.Sprintf("/v1/audit/%s/replay", actionID), nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var result ReplayResult
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Audit record not found: %s", actionID)}
	}
	if resp.StatusCode == http.StatusUnprocessableEntity {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "No stored payload available for replay"}
	}

	return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to replay action"}
}

// ReplayAudit replays actions from the audit trail matching the given query.
func (c *Client) ReplayAudit(ctx context.Context, query *ReplayQuery) (*ReplaySummary, error) {
	path := "/v1/audit/replay"
	if query != nil {
		params := url.Values{}

		if query.Provider != "" {
			params.Set("provider", query.Provider)
		}
		if query.ActionType != "" {
			params.Set("action_type", query.ActionType)
		}
		if query.Outcome != "" {
			params.Set("outcome", query.Outcome)
		}
		if query.Verdict != "" {
			params.Set("verdict", query.Verdict)
		}
		if query.MatchedRule != "" {
			params.Set("matched_rule", query.MatchedRule)
		}
		if query.From != "" {
			params.Set("from", query.From)
		}
		if query.To != "" {
			params.Set("to", query.To)
		}
		if query.Limit > 0 {
			params.Set("limit", strconv.Itoa(query.Limit))
		}
		if len(params) > 0 {
			path += "?" + params.Encode()
		}
	}

	resp, err := c.doRequest(ctx, http.MethodPost, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to replay audit"}
	}

	var summary ReplaySummary
	if err := json.NewDecoder(resp.Body).Decode(&summary); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &summary, nil
}
