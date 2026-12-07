package acteon

import (
	"encoding/json"
)

// =============================================================================
// Chain Types
// =============================================================================

// ChainSummary is a summary of a chain execution for list responses.
type ChainSummary struct {
	ChainID       string  `json:"chain_id"`
	ChainName     string  `json:"chain_name"`
	Status        string  `json:"status"`
	CurrentStep   int     `json:"current_step"`
	TotalSteps    int     `json:"total_steps"`
	StartedAt     string  `json:"started_at"`
	UpdatedAt     string  `json:"updated_at"`
	ParentChainID *string `json:"parent_chain_id,omitempty"`
}

// ListChainsResponse is the response from listing chain executions.
type ListChainsResponse struct {
	Chains []ChainSummary `json:"chains"`
}

// ChainStepStatus is the detailed status of a single chain step.
// Status is one of: "pending", "running", "completed", "failed", "skipped",
// "waiting_sub_chain", "waiting_parallel". Parallel sub-steps may also
// report "cancelled".
type ChainStepStatus struct {
	Name             string            `json:"name"`
	Provider         string            `json:"provider"`
	Status           string            `json:"status"`
	ResponseBody     map[string]any    `json:"response_body,omitempty"`
	Error            *string           `json:"error,omitempty"`
	CompletedAt      *string           `json:"completed_at,omitempty"`
	SubChain         *string           `json:"sub_chain,omitempty"`
	ChildChainID     *string           `json:"child_chain_id,omitempty"`
	ParallelSubSteps []ChainStepStatus `json:"parallel_sub_steps,omitempty"`
	Attempt          *int              `json:"attempt,omitempty"`
	MaxRetries       *int              `json:"max_retries,omitempty"`
}

// ChainDetailResponse is the full detail response for a chain execution.
type ChainDetailResponse struct {
	WaitState     map[string]interface{} `json:"wait_state,omitempty"`
	ChainID       string                 `json:"chain_id"`
	ChainName     string                 `json:"chain_name"`
	Status        string                 `json:"status"`
	CurrentStep   int                    `json:"current_step"`
	TotalSteps    int                    `json:"total_steps"`
	Steps         []ChainStepStatus      `json:"steps"`
	StartedAt     string                 `json:"started_at"`
	UpdatedAt     string                 `json:"updated_at"`
	ExpiresAt     *string                `json:"expires_at,omitempty"`
	CancelReason  *string                `json:"cancel_reason,omitempty"`
	CancelledBy   *string                `json:"cancelled_by,omitempty"`
	ExecutionPath []string               `json:"execution_path,omitempty"`
	ParentChainID *string                `json:"parent_chain_id,omitempty"`
	ChildChainIDs []string               `json:"child_chain_ids,omitempty"`
}

// =============================================================================
// DAG Types (Chain Visualization)
// =============================================================================

// DagNode is a node in the chain DAG.
type DagNode struct {
	Name             string       `json:"name"`
	NodeType         string       `json:"node_type"`
	Provider         *string      `json:"provider,omitempty"`
	ActionType       *string      `json:"action_type,omitempty"`
	SubChainName     *string      `json:"sub_chain_name,omitempty"`
	Status           *string      `json:"status,omitempty"`
	ChildChainID     *string      `json:"child_chain_id,omitempty"`
	Children         *DagResponse `json:"children,omitempty"`
	ParallelChildren []DagNode    `json:"parallel_children,omitempty"`
	ParallelJoin     *string      `json:"parallel_join,omitempty"`
	Attempt          *int         `json:"attempt,omitempty"`
	MaxRetries       *int         `json:"max_retries,omitempty"`
}

// DagEdge is an edge in the chain DAG.
type DagEdge struct {
	Source          string  `json:"source"`
	Target          string  `json:"target"`
	Label           *string `json:"label,omitempty"`
	OnExecutionPath bool    `json:"on_execution_path"`
}

// DagResponse is the DAG representation of a chain (config or instance).
type DagResponse struct {
	ChainName     string    `json:"chain_name"`
	ChainID       *string   `json:"chain_id,omitempty"`
	Status        *string   `json:"status,omitempty"`
	Nodes         []DagNode `json:"nodes"`
	Edges         []DagEdge `json:"edges"`
	ExecutionPath []string  `json:"execution_path,omitempty"`
}

