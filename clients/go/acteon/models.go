package acteon

import (
	"encoding/json"
	"time"

	"github.com/google/uuid"
)

// Attachment represents an attachment on an action.
type Attachment struct {
	ID          string `json:"id"`
	Name        string `json:"name"`
	Filename    string `json:"filename"`
	ContentType string `json:"content_type"`
	DataBase64  string `json:"data_base64"`
}

// NewAttachment creates an attachment with explicit metadata and base64-encoded data.
func NewAttachment(id, name, filename, contentType, dataBase64 string) Attachment {
	return Attachment{
		ID:          id,
		Name:        name,
		Filename:    filename,
		ContentType: contentType,
		DataBase64:  dataBase64,
	}
}

// Action represents an action to be dispatched through Acteon.
type Action struct {
	ID string `json:"id"`

	Provider    string          `json:"provider"`
	ActionType  string          `json:"action_type"`
	Payload     map[string]any  `json:"payload"`
	DedupKey    string          `json:"dedup_key,omitempty"`
	Metadata    *ActionMetadata `json:"metadata,omitempty"`
	CreatedAt   time.Time       `json:"created_at"`
	Template    string          `json:"template,omitempty"`
	Attachments []Attachment    `json:"attachments,omitempty"`
	Signature   string          `json:"signature,omitempty"`
	SignerID    string          `json:"signer_id,omitempty"`
	// Kid is an optional key identifier for rotation. When the same
	// SignerID has multiple active keys on the server, Kid selects
	// the specific key to verify against. Discoverable via
	// GET /.well-known/acteon-signing-keys.
	Kid string `json:"kid,omitempty"`
}

// ActionMetadata contains optional metadata for an action.
type ActionMetadata struct {
	Labels map[string]string `json:"labels,omitempty"`
}

// MarshalJSON matches Rust ActionMetadata's flattened wire representation.
func (m ActionMetadata) MarshalJSON() ([]byte, error) {
	if m.Labels == nil {
		return []byte("{}"), nil
	}
	return json.Marshal(m.Labels)
}

func (m *ActionMetadata) UnmarshalJSON(data []byte) error {
	return json.Unmarshal(data, &m.Labels)
}

// NewAction creates a new action with an auto-generated ID.
func NewAction(provider, actionType string, payload map[string]any) *Action {
	return &Action{
		ID: uuid.New().String(),

		Provider:   provider,
		ActionType: actionType,
		Payload:    payload,
		CreatedAt:  time.Now().UTC(),
	}
}

// WithDedupKey sets the deduplication key.
func (a *Action) WithDedupKey(key string) *Action {
	a.DedupKey = key
	return a
}

// WithMetadata sets the metadata labels.
func (a *Action) WithMetadata(labels map[string]string) *Action {
	a.Metadata = &ActionMetadata{Labels: labels}
	return a
}

// WithAttachments sets the attachments on the action.
func (a *Action) WithAttachments(attachments []Attachment) *Action {
	a.Attachments = attachments
	return a
}

// ProviderResponse represents a response from a provider.
type ProviderResponse struct {
	Status  string            `json:"status"`
	Body    map[string]any    `json:"body"`
	Headers map[string]string `json:"headers"`
}

// ProviderWorkPending describes retained work that must be observed, never resent.
type ProviderWorkPending struct {
	ExecutionID string            `json:"execution_id"`
	Attempts    uint32            `json:"attempts"`
	State       ProviderWorkState `json:"state"`
}

// ProviderWorkState is in_flight, reconciliation_required, or awaiting_retry.
type ProviderWorkState struct {
	Kind        string `json:"kind"`
	AttemptID   string `json:"attempt_id,omitempty"`
	NotBeforeMS *int64 `json:"not_before_ms,omitempty"`
}

