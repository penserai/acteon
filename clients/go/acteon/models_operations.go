package acteon

// =============================================================================
// Event Types (State Machine Lifecycle)
// =============================================================================

// EventQuery contains query parameters for listing events.
type EventQuery struct {
	Status string
	Limit  int
	Cursor *string
}

// EventState represents the current state of an event.
type EventState struct {
	Fingerprint string  `json:"fingerprint"`
	State       string  `json:"state"`
	ActionType  *string `json:"action_type,omitempty"`
	UpdatedAt   *string `json:"updated_at,omitempty"`
}

// EventListResponse represents the response from listing events.
type EventListResponse struct {
	Events         []EventState `json:"events"`
	Count          int          `json:"count"`
	NextCursor     *string      `json:"next_cursor,omitempty"`
	Examined       int          `json:"examined"`
	IndexMigration bool         `json:"index_migration"`
}

// TransitionResponse represents the response from transitioning an event.
type TransitionResponse struct {
	Fingerprint   string `json:"fingerprint"`
	PreviousState string `json:"previous_state"`
	NewState      string `json:"new_state"`
	Notify        bool   `json:"notify"`
}

// =============================================================================
// Group Types (Event Batching)
// =============================================================================

// GroupSummary represents a summary of an event group.
type GroupSummary struct {
	GroupID    string  `json:"group_id"`
	GroupKey   string  `json:"group_key"`
	EventCount int     `json:"event_count"`
	State      string  `json:"state"`
	NotifyAt   *string `json:"notify_at,omitempty"`
	CreatedAt  *string `json:"created_at,omitempty"`
}

// GroupListResponse represents the response from listing groups.
type GroupListResponse struct {
	Groups []GroupSummary `json:"groups"`
	Total  int            `json:"total"`
}

// GroupDetail represents detailed information about a group.
type GroupDetail struct {
	Group  GroupSummary      `json:"group"`
	Events []string          `json:"events"`
	Labels map[string]string `json:"labels"`
}

// FlushGroupResponse represents the response from flushing a group.
type FlushGroupResponse struct {
	GroupID    string `json:"group_id"`
	EventCount int    `json:"event_count"`
	Notified   bool   `json:"notified"`
}

// =============================================================================
// Approval Types (Human-in-the-Loop)
// =============================================================================

// ApprovalActionResponse represents the response from approving or rejecting an action.
type ApprovalActionResponse struct {
	ID      string         `json:"id"`
	Status  string         `json:"status"`
	Outcome map[string]any `json:"outcome,omitempty"`
}

// ApprovalStatus represents the public-facing approval status (no payload exposed).
type ApprovalStatus struct {
	Token     string  `json:"token"`
	Status    string  `json:"status"`
	Rule      string  `json:"rule"`
	CreatedAt string  `json:"created_at"`
	ExpiresAt string  `json:"expires_at"`
	DecidedAt *string `json:"decided_at,omitempty"`
	Message   *string `json:"message,omitempty"`
}

// ApprovalListResponse represents the response from listing pending approvals.
type ApprovalListResponse struct {
	Approvals []ApprovalStatus `json:"approvals"`
	Count     int              `json:"count"`
}

// =============================================================================
// Webhook Helpers
// =============================================================================

// WebhookPayload represents the payload for a webhook action.
//
// Use this to build the payload for an Action targeted at the webhook provider.
type WebhookPayload struct {
	// URL is the target URL for the webhook request.
	URL string `json:"url"`
	// Method is the HTTP method (default: "POST").
	Method string `json:"method"`
	// Body is the JSON body to send to the webhook endpoint.
	Body map[string]any `json:"body"`
	// Headers contains additional HTTP headers to include.
	Headers map[string]string `json:"headers,omitempty"`
}

// ToPayload converts the WebhookPayload to a generic map suitable for an Action payload.
func (w *WebhookPayload) ToPayload() map[string]any {
	result := map[string]any{
		"url":    w.URL,
		"method": w.Method,
		"body":   w.Body,
	}
	if len(w.Headers) > 0 {
		result["headers"] = w.Headers
	}
	return result
}

// NewWebhookAction creates an Action targeting the webhook provider.
//
// This is a convenience function that constructs a properly formatted Action
// for the webhook provider, wrapping the URL, method, headers, and body into
// the payload.
func NewWebhookAction(url string, body map[string]any) *Action {
	payload := &WebhookPayload{
		URL:    url,
		Method: "POST",
		Body:   body,
	}
	return NewAction("webhook", "webhook", payload.ToPayload())
}