// CancelChainRequest is the request body for cancelling a chain.
type CancelChainRequest struct {
	Reason      *string `json:"reason,omitempty"`
	CancelledBy *string `json:"cancelled_by,omitempty"`
}

// =============================================================================
// Chain History Types (Retry Attempts)
// =============================================================================

// StepAttemptResponse is a single execution attempt for a chain step.
type StepAttemptResponse struct {
	Attempt     int     `json:"attempt"`
	StartedAt   string  `json:"started_at"`
	CompletedAt *string `json:"completed_at,omitempty"`
	Success     bool    `json:"success"`
	DurationMs  int     `json:"duration_ms"`
	Error       *string `json:"error,omitempty"`
}

// StepHistoryEntry is the retry history for a single chain step.
type StepHistoryEntry struct {
	Name           string                `json:"name"`
	StepIndex      int                   `json:"step_index"`
	CurrentAttempt int                   `json:"current_attempt"`
	MaxRetries     int                   `json:"max_retries"`
	Attempts       []StepAttemptResponse `json:"attempts"`
}

// ChainHistoryResponse is the retry history for a chain execution.
type ChainHistoryResponse struct {
	ChainID   string             `json:"chain_id"`
	ChainName string             `json:"chain_name"`
	Status    string             `json:"status"`
	Steps     []StepHistoryEntry `json:"steps"`
}

// =============================================================================
// DLQ Types (Dead Letter Queue)
// =============================================================================

// DlqStatsResponse is the response from the DLQ stats endpoint.
type DlqStatsResponse struct {
	Enabled      bool `json:"enabled"`
	Count        int  `json:"count"`
	Recoverable  bool `json:"recoverable"`
	CountIsExact bool `json:"count_is_exact"`
}

func (s *DlqStatsResponse) UnmarshalJSON(data []byte) error {
	type wire DlqStatsResponse
	value := wire{CountIsExact: true}
	if err := json.Unmarshal(data, &value); err != nil {
		return err
	}
	*s = DlqStatsResponse(value)
	return nil
}

// DlqEntry is a single dead-letter queue entry.
type DlqEntry struct {
	ActionID   string `json:"action_id"`
	Namespace  string `json:"namespace"`
	Tenant     string `json:"tenant"`
	Provider   string `json:"provider"`
	ActionType string `json:"action_type"`
	Error      string `json:"error"`
	Attempts   int    `json:"attempts"`
	Timestamp  uint64 `json:"timestamp"`
}

// DlqDrainResponse is the response from draining the DLQ.
type DlqDrainResponse struct {
	Entries []DlqEntry `json:"entries"`
	Count   int        `json:"count"`
}

// =============================================================================
// Rule Evaluation Types (Rule Playground)
// =============================================================================

// EvaluateRulesRequest is the request body for rule evaluation.
type EvaluateRulesRequest struct {
	Provider        string                 `json:"provider"`
	ActionType      string                 `json:"action_type"`
	Payload         map[string]interface{} `json:"payload"`
	Metadata        map[string]string      `json:"metadata,omitempty"`
	IncludeDisabled bool                   `json:"include_disabled,omitempty"`
	EvaluateAll     bool                   `json:"evaluate_all,omitempty"`
	EvaluateAt      *string                `json:"evaluate_at,omitempty"`
	MockState       map[string]string      `json:"mock_state,omitempty"`
}

// SemanticMatchDetail contains details about a semantic match evaluation.
type SemanticMatchDetail struct {
	// ExtractedText is the text that was extracted and compared.
	ExtractedText string `json:"extracted_text"`
	// Topic is the topic the text was compared against.
	Topic string `json:"topic"`
	// Similarity is the computed similarity score.
	Similarity float64 `json:"similarity"`
	// Threshold is the threshold that was configured on the rule.
	Threshold float64 `json:"threshold"`
}