// ActionOutcome represents the outcome of dispatching an action.
type ActionOutcome struct {
	Pending *ProviderWorkPending

	GroupID          string
	GroupSize        uint64
	NotifyAt         string
	Fingerprint      string
	PreviousState    string
	NewState         string
	Notify           bool
	ApprovalID       string
	ExpiresAt        string
	ApproveURL       string
	RejectURL        string
	NotificationSent bool
	ChainID          string
	ChainName        string
	TotalSteps       uint64
	FirstStep        string
	Provider         string
	FallbackChain    []string
	RecurringID      string
	CronExpr         string
	NextExecutionAt  *string
	SilenceID        string
	Interval         string
	Reason           string

	Type             OutcomeType
	Response         *ProviderResponse // For Executed, Rerouted
	Rule             string            // For Suppressed
	OriginalProvider string            // For Rerouted
	NewProvider      string            // For Rerouted
	RetryAfter       time.Duration     // For Throttled
	Error            *ActionError      // For Failed
	Verdict          string            // For DryRun
	MatchedRule      *string           // For DryRun
	WouldBeProvider  string            // For DryRun
	ActionID         string            // For Scheduled
	ScheduledFor     string            // For Scheduled
	Tenant           string            // For QuotaExceeded
	Limit            int64             // For QuotaExceeded
	Used             int64             // For QuotaExceeded
	OverageBehavior  string            // For QuotaExceeded
}

// OutcomeType represents the type of action outcome.
type OutcomeType string

const (
	OutcomeProviderPending  OutcomeType = "provider_pending"
	OutcomeGrouped          OutcomeType = "grouped"
	OutcomeStateChanged     OutcomeType = "state_changed"
	OutcomePendingApproval  OutcomeType = "pending_approval"
	OutcomeChainStarted     OutcomeType = "chain_started"
	OutcomeCircuitOpen      OutcomeType = "circuit_open"
	OutcomeRecurringCreated OutcomeType = "recurring_created"
	OutcomeSilenced         OutcomeType = "silenced"
	OutcomeMuted            OutcomeType = "muted"
	OutcomeExecuted         OutcomeType = "executed"
	OutcomeDeduplicated     OutcomeType = "deduplicated"
	OutcomeSuppressed       OutcomeType = "suppressed"
	OutcomeRerouted         OutcomeType = "rerouted"
	OutcomeThrottled        OutcomeType = "throttled"
	OutcomeFailed           OutcomeType = "failed"
	OutcomeDryRun           OutcomeType = "dry_run"
	OutcomeScheduled        OutcomeType = "scheduled"
	OutcomeQuotaExceeded    OutcomeType = "quota_exceeded"
)

// ActionError represents error details when an action fails.
type ActionError struct {
	Code      string `json:"code"`
	Message   string `json:"message"`
	Retryable bool   `json:"retryable"`
	Attempts  int    `json:"attempts"`
}

