package acteon

import (
	"context"
	"encoding/json"
)

// AppendTimelineEvent appends one timeline event without CDC envelope fields.
// Set event["eventId"] and event["occurredAt"] for idempotent retries.
func (c *Client) AppendTimelineEvent(ctx context.Context, event map[string]any) (json.RawMessage, error) {
	return c.PlatformRequest(ctx, OpTimelineAppend, nil, nil, map[string]any{"event": event})
}

// AppendTimelineEvents appends 1-500 timeline events without CDC envelope fields.
func (c *Client) AppendTimelineEvents(ctx context.Context, events []map[string]any) (json.RawMessage, error) {
	return c.PlatformRequest(ctx, OpTimelineAppendBatch, nil, nil, map[string]any{"events": events})
}

// IngestTimelineChange persists a CDC envelope. Preserve its changeId and revision on retry.
func (c *Client) IngestTimelineChange(ctx context.Context, change map[string]any) (json.RawMessage, error) {
	return c.PlatformRequest(ctx, OpTimelineIngest, nil, nil, map[string]any{"change": change})
}

// QueryTimeline searches the latest nonexpired event versions.
// Set query["filter"] to a predicate in the timeline CEL subset.
func (c *Client) QueryTimeline(ctx context.Context, query map[string]any) (json.RawMessage, error) {
	if query == nil {
		query = map[string]any{}
	}
	return c.PlatformRequest(ctx, OpTimelineQuery, nil, nil, map[string]any{"query": query})
}
func (c *Client) GetTimelineEvent(ctx context.Context, source, eventID string) (json.RawMessage, error) {
	return c.PlatformRequest(ctx, OpTimelineGet, map[string]string{"source": source, "eventId": eventID}, nil, nil)
}