// RuleTraceEntry is a per-rule trace entry from rule evaluation.
type RuleTraceEntry struct {
	RuleName               string               `json:"rule_name"`
	Priority               int                  `json:"priority"`
	Enabled                bool                 `json:"enabled"`
	ConditionDisplay       string               `json:"condition_display"`
	Result                 string               `json:"result"`
	EvaluationDuration     uint64               `json:"evaluation_duration_us"`
	Action                 string               `json:"action"`
	Source                 string               `json:"source"`
	Description            *string              `json:"description,omitempty"`
	SkipReason             *string              `json:"skip_reason,omitempty"`
	Error                  *string              `json:"error,omitempty"`
	SemanticDetails        *SemanticMatchDetail `json:"semantic_details,omitempty"`
	ModifyPatch            json.RawMessage      `json:"modify_patch,omitempty"`
	ModifiedPayloadPreview json.RawMessage      `json:"modified_payload_preview,omitempty"`
}

// TraceContext holds contextual information from rule evaluation.
type TraceContext struct {
	Time              map[string]interface{} `json:"time"`
	EnvironmentKeys   []string               `json:"environment_keys"`
	AccessedStateKeys []string               `json:"accessed_state_keys,omitempty"`
	EffectiveTimezone *string                `json:"effective_timezone,omitempty"`
}

// EvaluateRulesResponse is the response from rule evaluation.
type EvaluateRulesResponse struct {
	Verdict             string                 `json:"verdict"`
	MatchedRule         *string                `json:"matched_rule,omitempty"`
	HasErrors           bool                   `json:"has_errors"`
	TotalRulesEvaluated int                    `json:"total_rules_evaluated"`
	TotalRulesSkipped   int                    `json:"total_rules_skipped"`
	EvaluationDuration  uint64                 `json:"evaluation_duration_us"`
	Trace               []RuleTraceEntry       `json:"trace"`
	Context             TraceContext           `json:"context"`
	ModifiedPayload     map[string]interface{} `json:"modified_payload,omitempty"`
}

// =============================================================================
// SSE Types (Server-Sent Events)
// =============================================================================

// SubscribeOptions contains optional parameters for the Subscribe method.
type SubscribeOptions struct {
	IncludeHistory *bool
}

// StreamOptions contains optional filter parameters for the Stream method.
type StreamOptions struct {
	ActionType  *string
	Outcome     *string
	EventType   *string
	ChainID     *string
	GroupID     *string
	ActionID    *string
	LastEventID *string
}

// SseEvent represents a single Server-Sent Event.
type SseEvent struct {
	ID    string `json:"id,omitempty"`
	Event string `json:"event,omitempty"`
	Data  string `json:"data,omitempty"`
}

// =============================================================================
// Provider Health Types
// =============================================================================

// ProviderHealthStatus represents health and metrics for a single provider.
type ProviderHealthStatus struct {
	HealthCheckedAt     *int64  `json:"health_checked_at,omitempty"`
	HealthCacheTtlMs    *uint64 `json:"health_cache_ttl_ms,omitempty"`
	Provider            string  `json:"provider"`
	Healthy             bool    `json:"healthy"`
	HealthCheckError    *string `json:"health_check_error,omitempty"`
	CircuitBreakerState string  `json:"circuit_breaker_state"`
	TotalRequests       int     `json:"total_requests"`
	Successes           int     `json:"successes"`
	Failures            int     `json:"failures"`
	SuccessRate         float64 `json:"success_rate"`
	AvgLatencyMs        float64 `json:"avg_latency_ms"`
	P50LatencyMs        float64 `json:"p50_latency_ms"`
	P95LatencyMs        float64 `json:"p95_latency_ms"`
	P99LatencyMs        float64 `json:"p99_latency_ms"`
	LastRequestAt       *int64  `json:"last_request_at,omitempty"`
	LastError           *string `json:"last_error,omitempty"`
}

// ListProviderHealthResponse is the response from listing provider health.
type ListProviderHealthResponse struct {
	Providers []ProviderHealthStatus `json:"providers"`
}

// =============================================================================
// WASM Plugin Types
// =============================================================================

// WasmPluginConfig holds resource configuration for a WASM plugin.
type WasmPluginConfig struct {
	MemoryLimitBytes     *int64   `json:"memory_limit_bytes,omitempty"`
	TimeoutMs            *int64   `json:"timeout_ms,omitempty"`
	AllowedHostFunctions []string `json:"allowed_host_functions,omitempty"`
}