// UnmarshalJSON implements custom JSON unmarshaling for ActionOutcome.
func (o *ActionOutcome) UnmarshalJSON(data []byte) error {
	// A decoder may reuse its destination across poll responses. Do not retain
	// a prior receipt or completed result when the outcome changes.
	*o = ActionOutcome{}
	var raw map[string]json.RawMessage
	if err := json.Unmarshal(data, &raw); err != nil {
		// Try as string (for "Deduplicated")
		var str string
		if err := json.Unmarshal(data, &str); err == nil && str == "Deduplicated" {
			o.Type = OutcomeDeduplicated
			return nil
		}
		return err
	}

	if pending, ok := raw["ProviderPending"]; ok {
		var work ProviderWorkPending
		if err := json.Unmarshal(pending, &work); err != nil {
			return err
		}
		o.Type = OutcomeProviderPending
		o.Pending = &work
		return nil
	}

	if _, ok := raw["Executed"]; ok {
		o.Type = OutcomeExecuted
		var resp ProviderResponse
		if err := json.Unmarshal(raw["Executed"], &resp); err != nil {
			return err
		}
		o.Response = &resp
		return nil
	}

	if _, ok := raw["Deduplicated"]; ok {
		o.Type = OutcomeDeduplicated
		return nil
	}

	if suppressed, ok := raw["Suppressed"]; ok {
		o.Type = OutcomeSuppressed
		var s struct {
			Rule string `json:"rule"`
		}
		if err := json.Unmarshal(suppressed, &s); err != nil {
			return err
		}
		o.Rule = s.Rule
		return nil
	}

	if rerouted, ok := raw["Rerouted"]; ok {
		o.Type = OutcomeRerouted
		var r struct {
			OriginalProvider string           `json:"original_provider"`
			NewProvider      string           `json:"new_provider"`
			Response         ProviderResponse `json:"response"`
		}
		if err := json.Unmarshal(rerouted, &r); err != nil {
			return err
		}
		o.OriginalProvider = r.OriginalProvider
		o.NewProvider = r.NewProvider
		o.Response = &r.Response
		return nil
	}

	if throttled, ok := raw["Throttled"]; ok {
		o.Type = OutcomeThrottled
		var t struct {
			RetryAfter struct {
				Secs  int64 `json:"secs"`
				Nanos int64 `json:"nanos"`
			} `json:"retry_after"`
		}
		if err := json.Unmarshal(throttled, &t); err != nil {
			return err
		}
		o.RetryAfter = time.Duration(t.RetryAfter.Secs)*time.Second +
			time.Duration(t.RetryAfter.Nanos)*time.Nanosecond
		return nil
	}

	if failed, ok := raw["Failed"]; ok {
		o.Type = OutcomeFailed
		var e ActionError
		if err := json.Unmarshal(failed, &e); err != nil {
			return err
		}
		o.Error = &e
		return nil
	}

	if dryRun, ok := raw["DryRun"]; ok {
		o.Type = OutcomeDryRun
		var d struct {
			Verdict         string  `json:"verdict"`
			MatchedRule     *string `json:"matched_rule"`
			WouldBeProvider string  `json:"would_be_provider"`
		}
		if err := json.Unmarshal(dryRun, &d); err != nil {
			return err
		}
		o.Verdict = d.Verdict
		o.MatchedRule = d.MatchedRule
		o.WouldBeProvider = d.WouldBeProvider
		return nil
	}

	if scheduled, ok := raw["Scheduled"]; ok {
		o.Type = OutcomeScheduled
		var s struct {
			ActionID     string `json:"action_id"`
			ScheduledFor string `json:"scheduled_for"`
		}
		if err := json.Unmarshal(scheduled, &s); err != nil {
			return err
		}
		o.ActionID = s.ActionID
		o.ScheduledFor = s.ScheduledFor
		return nil
	}

	if quotaExceeded, ok := raw["QuotaExceeded"]; ok {
		o.Type = OutcomeQuotaExceeded
		var q struct {
			Tenant          string `json:"tenant"`
			Limit           int64  `json:"limit"`
			Used            int64  `json:"used"`
			OverageBehavior string `json:"overage_behavior"`
		}
		if err := json.Unmarshal(quotaExceeded, &q); err != nil {
			return err
		}
		o.Tenant = q.Tenant
		o.Limit = q.Limit
		o.Used = q.Used
		o.OverageBehavior = q.OverageBehavior
		return nil
	}

	if data, ok := raw["Grouped"]; ok {
		var value struct {
			GroupID   string `json:"group_id"`
			GroupSize uint64 `json:"group_size"`
			NotifyAt  string `json:"notify_at"`
		}
		if err := json.Unmarshal(data, &value); err != nil {
			return err
		}
		o.Type = OutcomeGrouped
		o.GroupID = value.GroupID
		o.GroupSize = value.GroupSize
		o.NotifyAt = value.NotifyAt
		return nil
	}
	if data, ok := raw["StateChanged"]; ok {
		var value struct {
			Fingerprint   string `json:"fingerprint"`
			PreviousState string `json:"previous_state"`
			NewState      string `json:"new_state"`
			Notify        bool   `json:"notify"`
		}
		if err := json.Unmarshal(data, &value); err != nil {
			return err
		}
		o.Type = OutcomeStateChanged
		o.Fingerprint = value.Fingerprint
		o.PreviousState = value.PreviousState
		o.NewState = value.NewState
		o.Notify = value.Notify
		return nil
	}
	if data, ok := raw["PendingApproval"]; ok {
		var value struct {
			ApprovalID       string `json:"approval_id"`
			ExpiresAt        string `json:"expires_at"`
			ApproveURL       string `json:"approve_url"`
			RejectURL        string `json:"reject_url"`
			NotificationSent bool   `json:"notification_sent"`
		}
		if err := json.Unmarshal(data, &value); err != nil {
			return err
		}
		o.Type = OutcomePendingApproval
		o.ApprovalID = value.ApprovalID
		o.ExpiresAt = value.ExpiresAt
		o.ApproveURL = value.ApproveURL
		o.RejectURL = value.RejectURL
		o.NotificationSent = value.NotificationSent
		return nil
	}
	if data, ok := raw["ChainStarted"]; ok {
		var value struct {
			ChainID    string `json:"chain_id"`
			ChainName  string `json:"chain_name"`
			TotalSteps uint64 `json:"total_steps"`
			FirstStep  string `json:"first_step"`
		}
		if err := json.Unmarshal(data, &value); err != nil {
			return err
		}
		o.Type = OutcomeChainStarted
		o.ChainID = value.ChainID
		o.ChainName = value.ChainName
		o.TotalSteps = value.TotalSteps
		o.FirstStep = value.FirstStep
		return nil
	}
	if data, ok := raw["CircuitOpen"]; ok {
		var value struct {
			Provider      string   `json:"provider"`
			FallbackChain []string `json:"fallback_chain"`
		}
		if err := json.Unmarshal(data, &value); err != nil {
			return err
		}
		o.Type = OutcomeCircuitOpen
		o.Provider = value.Provider
		o.FallbackChain = value.FallbackChain
		return nil
	}
	if data, ok := raw["RecurringCreated"]; ok {
		var value struct {
			RecurringID     string  `json:"recurring_id"`
			CronExpr        string  `json:"cron_expr"`
			NextExecutionAt *string `json:"next_execution_at"`
		}
		if err := json.Unmarshal(data, &value); err != nil {
			return err
		}
		o.Type = OutcomeRecurringCreated
		o.RecurringID = value.RecurringID
		o.CronExpr = value.CronExpr
		o.NextExecutionAt = value.NextExecutionAt
		return nil
	}
	if data, ok := raw["Silenced"]; ok {
		var value struct {
			SilenceID   string  `json:"silence_id"`
			MatchedRule *string `json:"matched_rule"`
		}
		if err := json.Unmarshal(data, &value); err != nil {
			return err
		}
		o.Type = OutcomeSilenced
		o.SilenceID = value.SilenceID
		o.MatchedRule = value.MatchedRule
		return nil
	}
	if data, ok := raw["Muted"]; ok {
		var value struct {
			Interval    string  `json:"interval"`
			Reason      string  `json:"reason"`
			MatchedRule *string `json:"matched_rule"`
		}
		if err := json.Unmarshal(data, &value); err != nil {
			return err
		}
		o.Type = OutcomeMuted
		o.Interval = value.Interval
		o.Reason = value.Reason
		o.MatchedRule = value.MatchedRule
		return nil
	}
	o.Type = OutcomeFailed
	o.Error = &ActionError{Code: "UNKNOWN", Message: "Unknown outcome"}
	return nil
}

