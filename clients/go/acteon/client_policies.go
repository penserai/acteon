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
// Quotas
// =============================================================================

// CreateQuota creates a quota policy.
func (c *Client) CreateQuota(ctx context.Context, req *CreateQuotaRequest) (*QuotaPolicy, error) {
	resp, err := c.doRequest(ctx, http.MethodPost, "/v1/quotas", req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusCreated {
		var result QuotaPolicy
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(body, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to create quota"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// ListQuotas returns the first bounded page in the credential scope.
// Continue with ListQuotasPage even when Quotas is empty. Pass "generic" as the provider
// filter to match only policies without a provider scope; pass a
// provider name (e.g. "slack") to match only per-provider policies.
// principal filters to policies scoped to a given caller.
func (c *Client) ListQuotas(ctx context.Context, provider, principal *string) (*ListQuotasResponse, error) {
	return c.ListQuotasPage(ctx, QuotaQuery{Provider: provider, Principal: principal})
}

// ListQuotasPage returns one page; follow NextCursor even when Quotas is empty.
func (c *Client) ListQuotasPage(ctx context.Context, query QuotaQuery) (*ListQuotasResponse, error) {
	params := url.Values{}
	if query.Limit != nil {
		params.Set("limit", strconv.Itoa(*query.Limit))
	}
	if query.Offset != nil {
		params.Set("offset", strconv.Itoa(*query.Offset))
	}
	if query.Cursor != nil {
		params.Set("cursor", *query.Cursor)
	}
	provider, principal := query.Provider, query.Principal

	if provider != nil {
		params.Set("provider", *provider)
	}
	if principal != nil {
		params.Set("principal", *principal)
	}

	path := "/v1/quotas"
	if len(params) > 0 {
		path += "?" + params.Encode()
	}

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to list quotas"}
	}

	var result ListQuotasResponse
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// GetQuota gets a single quota policy by ID.
func (c *Client) GetQuota(ctx context.Context, quotaID string) (*QuotaPolicy, error) {
	path := fmt.Sprintf("/v1/quotas/%s", quotaID)

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNotFound {
		return nil, nil
	}

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get quota"}
	}

	var result QuotaPolicy
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// UpdateQuota updates a quota policy.
func (c *Client) UpdateQuota(ctx context.Context, quotaID string, update *UpdateQuotaRequest) (*QuotaPolicy, error) {
	resp, err := c.doRequest(ctx, http.MethodPut, fmt.Sprintf("/v1/quotas/%s", quotaID), update)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var result QuotaPolicy
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Quota not found: %s", quotaID)}
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(body, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to update quota"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// DeleteQuota deletes a quota policy.
func (c *Client) DeleteQuota(ctx context.Context, quotaID string) error {
	params := url.Values{}

	path := fmt.Sprintf("/v1/quotas/%s?%s", quotaID, params.Encode())

	resp, err := c.doRequest(ctx, http.MethodDelete, path, nil)
	if err != nil {
		return err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNoContent {
		return nil
	}
	if resp.StatusCode == http.StatusNotFound {
		return &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Quota not found: %s", quotaID)}
	}
	return &HTTPError{Status: resp.StatusCode, Message: "Failed to delete quota"}
}

// GetQuotaUsage gets current usage statistics for a quota policy.
func (c *Client) GetQuotaUsage(ctx context.Context, quotaID string) (*QuotaUsage, error) {
	path := fmt.Sprintf("/v1/quotas/%s/usage", quotaID)

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Quota not found: %s", quotaID)}
	}

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get quota usage"}
	}

	var result QuotaUsage
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// =============================================================================
// Silences
// =============================================================================

// CreateSilence creates a silence. Supply either EndsAt or
// DurationSeconds on the request.
func (c *Client) CreateSilence(ctx context.Context, req *CreateSilenceRequest) (*Silence, error) {
	resp, err := c.doRequest(ctx, http.MethodPost, "/v1/silences", req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusCreated {
		var result Silence
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(body, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to create silence"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// ListSilences lists silences, optionally filtered by namespace and
// tenant. Pass includeExpired=true to include silences whose end
// time is in the past.
func (c *Client) ListSilences(ctx context.Context, includeExpired bool) (*ListSilencesResponse, error) {
	params := url.Values{}

	if includeExpired {
		params.Set("include_expired", "true")
	}

	path := "/v1/silences"
	if len(params) > 0 {
		path += "?" + params.Encode()
	}

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to list silences"}
	}

	var result ListSilencesResponse
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// GetSilence fetches a single silence by ID. Returns (nil, nil) if
// the silence does not exist (404).
func (c *Client) GetSilence(ctx context.Context, silenceID string) (*Silence, error) {
	path := fmt.Sprintf("/v1/silences/%s", silenceID)

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNotFound {
		return nil, nil
	}

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get silence"}
	}

	var result Silence
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// UpdateSilence extends a silence or edits its comment. Matchers
// are immutable — to change them, expire the silence and create a
// new one.
func (c *Client) UpdateSilence(ctx context.Context, silenceID string, update *UpdateSilenceRequest) (*Silence, error) {
	resp, err := c.doRequest(ctx, http.MethodPut, fmt.Sprintf("/v1/silences/%s", silenceID), update)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var result Silence
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Silence not found: %s", silenceID)}
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(body, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to update silence"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// DeleteSilence expires a silence immediately (soft-expire). The
// record remains queryable for audit-trail purposes.
func (c *Client) DeleteSilence(ctx context.Context, silenceID string) error {
	path := fmt.Sprintf("/v1/silences/%s", silenceID)

	resp, err := c.doRequest(ctx, http.MethodDelete, path, nil)
	if err != nil {
		return err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNoContent {
		return nil
	}
	if resp.StatusCode == http.StatusNotFound {
		return &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Silence not found: %s", silenceID)}
	}
	return &HTTPError{Status: resp.StatusCode, Message: "Failed to delete silence"}
}

// =============================================================================
// Time Intervals
// =============================================================================

// CreateTimeInterval creates a tenant-scoped time interval that rules
// can reference via mute_time_intervals / active_time_intervals.
func (c *Client) CreateTimeInterval(ctx context.Context, req *CreateTimeIntervalRequest) (*TimeInterval, error) {
	resp, err := c.doRequest(ctx, http.MethodPost, "/v1/time-intervals", req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusCreated {
		var result TimeInterval
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(body, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to create time interval"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// ListTimeIntervals lists time intervals filtered by namespace/tenant.
func (c *Client) ListTimeIntervals(ctx context.Context) (*ListTimeIntervalsResponse, error) {
	params := url.Values{}

	path := "/v1/time-intervals"
	if len(params) > 0 {
		path += "?" + params.Encode()
	}

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to list time intervals"}
	}

	var result ListTimeIntervalsResponse
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// GetTimeInterval fetches a single time interval. Returns (nil, nil) on 404.
func (c *Client) GetTimeInterval(ctx context.Context, name string) (*TimeInterval, error) {
	path := fmt.Sprintf("/v1/time-intervals/%s", name)
	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNotFound {
		return nil, nil
	}
	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get time interval"}
	}

	var result TimeInterval
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// UpdateTimeInterval updates a time interval's ranges, location, or
// description. The name + (namespace, tenant) tuple is immutable.
func (c *Client) UpdateTimeInterval(ctx context.Context, name string, update *UpdateTimeIntervalRequest) (*TimeInterval, error) {
	path := fmt.Sprintf("/v1/time-intervals/%s", name)
	resp, err := c.doRequest(ctx, http.MethodPut, path, update)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var result TimeInterval
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}
	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Time interval not found: %s", name)}
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(body, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to update time interval"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// DeleteTimeInterval deletes a time interval.
func (c *Client) DeleteTimeInterval(ctx context.Context, name string) error {
	path := fmt.Sprintf("/v1/time-intervals/%s", name)
	resp, err := c.doRequest(ctx, http.MethodDelete, path, nil)
	if err != nil {
		return err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNoContent {
		return nil
	}
	if resp.StatusCode == http.StatusNotFound {
		return &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Time interval not found: %s", name)}
	}
	return &HTTPError{Status: resp.StatusCode, Message: "Failed to delete time interval"}
}

// =============================================================================
// Retention Policies
// =============================================================================

// CreateRetention creates a retention policy.
func (c *Client) CreateRetention(ctx context.Context, req *CreateRetentionRequest) (*RetentionPolicy, error) {
	resp, err := c.doRequest(ctx, http.MethodPost, "/v1/retention", req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusCreated {
		var result RetentionPolicy
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(body, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to create retention policy"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// ListRetention returns the first bounded page. Continue with ListRetentionPage.
func (c *Client) ListRetention(ctx context.Context, limit, offset *int) (*ListRetentionResponse, error) {
	return c.ListRetentionPage(ctx, limit, offset, nil)
}

// ListRetentionPage fetches one bounded page. Follow NextCursor even if Policies is empty; keep limit and offset unchanged.
func (c *Client) ListRetentionPage(ctx context.Context, limit, offset *int, cursor *string) (*ListRetentionResponse, error) {
	params := url.Values{}
	if cursor != nil {
		params.Set("cursor", *cursor)
	}

	if limit != nil {
		params.Set("limit", strconv.Itoa(*limit))
	}
	if offset != nil {
		params.Set("offset", strconv.Itoa(*offset))
	}

	path := "/v1/retention"
	if len(params) > 0 {
		path += "?" + params.Encode()
	}

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to list retention policies"}
	}

	var result ListRetentionResponse
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// GetRetention gets a single retention policy by ID.
func (c *Client) GetRetention(ctx context.Context, retentionID string) (*RetentionPolicy, error) {
	path := fmt.Sprintf("/v1/retention/%s", retentionID)

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNotFound {
		return nil, nil
	}

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get retention policy"}
	}

	var result RetentionPolicy
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// UpdateRetention updates a retention policy.
func (c *Client) UpdateRetention(ctx context.Context, retentionID string, update *UpdateRetentionRequest) (*RetentionPolicy, error) {
	resp, err := c.doRequest(ctx, http.MethodPut, fmt.Sprintf("/v1/retention/%s", retentionID), update)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var result RetentionPolicy
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Retention policy not found: %s", retentionID)}
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(body, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to update retention policy"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// DeleteRetention deletes a retention policy.
func (c *Client) DeleteRetention(ctx context.Context, retentionID string) error {
	path := fmt.Sprintf("/v1/retention/%s", retentionID)

	resp, err := c.doRequest(ctx, http.MethodDelete, path, nil)
	if err != nil {
		return err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNoContent {
		return nil
	}
	if resp.StatusCode == http.StatusNotFound {
		return &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Retention policy not found: %s", retentionID)}
	}
	return &HTTPError{Status: resp.StatusCode, Message: "Failed to delete retention policy"}
}

// =============================================================================
// Payload Templates
// =============================================================================

// CreateTemplate creates a payload template.
func (c *Client) CreateTemplate(ctx context.Context, req *CreateTemplateRequest) (*TemplateInfo, error) {
	resp, err := c.doRequest(ctx, http.MethodPost, "/v1/templates", req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusCreated {
		var result TemplateInfo
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(body, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to create template"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// ListTemplates lists payload templates with optional namespace and tenant filters.
func (c *Client) ListTemplates(ctx context.Context) (*ListTemplatesResponse, error) {
	return c.ListTemplatesPage(ctx, TemplateQuery{})
}

// ListTemplatesPage fetches one page; continue even after empty pages.
func (c *Client) ListTemplatesPage(ctx context.Context, query TemplateQuery) (*ListTemplatesResponse, error) {
	params := url.Values{}
	if query.Limit != nil {
		params.Set("limit", strconv.Itoa(*query.Limit))
	}
	if query.Offset != nil {
		params.Set("offset", strconv.Itoa(*query.Offset))
	}
	if query.Cursor != nil {
		params.Set("cursor", *query.Cursor)
	}

	path := "/v1/templates"
	if len(params) > 0 {
		path += "?" + params.Encode()
	}

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to list templates"}
	}

	var result ListTemplatesResponse
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// GetTemplate gets a single template by ID.
func (c *Client) GetTemplate(ctx context.Context, templateID string) (*TemplateInfo, error) {
	path := fmt.Sprintf("/v1/templates/%s", templateID)

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNotFound {
		return nil, nil
	}

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get template"}
	}

	var result TemplateInfo
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// UpdateTemplate updates a payload template.
func (c *Client) UpdateTemplate(ctx context.Context, templateID string, update *UpdateTemplateRequest) (*TemplateInfo, error) {
	resp, err := c.doRequest(ctx, http.MethodPut, fmt.Sprintf("/v1/templates/%s", templateID), update)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var result TemplateInfo
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Template not found: %s", templateID)}
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(body, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to update template"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// DeleteTemplate deletes a payload template.
func (c *Client) DeleteTemplate(ctx context.Context, templateID string) error {
	path := fmt.Sprintf("/v1/templates/%s", templateID)

	resp, err := c.doRequest(ctx, http.MethodDelete, path, nil)
	if err != nil {
		return err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNoContent {
		return nil
	}
	if resp.StatusCode == http.StatusNotFound {
		return &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Template not found: %s", templateID)}
	}
	return &HTTPError{Status: resp.StatusCode, Message: "Failed to delete template"}
}

// CreateProfile creates a template profile.
func (c *Client) CreateProfile(ctx context.Context, req *CreateProfileRequest) (*TemplateProfileInfo, error) {
	resp, err := c.doRequest(ctx, http.MethodPost, "/v1/templates/profiles", req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusCreated {
		var result TemplateProfileInfo
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(body, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to create profile"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// ListProfiles lists template profiles with optional namespace and tenant filters.
func (c *Client) ListProfiles(ctx context.Context) (*ListProfilesResponse, error) {
	return c.ListProfilesPage(ctx, TemplateQuery{})
}

// ListProfilesPage fetches one page; continue even after empty pages.
func (c *Client) ListProfilesPage(ctx context.Context, query TemplateQuery) (*ListProfilesResponse, error) {
	params := url.Values{}
	if query.Limit != nil {
		params.Set("limit", strconv.Itoa(*query.Limit))
	}
	if query.Offset != nil {
		params.Set("offset", strconv.Itoa(*query.Offset))
	}
	if query.Cursor != nil {
		params.Set("cursor", *query.Cursor)
	}

	path := "/v1/templates/profiles"
	if len(params) > 0 {
		path += "?" + params.Encode()
	}

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to list profiles"}
	}

	var result ListProfilesResponse
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// GetProfile gets a single template profile by ID.
func (c *Client) GetProfile(ctx context.Context, profileID string) (*TemplateProfileInfo, error) {
	path := fmt.Sprintf("/v1/templates/profiles/%s", profileID)

	resp, err := c.doRequest(ctx, http.MethodGet, path, nil)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNotFound {
		return nil, nil
	}

	if resp.StatusCode != http.StatusOK {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to get profile"}
	}

	var result TemplateProfileInfo
	if err := json.NewDecoder(resp.Body).Decode(&result); err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}
	return &result, nil
}

// UpdateProfile updates a template profile.
func (c *Client) UpdateProfile(ctx context.Context, profileID string, update *UpdateProfileRequest) (*TemplateProfileInfo, error) {
	resp, err := c.doRequest(ctx, http.MethodPut, fmt.Sprintf("/v1/templates/profiles/%s", profileID), update)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var result TemplateProfileInfo
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	if resp.StatusCode == http.StatusNotFound {
		return nil, &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Profile not found: %s", profileID)}
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(body, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to update profile"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}

// DeleteProfile deletes a template profile.
func (c *Client) DeleteProfile(ctx context.Context, profileID string) error {
	path := fmt.Sprintf("/v1/templates/profiles/%s", profileID)

	resp, err := c.doRequest(ctx, http.MethodDelete, path, nil)
	if err != nil {
		return err
	}
	defer resp.Body.Close()

	if resp.StatusCode == http.StatusNoContent {
		return nil
	}
	if resp.StatusCode == http.StatusNotFound {
		return &HTTPError{Status: resp.StatusCode, Message: fmt.Sprintf("Profile not found: %s", profileID)}
	}
	return &HTTPError{Status: resp.StatusCode, Message: "Failed to delete profile"}
}

// RenderPreview renders a template profile with payload data.
func (c *Client) RenderPreview(ctx context.Context, req *RenderPreviewRequest) (*RenderPreviewResponse, error) {
	resp, err := c.doRequest(ctx, http.MethodPost, "/v1/templates/render", req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()

	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, &ConnectionError{Message: err.Error()}
	}

	if resp.StatusCode == http.StatusOK {
		var result RenderPreviewResponse
		if err := json.Unmarshal(body, &result); err != nil {
			return nil, &ConnectionError{Message: err.Error()}
		}
		return &result, nil
	}

	var errResp ErrorResponse
	if err := json.Unmarshal(body, &errResp); err != nil {
		return nil, &HTTPError{Status: resp.StatusCode, Message: "Failed to render preview"}
	}
	return nil, &APIError{Code: errResp.Code, Message: errResp.Message, Retryable: errResp.Retryable}
}