// WasmPlugin represents a registered WASM plugin.
type WasmPlugin struct {
	Name            string            `json:"name"`
	Description     *string           `json:"description,omitempty"`
	Status          string            `json:"status"`
	Enabled         bool              `json:"enabled"`
	Config          *WasmPluginConfig `json:"config,omitempty"`
	CreatedAt       string            `json:"created_at"`
	UpdatedAt       string            `json:"updated_at"`
	InvocationCount int64             `json:"invocation_count"`
}

// RegisterPluginRequest is the request to register a new WASM plugin.
type RegisterPluginRequest struct {
	Name        string            `json:"name"`
	Description string            `json:"description,omitempty"`
	WasmBytes   string            `json:"wasm_bytes,omitempty"`
	WasmPath    string            `json:"wasm_path,omitempty"`
	Config      *WasmPluginConfig `json:"config,omitempty"`
}

// ListPluginsResponse is the response from listing WASM plugins.
type ListPluginsResponse struct {
	Plugins []WasmPlugin `json:"plugins"`
	Count   int          `json:"count"`
}

// PluginInvocationRequest is the request to test-invoke a WASM plugin.
type PluginInvocationRequest struct {
	Function string         `json:"function,omitempty"`
	Input    map[string]any `json:"input"`
}

// PluginInvocationResponse is the response from test-invoking a WASM plugin.
type PluginInvocationResponse struct {
	Verdict    bool           `json:"verdict"`
	Message    *string        `json:"message,omitempty"`
	Metadata   map[string]any `json:"metadata,omitempty"`
	DurationMs *float64       `json:"duration_ms,omitempty"`
}

// =============================================================================
// Compliance Types (SOC2/HIPAA)
// =============================================================================

// ComplianceStatus represents the current compliance configuration.
type ComplianceStatus struct {
	Mode            string `json:"mode"`
	SyncAuditWrites bool   `json:"sync_audit_writes"`
	ImmutableAudit  bool   `json:"immutable_audit"`
	HashChain       bool   `json:"hash_chain"`
}

// HashChainVerification is the result of verifying an audit hash chain.
type HashChainVerification struct {
	Valid          bool    `json:"valid"`
	RecordsChecked uint64  `json:"records_checked"`
	FirstBrokenAt  *string `json:"first_broken_at,omitempty"`
	FirstRecordID  *string `json:"first_record_id,omitempty"`
	LastRecordID   *string `json:"last_record_id,omitempty"`
}

// VerifyHashChainRequest is the request body for hash chain verification.
type VerifyHashChainRequest struct {
	From *string `json:"from,omitempty"`
	To   *string `json:"to,omitempty"`
}

// =============================================================================
// Payload Template Types
// =============================================================================

// TemplateInfo represents a payload template.
type TemplateInfo struct {
	ID          string            `json:"id"`
	Name        string            `json:"name"`
	Namespace   string            `json:"namespace"`
	Tenant      string            `json:"tenant"`
	Content     string            `json:"content"`
	CreatedAt   string            `json:"created_at"`
	UpdatedAt   string            `json:"updated_at"`
	Description *string           `json:"description,omitempty"`
	Labels      map[string]string `json:"labels,omitempty"`
}

// CreateTemplateRequest is the request to create a payload template.
type CreateTemplateRequest struct {
	Name string `json:"name"`

	Content     string            `json:"content"`
	Description string            `json:"description,omitempty"`
	Labels      map[string]string `json:"labels,omitempty"`
}

// UpdateTemplateRequest is the request to update a payload template.
type UpdateTemplateRequest struct {
	Content     *string           `json:"content,omitempty"`
	Description *string           `json:"description,omitempty"`
	Labels      map[string]string `json:"labels,omitempty"`
}

// TemplateQuery pages template and profile discovery. Preserve limit and offset
// when following NextCursor, including after an empty page.
type TemplateQuery struct {
	Limit  *int
	Offset *int
	Cursor *string
}

// ListTemplatesResponse is the response from listing templates.
type ListTemplatesResponse struct {
	Templates      []TemplateInfo `json:"templates"`
	Count          int            `json:"count"`
	NextCursor     *string        `json:"next_cursor,omitempty"`
	Examined       int            `json:"examined"`
	IndexMigration bool           `json:"index_migration"`
}

// TemplateProfileField represents a field in a template profile.
// It is either an inline string value or a reference object {"$ref": "template-name"}.
// Use json.RawMessage for flexible deserialization.
type TemplateProfileField = json.RawMessage

