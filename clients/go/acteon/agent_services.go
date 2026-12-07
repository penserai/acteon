package acteon

import (
	"fmt"
	"net/url"
	"regexp"
	"time"
)

const AgentSourceContextHeader = "x-acteon-agent-source-context"
const AgentExecutionContextHeader = "x-acteon-execution-context"

var agentSourcePattern = regexp.MustCompile(`^[A-Za-z0-9_-]+$`)
var agentAttemptPattern = regexp.MustCompile(`^[0-9a-f]{8}-[0-9a-f]{4}-5[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$`)
var agentProofPattern = regexp.MustCompile(`^[0-9a-f]{64}$`)
var agentPeerTokenPattern = regexp.MustCompile(`^[A-Za-z0-9._-]{1,120}$`)

// AgentServiceReceipt belongs in host state, separately from model data.
// TaskID is the original accepted identity, independent of mutable Task data.
type AgentServiceReceipt struct {
	Namespace     string         `json:"namespace"`
	Tenant        string         `json:"tenant"`
	Agent         string         `json:"agent"`
	TaskID        string         `json:"task_id"`
	SourceContext string         `json:"source_context"`
	Task          map[string]any `json:"task"`
}

// AgentServiceListOptions are official A2A filters for one exact agent.
type AgentServiceListOptions struct {
	Source               *AgentServiceReceipt
	ContextID            string
	Status               string
	PageSize             int
	PageToken            string
	HistoryLength        *int
	StatusTimestampAfter *time.Time
	IncludeArtifacts     bool
}

// AgentServiceTaskPage is a schema-validated official A2A ListTasks result.
type AgentServiceTaskPage struct {
	Tasks         []map[string]any
	NextPageToken string
	PageSize      int
	TotalSize     int
}

type AgentServicePushAuthentication struct {
	Scheme         string
	Credentials    *string
	CredentialsRef *SecretRef
}

type SecretRef struct {
	Provider string `json:"provider"`
	Key      string `json:"key"`
	Version  string `json:"version,omitempty"`
}

type AgentServicePushConfigInput struct {
	ID             string
	URL            string
	Token          *string
	TokenRef       *SecretRef
	Authentication *AgentServicePushAuthentication
}

type AgentServicePushConfig struct {
	ID             string
	TaskID         string
	URL            string
	Token          *string
	TokenRef       *SecretRef
	Authentication *AgentServicePushAuthentication
}

type AgentServicePushConfigListOptions struct {
	PageSize  int
	PageToken string
	Source    *AgentServiceReceipt
}

type AgentServicePushConfigPage struct {
	Configs       []AgentServicePushConfig
	NextPageToken string
}

// AgentServiceA2AFrame is one official StreamResponse. SourceContext is
// host-owned admission provenance and never comes from Result.
type AgentServiceA2AFrame struct {
	Result        map[string]any
	SourceContext string
	Err           error
}

func agentSource(value string) error {
	if len(value) == 0 || len(value) > 8192 || !agentSourcePattern.MatchString(value) {
		return fmt.Errorf("agent service source context missing or malformed")
	}
	return nil
}
func agentSegment(value string) (string, error) {
	if value == "" || value == "." || value == ".." {
		return "", fmt.Errorf("invalid agent service path segment")
	}
	return url.PathEscape(value), nil
}
func agentServiceBase(agent string) (string, error) {
	base, err := agentServiceRPCBase(agent)
	if err != nil {
		return "", err
	}
	return base + "/v1", nil
}
func agentServiceRPCBase(agent string) (string, error) {
	a, err := agentSegment(agent)
	if err != nil {
		return "", err
	}
	return "/a2a/agents/" + a, nil
}

type AgentServiceParent struct {
	ExecutionContext string
	Permits          []PermitReference
}

// AgentPeerSendStatus is the durable outcome of one peer submission.
type AgentPeerSendStatus struct {
	State string         `json:"state"`
	Task  map[string]any `json:"task,omitempty"`
	Code  string         `json:"code,omitempty"`
}

// AgentPeerSendReceipt keeps ambiguity distinct from known rejection.
type AgentPeerSendReceipt struct {
	SubmissionID string              `json:"submission_id"`
	Status       AgentPeerSendStatus `json:"status"`
}

// AgentPeerCancelStatus preserves definitive refusal, a future-start fence,
// ambiguity, and observed finality.
type AgentPeerCancelStatus struct {
	State string         `json:"state"`
	Task  map[string]any `json:"task,omitempty"`
	Code  string         `json:"code,omitempty"`
}

// AgentPeerCancelReceipt identifies the one durable cancellation intent.
type AgentPeerCancelReceipt struct {
	SubmissionID   string                `json:"submission_id"`
	CancellationID string                `json:"cancellation_id"`
	Status         AgentPeerCancelStatus `json:"status"`
}

// AgentPeerContinuationStatus preserves delivery ambiguity and the accepted
// task cursor used to bind any later response.
type AgentPeerContinuationStatus struct {
	State          string         `json:"state"`
	Task           map[string]any `json:"task,omitempty"`
	ProgressCursor string         `json:"progress_cursor,omitempty"`
	Code           string         `json:"code,omitempty"`
}

// AgentPeerContinuationReceipt identifies one durable response attempt.
type AgentPeerContinuationReceipt struct {
	SubmissionID   string                      `json:"submission_id"`
	ContinuationID string                      `json:"continuation_id"`
	Status         AgentPeerContinuationStatus `json:"status"`
}

// AgentPeerAuthorizationStatus preserves ambiguity without exposing credentials.
type AgentPeerAuthorizationStatus struct {
	State          string         `json:"state"`
	Task           map[string]any `json:"task,omitempty"`
	ProgressCursor string         `json:"progress_cursor,omitempty"`
	Code           string         `json:"code,omitempty"`
}

// AgentPeerAuthorizationReceipt identifies one durable remote challenge handoff.
type AgentPeerAuthorizationReceipt struct {
	SubmissionID    string                       `json:"submission_id"`
	AuthorizationID string                       `json:"authorization_id"`
	Status          AgentPeerAuthorizationStatus `json:"status"`
}

// AgentPeerSelectionOption is safe registry data. DescriptionUntrusted is
// untrusted text and the option itself grants no authority.
type AgentPeerSelectionOption struct {
	AgentID              string
	Skill                string
	DescriptionUntrusted *string
	CardVersion          string
	BindingDigest        string
	CheckedAtMS          int64
}