// NewWebhookActionWithOptions creates a webhook Action with additional options.
func NewWebhookActionWithOptions(namespace, tenant, url, method string, body map[string]any, headers map[string]string) *Action {
	payload := &WebhookPayload{
		URL:     url,
		Method:  method,
		Body:    body,
		Headers: headers,
	}
	return NewAction("webhook", "webhook", payload.ToPayload())
}

// WithWebhookMethod sets a custom HTTP method for a webhook action.
func (a *Action) WithWebhookMethod(method string) *Action {
	if a.Payload != nil {
		a.Payload["method"] = method
	}
	return a
}

// WithWebhookHeaders sets additional headers for a webhook action.
func (a *Action) WithWebhookHeaders(headers map[string]string) *Action {
	if a.Payload != nil {
		a.Payload["headers"] = headers
	}
	return a
}

// ReplayResult is the result of replaying a single action.
type ReplayResult struct {
	OriginalActionID string  `json:"original_action_id"`
	NewActionID      string  `json:"new_action_id"`
	Success          bool    `json:"success"`
	Error            *string `json:"error,omitempty"`
}

// ReplaySummary is the summary of a bulk replay operation.
type ReplaySummary struct {
	Replayed int            `json:"replayed"`
	Failed   int            `json:"failed"`
	Skipped  int            `json:"skipped"`
	Results  []ReplayResult `json:"results"`
}

// ReplayQuery contains query parameters for bulk audit replay.
type ReplayQuery struct {
	Provider    string
	ActionType  string
	Outcome     string
	Verdict     string
	MatchedRule string
	From        string
	To          string
	Limit       int
}

// =============================================================================
// Recurring Action Types
// =============================================================================

// CreateRecurringAction is the request to create a recurring action.
type CreateRecurringAction struct {
	Provider       string            `json:"provider"`
	ActionType     string            `json:"action_type"`
	Payload        map[string]any    `json:"payload"`
	CronExpression string            `json:"cron_expression"`
	Name           string            `json:"name,omitempty"`
	Metadata       map[string]string `json:"metadata,omitempty"`
	Timezone       string            `json:"timezone,omitempty"`
	EndDate        string            `json:"end_date,omitempty"`
	MaxExecutions  *int              `json:"max_executions,omitempty"`
	Description    string            `json:"description,omitempty"`
	DedupKey       string            `json:"dedup_key,omitempty"`
	Labels         map[string]string `json:"labels,omitempty"`
}

// CreateRecurringResponse is the response from creating a recurring action.
type CreateRecurringResponse struct {
	ID              string  `json:"id"`
	Status          string  `json:"status"`
	Name            *string `json:"name,omitempty"`
	NextExecutionAt *string `json:"next_execution_at,omitempty"`
}

// RecurringFilter contains query parameters for listing recurring actions.
type RecurringFilter struct {
	Status string
	Limit  int
	Offset int
}

// RecurringSummary is a summary of a recurring action in list responses.
type RecurringSummary struct {
	ID              string  `json:"id"`
	Namespace       string  `json:"namespace"`
	Tenant          string  `json:"tenant"`
	CronExpr        string  `json:"cron_expr"`
	Timezone        string  `json:"timezone"`
	Enabled         bool    `json:"enabled"`
	Provider        string  `json:"provider"`
	ActionType      string  `json:"action_type"`
	ExecutionCount  int     `json:"execution_count"`
	CreatedAt       string  `json:"created_at"`
	NextExecutionAt *string `json:"next_execution_at,omitempty"`
	Description     *string `json:"description,omitempty"`
}

// ListRecurringResponse is the response from listing recurring actions.
type ListRecurringResponse struct {
	RecurringActions []RecurringSummary `json:"recurring_actions"`
	Count            int                `json:"count"`
}

