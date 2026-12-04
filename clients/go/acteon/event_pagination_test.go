package acteon

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"testing"
)

func TestEventEmptyPageContinues(t *testing.T) {
	raw, err := os.ReadFile("../../contract-fixtures/event-pagination.json")
	if err != nil {
		t.Fatal(err)
	}
	var fixture map[string]json.RawMessage
	if err := json.Unmarshal(raw, &fixture); err != nil {
		t.Fatal(err)
	}
	var firstFixture EventListResponse
	if err := json.Unmarshal(fixture["empty_page"], &firstFixture); err != nil {
		t.Fatal(err)
	}
	count := 0
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != "GET" || r.URL.Path != "/v1/events" || r.Header.Get("Authorization") != "Bearer test-key" {
			t.Error("request contract", r)
		}
		q := r.URL.Query()
		if q.Get("limit") != "7" || q.Get("status") != "open" {
			t.Error(q)
		}
		if count == 0 && len(q) != 2 {
			t.Error(q)
		}
		key := "empty_page"
		if count > 0 {
			key = "page"
			if q.Get("cursor") != *firstFixture.NextCursor || len(q) != 3 {
				t.Error(q)
			}
		}
		count++
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write(fixture[key])
	}))
	defer server.Close()
	client := NewClient(server.URL, WithAPIKey("test-key"))
	query := &EventQuery{Status: "open", Limit: 7}
	first, err := client.ListEvents(context.Background(), query)
	if err != nil {
		t.Fatal(err)
	}
	if len(first.Events) != 0 || first.Count != 0 || first.Examined != 3 || !first.IndexMigration || first.NextCursor == nil {
		t.Fatal(first)
	}
	query.Cursor = first.NextCursor
	last, err := client.ListEvents(context.Background(), query)
	if err != nil {
		t.Fatal(err)
	}
	if last.NextCursor != nil || last.IndexMigration || last.Examined != 1 || last.Count != 1 || last.Events[0].Fingerprint != "event:a" {
		t.Fatal(last)
	}

	if count != 2 {
		t.Fatal(count)
	}
}