// TemplateProfileInfo represents a template profile that groups multiple templates.
type TemplateProfileInfo struct {
	ID          string                          `json:"id"`
	Name        string                          `json:"name"`
	Namespace   string                          `json:"namespace"`
	Tenant      string                          `json:"tenant"`
	Fields      map[string]TemplateProfileField `json:"fields"`
	CreatedAt   string                          `json:"created_at"`
	UpdatedAt   string                          `json:"updated_at"`
	Description *string                         `json:"description,omitempty"`
	Labels      map[string]string               `json:"labels,omitempty"`
}

// CreateProfileRequest is the request to create a template profile.
type CreateProfileRequest struct {
	Name string `json:"name"`

	Fields      map[string]TemplateProfileField `json:"fields"`
	Description string                          `json:"description,omitempty"`
	Labels      map[string]string               `json:"labels,omitempty"`
}

// UpdateProfileRequest is the request to update a template profile.
type UpdateProfileRequest struct {
	Fields      map[string]TemplateProfileField `json:"fields,omitempty"`
	Description *string                         `json:"description,omitempty"`
	Labels      map[string]string               `json:"labels,omitempty"`
}

// ListProfilesResponse is the response from listing template profiles.
type ListProfilesResponse struct {
	Profiles       []TemplateProfileInfo `json:"profiles"`
	Count          int                   `json:"count"`
	NextCursor     *string               `json:"next_cursor,omitempty"`
	Examined       int                   `json:"examined"`
	IndexMigration bool                  `json:"index_migration"`
}

// RenderPreviewRequest is the request to render a template profile with payload data.
type RenderPreviewRequest struct {
	Profile string `json:"profile"`

	Payload map[string]any `json:"payload"`
}

// RenderPreviewResponse is the response from rendering a template profile.
type RenderPreviewResponse struct {
	Rendered map[string]string `json:"rendered"`
}

// =============================================================================
// Provider Payload Helpers
// =============================================================================

// NewTwilioSmsPayload creates a payload for the Twilio SMS provider.
func NewTwilioSmsPayload(to, body string) map[string]any {
	return map[string]any{
		"to":   to,
		"body": body,
	}
}

// NewTwilioSmsPayloadWithOptions creates a Twilio SMS payload with optional fields.
func NewTwilioSmsPayloadWithOptions(to, body string, from string, mediaURL string) map[string]any {
	p := NewTwilioSmsPayload(to, body)
	if from != "" {
		p["from"] = from
	}
	if mediaURL != "" {
		p["media_url"] = mediaURL
	}
	return p
}

// NewTeamsMessagePayload creates a payload for the Microsoft Teams provider.
func NewTeamsMessagePayload(text string) map[string]any {
	return map[string]any{
		"text": text,
	}
}

// NewTeamsMessagePayloadWithOptions creates a Teams message payload with optional fields.
func NewTeamsMessagePayloadWithOptions(text, title, themeColor string) map[string]any {
	p := NewTeamsMessagePayload(text)
	if title != "" {
		p["title"] = title
	}
	if themeColor != "" {
		p["theme_color"] = themeColor
	}
	return p
}

// NewTeamsAdaptiveCardPayload creates a payload for Teams with an Adaptive Card.
func NewTeamsAdaptiveCardPayload(card map[string]any) map[string]any {
	return map[string]any{
		"adaptive_card": card,
	}
}

// NewDiscordMessagePayload creates a payload for the Discord webhook provider.
func NewDiscordMessagePayload(content string) map[string]any {
	return map[string]any{
		"content": content,
	}
}

// NewDiscordEmbedPayload creates a Discord payload with an embed.
func NewDiscordEmbedPayload(embeds []map[string]any) map[string]any {
	return map[string]any{
		"embeds": embeds,
	}
}

// NewDiscordMessagePayloadWithOptions creates a Discord payload with all options.
func NewDiscordMessagePayloadWithOptions(content, username, avatarURL string, embeds []map[string]any) map[string]any {
	p := map[string]any{}
	if content != "" {
		p["content"] = content
	}
	if username != "" {
		p["username"] = username
	}
	if avatarURL != "" {
		p["avatar_url"] = avatarURL
	}
	if len(embeds) > 0 {
		p["embeds"] = embeds
	}
	return p
}