// RecurringDetail is detailed information about a recurring action.
type RecurringDetail struct {
	ID              string            `json:"id"`
	Namespace       string            `json:"namespace"`
	Tenant          string            `json:"tenant"`
	CronExpr        string            `json:"cron_expr"`
	Timezone        string            `json:"timezone"`
	Enabled         bool              `json:"enabled"`
	Provider        string            `json:"provider"`
	ActionType      string            `json:"action_type"`
	Payload         map[string]any    `json:"payload"`
	Metadata        map[string]string `json:"metadata"`
	ExecutionCount  int               `json:"execution_count"`
	CreatedAt       string            `json:"created_at"`
	UpdatedAt       string            `json:"updated_at"`
	Labels          map[string]string `json:"labels"`
	NextExecutionAt *string           `json:"next_execution_at,omitempty"`
	LastExecutedAt  *string           `json:"last_executed_at,omitempty"`
	EndsAt          *string           `json:"ends_at,omitempty"`
	Description     *string           `json:"description,omitempty"`
	DedupKey        *string           `json:"dedup_key,omitempty"`
}

// UpdateRecurringAction is the request to update a recurring action.
type UpdateRecurringAction struct {
	Name           *string           `json:"name,omitempty"`
	Payload        map[string]any    `json:"payload,omitempty"`
	Metadata       map[string]string `json:"metadata,omitempty"`
	CronExpression *string           `json:"cron_expression,omitempty"`
	Timezone       *string           `json:"timezone,omitempty"`
	EndDate        *string           `json:"end_date,omitempty"`
	MaxExecutions  *int              `json:"max_executions,omitempty"`
	Description    *string           `json:"description,omitempty"`
	DedupKey       *string           `json:"dedup_key,omitempty"`
	Labels         map[string]string `json:"labels,omitempty"`
}

// RecurringLifecycleRequest is the body for pause/resume endpoints.
type RecurringLifecycleRequest struct {
}

// =============================================================================
// Quota Types
// =============================================================================

// CreateQuotaRequest is the request to create a quota policy.
//
// Provider is an optional provider scope. When empty, the policy is
// generic and counts every dispatch for the tenant. When set, only
// dispatches whose action.Provider equals this value count against
// (and are enforced by) this policy. Generic and per-provider
// policies may coexist for the same (Namespace, Tenant) pair.
type CreateQuotaRequest struct {
	// Enabled defaults to true when omitted; use a pointer to send false.
	Enabled  *bool  `json:"enabled,omitempty"`
	Provider string `json:"provider,omitempty"`
	// Principal is an optional caller-id scope. When empty, the
	// policy applies to every caller. When set, only dispatches
	// made by that caller (API key name or JWT subject) count
	// against the policy.
	Principal string `json:"principal,omitempty"`
	// PerPrincipal, when true, maintains a separate counter per
	// authenticated caller — useful for "every user gets X/day"
	// policies without a record per user. Ignored if Principal
	// is also set.
	PerPrincipal    bool              `json:"per_principal,omitempty"`
	MaxActions      int64             `json:"max_actions"`
	Window          string            `json:"window"`
	OverageBehavior string            `json:"overage_behavior"`
	Description     string            `json:"description,omitempty"`
	Labels          map[string]string `json:"labels,omitempty"`
}

// UpdateQuotaRequest is the request to update a quota policy.
type UpdateQuotaRequest struct {
	PerPrincipal *bool `json:"per_principal,omitempty"`
	// Labels replaces the full set; pointer to an empty map clears labels.
	Labels          *map[string]string `json:"labels,omitempty"`
	MaxActions      *int64             `json:"max_actions,omitempty"`
	Window          *string            `json:"window,omitempty"`
	OverageBehavior *string            `json:"overage_behavior,omitempty"`
	Description     *string            `json:"description,omitempty"`
	Enabled         *bool              `json:"enabled,omitempty"`
}

// QuotaPolicy represents a quota policy.
//
// Provider is the optional provider scope: empty ("") for generic
// catch-all policies, or a provider name (e.g. "slack") when the
// policy is scoped to a single provider.
type QuotaPolicy struct {
	ID        string `json:"id"`
	Namespace string `json:"namespace"`
	Tenant    string `json:"tenant"`
	Provider  string `json:"provider,omitempty"`
	// Principal is the optional caller-id scope: empty ("") to
	// apply to every caller, or a caller id (API key name or JWT
	// subject) to scope the policy to that caller only.
	Principal string `json:"principal,omitempty"`
	// PerPrincipal indicates the policy maintains a separate
	// counter per authenticated caller.
	PerPrincipal    bool              `json:"per_principal"`
	MaxActions      int64             `json:"max_actions"`
	Window          string            `json:"window"`
	OverageBehavior string            `json:"overage_behavior"`
	Enabled         bool              `json:"enabled"`
	CreatedAt       string            `json:"created_at"`
	UpdatedAt       string            `json:"updated_at"`
	Description     *string           `json:"description,omitempty"`
	Labels          map[string]string `json:"labels,omitempty"`
}