// IsExecuted returns true if the outcome is Executed.
func (o *ActionOutcome) IsExecuted() bool { return o.Type == OutcomeExecuted }

// IsDeduplicated returns true if the outcome is Deduplicated.
func (o *ActionOutcome) IsDeduplicated() bool { return o.Type == OutcomeDeduplicated }

// IsSuppressed returns true if the outcome is Suppressed.
func (o *ActionOutcome) IsSuppressed() bool { return o.Type == OutcomeSuppressed }

// IsRerouted returns true if the outcome is Rerouted.
func (o *ActionOutcome) IsRerouted() bool { return o.Type == OutcomeRerouted }

// IsThrottled returns true if the outcome is Throttled.
func (o *ActionOutcome) IsThrottled() bool { return o.Type == OutcomeThrottled }

// IsFailed returns true if the outcome is Failed.
func (o *ActionOutcome) IsFailed() bool { return o.Type == OutcomeFailed }

// IsDryRun returns true if the outcome is DryRun.
func (o *ActionOutcome) IsDryRun() bool { return o.Type == OutcomeDryRun }

// IsScheduled returns true if the outcome is Scheduled.
func (o *ActionOutcome) IsScheduled() bool { return o.Type == OutcomeScheduled }

// IsQuotaExceeded returns true if the outcome is QuotaExceeded.
func (o *ActionOutcome) IsQuotaExceeded() bool { return o.Type == OutcomeQuotaExceeded }

