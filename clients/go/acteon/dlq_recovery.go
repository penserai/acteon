package acteon

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strconv"
)

// DlqRecord retains original failure identity independently of the action ID.
type DlqRecord struct {
	DlqEntry
	ID                 string  `json:"id"`
	Status             string  `json:"status"`
	FailedProvider     *string `json:"failed_provider"`
	ClaimOwner         *string `json:"claim_owner"`
	AttemptID          *string `json:"attempt_id"`
	ClaimExpiresAt     *uint64 `json:"claim_expires_at"`
	ReplayStartedAt    *uint64 `json:"replay_started_at"`
	CompletedAt        *uint64 `json:"completed_at"`
	ResolvedBy         *string `json:"resolved_by"`
	Resolution         *string `json:"resolution"`
	PayloadUnavailable bool    `json:"payload_unavailable"`
	ReceiptUnavailable bool    `json:"receipt_unavailable"`
	// Original server action in wire format, including ownership and signature.
	Action json.RawMessage `json:"action,omitempty"`
	// A recorded response does not imply provider success.
	ReplayOutcome json.RawMessage `json:"replay_outcome,omitempty"`
}
type DlqPageResponse struct {
	Entries    []DlqRecord `json:"entries"`
	NextCursor *string     `json:"next_cursor"`
	Examined   int         `json:"examined"`
}
type DlqClaimResponse struct {
	Entry      DlqRecord `json:"entry"`
	ClaimToken string    `json:"claim_token"`
	ExpiresAt  uint64    `json:"expires_at"`
}
type ListDlqParams struct {
	Cursor          string
	Limit           int
	IncludeResolved bool
}
type DlqClaimRequest struct {
	RequestID    string `json:"request_id"`
	LeaseSeconds uint32 `json:"lease_seconds,omitempty"`
}
type DlqAcknowledgeRequest struct {
	ClaimToken string `json:"claim_token"`
	Receipt    string `json:"receipt"`
}
type DlqDiscardRequest struct {
	ClaimToken string `json:"claim_token"`
	Reason     string `json:"reason"`
}
type DlqResolveRequest struct {
	AttemptID  string `json:"attempt_id"`
	Resolution string `json:"resolution"`
	Evidence   string `json:"evidence"`
}

func dlqEntryPath(id string) (string, error) {
	if id == "" || id == "." || id == ".." {
		return "", fmt.Errorf("invalid dead-letter ID")
	}
	return "/v1/dlq/entries/" + url.PathEscape(id), nil
}
func dlqResponse[T any](ctx context.Context, c *Client, method, path string, body any, permits []PermitReference) (*T, error) {
	opts, err := permitRequestOpts(permits)
	if err != nil {
		return nil, err
	}
	resp, err := c.doRequestExt(ctx, method, path, body, opts)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	data, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: string(data)}
	}
	var result T
	if err := json.Unmarshal(data, &result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// DlqEntries reads one bounded page. Follow NextCursor even when Entries is empty.
func (c *Client) DlqEntries(ctx context.Context, params *ListDlqParams) (*DlqPageResponse, error) {
	query := url.Values{}
	if params != nil {
		if params.Cursor != "" {
			query.Set("cursor", params.Cursor)
		}
		if params.Limit != 0 {
			query.Set("limit", strconv.Itoa(params.Limit))
		}
		query.Set("include_resolved", strconv.FormatBool(params.IncludeResolved))
	}
	return dlqResponse[DlqPageResponse](ctx, c, http.MethodGet, "/v1/dlq/entries?"+query.Encode(), nil, nil)
}
func (c *Client) DlqEntry(ctx context.Context, id string) (*DlqRecord, error) {
	path, err := dlqEntryPath(id)
	if err != nil {
		return nil, err
	}
	return dlqResponse[DlqRecord](ctx, c, http.MethodGet, path, nil, nil)
}

// DlqClaim recovers a lost response when the same RequestID is reused before expiry.
func (c *Client) DlqClaim(ctx context.Context, id string, request *DlqClaimRequest) (*DlqClaimResponse, error) {
	path, err := dlqEntryPath(id)
	if err != nil {
		return nil, err
	}
	return dlqResponse[DlqClaimResponse](ctx, c, http.MethodPost, path+"/claim", request, nil)
}

// DlqReplay uses current admission. Inspect and reconcile uncertain attempts.
func (c *Client) DlqReplay(ctx context.Context, id, claimToken string, permits []PermitReference) (*DlqRecord, error) {
	path, err := dlqEntryPath(id)
	if err != nil {
		return nil, err
	}
	return dlqResponse[DlqRecord](ctx, c, http.MethodPost, path+"/replay", map[string]string{"claim_token": claimToken}, permits)
}
func (c *Client) DlqAcknowledge(ctx context.Context, id string, request *DlqAcknowledgeRequest) (*DlqRecord, error) {
	path, err := dlqEntryPath(id)
	if err != nil {
		return nil, err
	}
	return dlqResponse[DlqRecord](ctx, c, http.MethodPost, path+"/acknowledge", request, nil)
}
func (c *Client) DlqDiscard(ctx context.Context, id string, request *DlqDiscardRequest) (*DlqRecord, error) {
	path, err := dlqEntryPath(id)
	if err != nil {
		return nil, err
	}
	return dlqResponse[DlqRecord](ctx, c, http.MethodPost, path+"/discard", request, nil)
}

// DlqResolve records independent reconciliation evidence and never dispatches.
func (c *Client) DlqResolve(ctx context.Context, id string, request *DlqResolveRequest) (*DlqRecord, error) {
	path, err := dlqEntryPath(id)
	if err != nil {
		return nil, err
	}
	return dlqResponse[DlqRecord](ctx, c, http.MethodPost, path+"/resolve", request, nil)
}