// ListQuotasResponse is the response from listing quota policies.
type ListQuotasResponse struct {
	NextCursor     *string       `json:"next_cursor,omitempty"`
	Examined       int           `json:"examined"`
	IndexMigration bool          `json:"index_migration"`
	Quotas         []QuotaPolicy `json:"quotas"`
	Count          int           `json:"count"`
}

// QuotaUsage represents current usage statistics for a quota.
type QuotaUsage struct {
	Tenant          string `json:"tenant"`
	Namespace       string `json:"namespace"`
	Used            int64  `json:"used"`
	Limit           int64  `json:"limit"`
	Remaining       int64  `json:"remaining"`
	Window          string `json:"window"`
	ResetsAt        string `json:"resets_at"`
	OverageBehavior string `json:"overage_behavior"`
}

// =============================================================================
// Silence Types
// =============================================================================

// SilenceMatcher is a single label matcher inside a silence.
// Op is one of "equal", "not_equal", "regex", "not_regex". All
// matchers in a silence are AND-ed. Regex patterns are capped at
// 256 characters and a 64 KB compiled DFA server-side to prevent
// ReDoS.
type SilenceMatcher struct {
	Name  string `json:"name"`
	Value string `json:"value"`
	Op    string `json:"op"`
}

// CreateSilenceRequest is the request to create a silence.
//
// Either EndsAt or DurationSeconds must be supplied. When StartsAt
// is zero/empty, the server uses its current time.
type CreateSilenceRequest struct {
	Matchers        []SilenceMatcher `json:"matchers"`
	Comment         string           `json:"comment"`
	StartsAt        *string          `json:"starts_at,omitempty"`
	EndsAt          *string          `json:"ends_at,omitempty"`
	DurationSeconds *int64           `json:"duration_seconds,omitempty"`
}

// UpdateSilenceRequest is the request to extend a silence or edit
// its comment. Matchers are immutable — to change them, expire the
// silence and create a new one.
type UpdateSilenceRequest struct {
	EndsAt  *string `json:"ends_at,omitempty"`
	Comment *string `json:"comment,omitempty"`
}

// Silence is a time-bounded label-pattern mute.
//
// Active is true when the current server time is within
// [StartsAt, EndsAt).
type Silence struct {
	ID        string           `json:"id"`
	Namespace string           `json:"namespace"`
	Tenant    string           `json:"tenant"`
	Matchers  []SilenceMatcher `json:"matchers"`
	StartsAt  string           `json:"starts_at"`
	EndsAt    string           `json:"ends_at"`
	CreatedBy string           `json:"created_by"`
	Comment   string           `json:"comment"`
	CreatedAt string           `json:"created_at"`
	UpdatedAt string           `json:"updated_at"`
	Active    bool             `json:"active"`
}

// ListSilencesResponse is the response from listing silences.
type ListSilencesResponse struct {
	Silences []Silence `json:"silences"`
	Count    int       `json:"count"`
}

// =============================================================================
// Time Interval Types
// =============================================================================

// TimeOfDayInput is a time-of-day window in `HH:MM` form (24-hour clock).
type TimeOfDayInput struct {
	Start string `json:"start"`
	End   string `json:"end"`
}

// NumericRange is an inclusive integer range used for weekdays,
// days of month, months, and years.
type NumericRange struct {
	Start int `json:"start"`
	End   int `json:"end"`
}

// TimeRange is one element of a TimeInterval. Empty fields mean "any".
type TimeRange struct {
	Times       []TimeOfDayInput `json:"times,omitempty"`
	Weekdays    []NumericRange   `json:"weekdays,omitempty"`
	DaysOfMonth []NumericRange   `json:"days_of_month,omitempty"`
	Months      []NumericRange   `json:"months,omitempty"`
	Years       []NumericRange   `json:"years,omitempty"`
}

// CreateTimeIntervalRequest is the body for POST /v1/time-intervals.
type CreateTimeIntervalRequest struct {
	Name string `json:"name"`

	TimeRanges  []TimeRange `json:"time_ranges"`
	Location    *string     `json:"location,omitempty"`
	Description *string     `json:"description,omitempty"`
}