// ErrorResponse represents an error response from the API.
type ErrorResponse struct {
	Code      string `json:"code"`
	Message   string `json:"message"`
	Retryable bool   `json:"retryable"`
}

// BatchResult represents a result from a batch dispatch operation.
type BatchResult struct {
	Success bool
	Outcome *ActionOutcome
	Error   *ErrorResponse
}

// UnmarshalJSON implements custom JSON unmarshaling for BatchResult.
func (r *BatchResult) UnmarshalJSON(data []byte) error {
	var unit string
	if json.Unmarshal(data, &unit) == nil && unit == "Deduplicated" {
		r.Success = true
		r.Outcome = &ActionOutcome{Type: OutcomeDeduplicated}
		r.Error = nil
		return nil
	}
	var raw map[string]json.RawMessage
	if err := json.Unmarshal(data, &raw); err != nil {
		return err
	}

	if errData, ok := raw["error"]; ok {
		r.Success = false
		var e ErrorResponse
		if err := json.Unmarshal(errData, &e); err != nil {
			return err
		}
		r.Error = &e
		return nil
	}

	r.Success = true
	var outcome ActionOutcome
	if err := json.Unmarshal(data, &outcome); err != nil {
		return err
	}
	r.Outcome = &outcome
	return nil
}

// RuleInfo contains information about a loaded rule.
type RuleInfo struct {
	Name        string  `json:"name"`
	Priority    int     `json:"priority"`
	Enabled     bool    `json:"enabled"`
	Description *string `json:"description,omitempty"`
}

// ReloadResult represents the result of reloading rules.
type ReloadResult struct {
	Loaded int      `json:"loaded"`
	Errors []string `json:"errors"`
}

// AuditQuery contains query parameters for audit search.
//
// Prefer Cursor over Offset for deep pagination — large offsets degrade
// linearly on every backend. Pass the NextCursor returned by a prior
// AuditPage back in here to fetch the next page in O(limit) time.
// Treat the cursor as opaque.
type AuditQuery struct {
	Provider   string
	ActionType string
	Outcome    string
	Limit      int
	Offset     int
	Cursor     string
}

// AuditRecord represents an audit record.
type AuditRecord struct {
	ID             string  `json:"id"`
	ActionID       string  `json:"action_id"`
	Namespace      string  `json:"namespace"`
	Tenant         string  `json:"tenant"`
	Provider       string  `json:"provider"`
	ActionType     string  `json:"action_type"`
	Verdict        string  `json:"verdict"`
	Outcome        string  `json:"outcome"`
	MatchedRule    *string `json:"matched_rule,omitempty"`
	DurationMs     int64   `json:"duration_ms"`
	DispatchedAt   string  `json:"dispatched_at"`
	RecordHash     *string `json:"record_hash,omitempty"`
	PreviousHash   *string `json:"previous_hash,omitempty"`
	SequenceNumber *uint64 `json:"sequence_number,omitempty"`
}

// AuditPage represents paginated audit results.
//
// Total is nil when the backend skipped the count (always the case
// when paginating with a cursor). NextCursor is empty when this page
// is the last; otherwise pass it into AuditQuery.Cursor to resume.
type AuditPage struct {
	Records    []AuditRecord `json:"records"`
	Total      *int64        `json:"total,omitempty"`
	Limit      int64         `json:"limit"`
	Offset     int64         `json:"offset"`
	NextCursor string        `json:"next_cursor,omitempty"`
}
