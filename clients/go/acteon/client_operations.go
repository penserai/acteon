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

// =============================================================================
// Events (State Machine Lifecycle)
// =============================================================================

// ListEvents lists events filtered by optional status within the credential context.
func (c *Client) ListEvents(ctx context.Context, query *EventQuery) (*EventListResponse, error) {
	path := "/v1/events"
	if query != nil {
		params := url.Values{}
		if query.Cursor != nil {
			params.Set("cursor", *query.Cursor)
		}

		if query.Status != "" {
			params.Set("status", query.Status)
		}
		if query.Limit > 0 {
			params.Set("limit", strconv.Itoa(query.Limit))
		}
		path += "?" + params.Encode()
	}

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to list events"}
	}

	var result EventListResponse
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// GetEvent gets the current state of an event by fingerprint.
func (c *Client) GetEvent(ctx context.Context, fingerprint string) (*EventState, error) {
	params := url.Values{}

	path := fmt.Sprintf("/v1/events/%s?%s", fingerprint, params.Encode())

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNotFound {
		return nil, nil
	}

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get event"}
	}

	var event EventState
	if err := json.NewDecoder(resp.Body).Decode(&event); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &event, nil
}

// TransitionEvent transitions an event to a new state.
func (c *Client) TransitionEvent(ctx context.Context, fingerprint, toState string) (*TransitionResponse, error) {
	body := map[string]string{
		"to": toState,
	}
	resp, err := c.doRequest(ctx, http.MethodPut, fmt.Sprintf("/v1/events/%s/transition", fingerprint), body)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	respBody, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var result TransitionResponse
		if err := json.Unmarshal(respBody, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Event not found: %s", fingerprint)}
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(respBody, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to transition event"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// =============================================================================
// Groups (Event Batching)
// =============================================================================

// ListGroups lists all active event groups.
func (c *Client) ListGroups(ctx context.Context) (*GroupListResponse, error) {
	resp, err := c.doRequest(ctx, http.MethodGet, "/v1/groups", nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to list groups"}
	}

	var result GroupListResponse
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// GetGroup gets details of a specific group.
func (c *Client) GetGroup(ctx context.Context, groupKey string) (*GroupDetail, error) {
	resp, err := c.doRequest(ctx, http.MethodGet, fmt.Sprintf("/v1/groups/%s", groupKey), nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNotFound {
		return nil, nil
	}

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get group"}
	}

	var detail GroupDetail
	if err := json.NewDecoder(resp.Body).Decode(&detail); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &detail, nil
}

// =============================================================================
// Approvals (Human-in-the-Loop)
// =============================================================================

// Approve approves a pending action by ID in the authenticated credential context.
// Requires an authenticated operator or admin credential.
// Pass an empty string for kid to omit the key ID parameter.
func (c *Client) Approve(ctx context.Context, id string) (*ApprovalActionResponse, error) {
	path := fmt.Sprintf("/v1/approvals/%s/approve", url.PathEscape(id))

	resp, err := c.doRequest(ctx, http.MethodPost, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var result ApprovalActionResponse
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Approval not found or expired"}
	}
	if resp.StatusCode == http.StatusGone {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Approval already decided"}
	}

	return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to approve"}
}

// Reject rejects a pending action by ID in the authenticated credential context.
// Requires an authenticated operator or admin credential.
// Pass an empty string for kid to omit the key ID parameter.
func (c *Client) Reject(ctx context.Context, id string) (*ApprovalActionResponse, error) {
	path := fmt.Sprintf("/v1/approvals/%s/reject", url.PathEscape(id))

	resp, err := c.doRequest(ctx, http.MethodPost, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var result ApprovalActionResponse
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Approval not found or expired"}
	}
	if resp.StatusCode == http.StatusGone {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Approval already decided"}
	}

	return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to reject"}
}

// GetApproval gets the status of an approval by ID in the authenticated credential context.
// Returns nil if not found or expired.
// Pass an empty string for kid to omit the key ID parameter.
func (c *Client) GetApproval(ctx context.Context, id string) (*ApprovalStatus, error) {
	path := fmt.Sprintf("/v1/approvals/%s", url.PathEscape(id))

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNotFound {
		return nil, nil
	}

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get approval"}
	}

	var status ApprovalStatus
	if err := json.NewDecoder(resp.Body).Decode(&status); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &status, nil
}

// ListApprovals lists pending approvals within the credential context.
// Requires authentication.
func (c *Client) ListApprovals(ctx context.Context) (*ApprovalListResponse, error) {
	params := url.Values{}

	path := "/v1/approvals?" + params.Encode()

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to list approvals"}
	}

	var result ApprovalListResponse
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// FlushGroup forces a group to flush, triggering immediate notification.
func (c *Client) FlushGroup(ctx context.Context, groupKey string) (*FlushGroupResponse, error) {
	resp, err := c.doRequest(ctx, http.MethodDelete, fmt.Sprintf("/v1/groups/%s", groupKey), nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	respBody, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var result FlushGroupResponse
		if err := json.Unmarshal(respBody, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Group not found: %s", groupKey)}
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(respBody, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to flush group"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// =============================================================================
// Recurring Actions
// =============================================================================

// CreateRecurring creates a recurring action.
func (c *Client) CreateRecurring(ctx context.Context, recurring *CreateRecurringAction) (*CreateRecurringResponse, error) {
	resp, err := c.doRequest(ctx, http.MethodPost, "/v1/recurring", recurring)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusCreated {
		var result CreateRecurringResponse
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(body, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to create recurring action"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// ListRecurring lists recurring actions with optional filters.
func (c *Client) ListRecurring(ctx context.Context, filter *RecurringFilter) (*ListRecurringResponse, error) {
	path := "/v1/recurring"
	if filter != nil {
		params := url.Values{}

		if filter.Status != "" {
			params.Set("status", filter.Status)
		}
		if filter.Limit > 0 {
			params.Set("limit", strconv.Itoa(filter.Limit))
		}
		if filter.Offset > 0 {
			params.Set("offset", strconv.Itoa(filter.Offset))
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
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to list recurring actions"}
	}

	var result ListRecurringResponse
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// GetRecurring gets details of a specific recurring action.
func (c *Client) GetRecurring(ctx context.Context, recurringID string) (*RecurringDetail, error) {
	params := url.Values{}

	path := fmt.Sprintf("/v1/recurring/%s?%s", recurringID, params.Encode())

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNotFound {
		return nil, nil
	}

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get recurring action"}
	}

	var detail RecurringDetail
	if err := json.NewDecoder(resp.Body).Decode(&detail); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &detail, nil
}

// UpdateRecurring updates a recurring action.
func (c *Client) UpdateRecurring(ctx context.Context, recurringID string, update *UpdateRecurringAction) (*RecurringDetail, error) {
	resp, err := c.doRequest(ctx, http.MethodPut, fmt.Sprintf("/v1/recurring/%s", recurringID), update)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var detail RecurringDetail
		if err := json.Unmarshal(body, &detail); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &detail, nil
	}

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Recurring action not found: %s", recurringID)}
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(body, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to update recurring action"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// DeleteRecurring deletes a recurring action.
func (c *Client) DeleteRecurring(ctx context.Context, recurringID string) error {
	params := url.Values{}

	path := fmt.Sprintf("/v1/recurring/%s?%s", recurringID, params.Encode())

	resp, err := c.doRequest(ctx, http.MethodDelete, path, nil)
	if err != nil {
		return err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNoContent {
		return nil
	}
	if resp.StatusCode == http.StatusNotFound {
		return &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Recurring action not found: %s", recurringID)}
	}
	return &HTTPError{Status: resp.StatusCode, Message: "Failed to delete recurring action"}
}

// PauseRecurring pauses a recurring action.
func (c *Client) PauseRecurring(ctx context.Context, recurringID string) (*RecurringDetail, error) {
	body := &RecurringLifecycleRequest{}
	resp, err := c.doRequest(ctx, http.MethodPost, fmt.Sprintf("/v1/recurring/%s/pause", recurringID), body)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	respBody, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var detail RecurringDetail
		if err := json.Unmarshal(respBody, &detail); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &detail, nil
	}

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Recurring action not found: %s", recurringID)}
	}
	if resp.StatusCode == http.StatusConflict {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Recurring action is already paused"}
	}
	return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to pause recurring action"}
}

// ResumeRecurring resumes a paused recurring action.
func (c *Client) ResumeRecurring(ctx context.Context, recurringID string) (*RecurringDetail, error) {
	body := &RecurringLifecycleRequest{}
	resp, err := c.doRequest(ctx, http.MethodPost, fmt.Sprintf("/v1/recurring/%s/resume", recurringID), body)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	respBody, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var detail RecurringDetail
		if err := json.Unmarshal(respBody, &detail); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &detail, nil
	}

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Recurring action not found: %s", recurringID)}
	}
	if resp.StatusCode == http.StatusConflict {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Recurring action is already active"}
	}
	return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to resume recurring action"}
}