// UpdateTimeIntervalRequest is a partial update; nil fields are unchanged.
type UpdateTimeIntervalRequest struct {
	TimeRanges  *[]TimeRange `json:"time_ranges,omitempty"`
	Location    *string      `json:"location,omitempty"`
	Description *string      `json:"description,omitempty"`
}

// TimeInterval is a tenant-scoped recurring schedule.
type TimeInterval struct {
	Name        string      `json:"name"`
	Namespace   string      `json:"namespace"`
	Tenant      string      `json:"tenant"`
	TimeRanges  []TimeRange `json:"time_ranges"`
	Location    *string     `json:"location,omitempty"`
	Description *string     `json:"description,omitempty"`
	CreatedBy   string      `json:"created_by"`
	CreatedAt   string      `json:"created_at"`
	UpdatedAt   string      `json:"updated_at"`
	MatchesNow  bool        `json:"matches_now"`
}

// ListTimeIntervalsResponse is the response from listing time intervals.
type ListTimeIntervalsResponse struct {
	TimeIntervals []TimeInterval `json:"time_intervals"`
	Count         int            `json:"count"`
}

// =============================================================================
// Retention Policy Types
// =============================================================================

// CreateRetentionRequest is the request to create a retention policy.
type CreateRetentionRequest struct {
	AuditTTLSeconds      int64             `json:"audit_ttl_seconds"`
	StateTTLSeconds      int64             `json:"state_ttl_seconds"`
	EventTTLSeconds      int64             `json:"event_ttl_seconds"`
	TimelineTTLSeconds   *int64            `json:"timeline_ttl_seconds,omitempty"`
	CdcLedgerTTLSeconds  *int64            `json:"cdc_ledger_ttl_seconds,omitempty"`
	CdcArchiveTTLSeconds *int64            `json:"cdc_archive_ttl_seconds,omitempty"`
	ComplianceHold       bool              `json:"compliance_hold,omitempty"`
	Description          string            `json:"description,omitempty"`
	Labels               map[string]string `json:"labels,omitempty"`
}

// UpdateRetentionRequest is the request to update a retention policy.
type UpdateRetentionRequest struct {
	Enabled              *bool             `json:"enabled,omitempty"`
	AuditTTLSeconds      *int64            `json:"audit_ttl_seconds,omitempty"`
	StateTTLSeconds      *int64            `json:"state_ttl_seconds,omitempty"`
	EventTTLSeconds      *int64            `json:"event_ttl_seconds,omitempty"`
	TimelineTTLSeconds   *int64            `json:"timeline_ttl_seconds,omitempty"`
	CdcLedgerTTLSeconds  *int64            `json:"cdc_ledger_ttl_seconds,omitempty"`
	CdcArchiveTTLSeconds *int64            `json:"cdc_archive_ttl_seconds,omitempty"`
	ComplianceHold       *bool             `json:"compliance_hold,omitempty"`
	Description          *string           `json:"description,omitempty"`
	Labels               map[string]string `json:"labels,omitempty"`
}

// RetentionPolicy represents a retention policy.
type RetentionPolicy struct {
	ID                   string            `json:"id"`
	Namespace            string            `json:"namespace"`
	Tenant               string            `json:"tenant"`
	Enabled              bool              `json:"enabled"`
	AuditTTLSeconds      *int64            `json:"audit_ttl_seconds"`
	StateTTLSeconds      *int64            `json:"state_ttl_seconds"`
	EventTTLSeconds      *int64            `json:"event_ttl_seconds"`
	TimelineTTLSeconds   *int64            `json:"timeline_ttl_seconds,omitempty"`
	CdcLedgerTTLSeconds  *int64            `json:"cdc_ledger_ttl_seconds,omitempty"`
	CdcArchiveTTLSeconds *int64            `json:"cdc_archive_ttl_seconds,omitempty"`
	ComplianceHold       bool              `json:"compliance_hold"`
	CreatedAt            string            `json:"created_at"`
	UpdatedAt            string            `json:"updated_at"`
	Description          *string           `json:"description,omitempty"`
	Labels               map[string]string `json:"labels,omitempty"`
}

// ListRetentionResponse is the response from listing retention policies.
type ListRetentionResponse struct {
	NextCursor     *string           `json:"next_cursor,omitempty"`
	Examined       int               `json:"examined"`
	IndexMigration bool              `json:"index_migration"`
	Policies       []RetentionPolicy `json:"policies"`
	Count          int               `json:"count"`
}
