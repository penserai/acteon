package acteon

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"testing"
)

func TestRetentionEmptyPageContinues(t *testing.T) {
	raw, err := os.ReadFile("../../contract-fixtures/retention-pagination.json")
	if err != nil {
		t.Fatal(err)
	}
	var fixture map[string]json.RawMessage
	if err := json.Unmarshal(raw, &fixture); err != nil {
		t.Fatal(err)
	}
	var firstFixture ListRetentionResponse
	if err := json.Unmarshal(fixture["empty_page"], &firstFixture); err != nil {
		t.Fatal(err)
	}
	count := 0
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != "GET" || r.URL.Path != "/v1/retention" || r.Header.Get("Authorization") != "Bearer test-key" {
			t.Error("request contract", r)
		}
		q := r.URL.Query()
		if q.Get("limit") != "7" || q.Get("offset") != "3" {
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
	limit, offset := 7, 3
	first, err := client.ListRetention(context.Background(), &limit, &offset)
	if err != nil {
		t.Fatal(err)
	}
	if len(first.Policies) != 0 || first.Count != 0 || first.Examined != 3 || !first.IndexMigration || first.NextCursor == nil {
		t.Fatal(first)
	}
	last, err := client.ListRetentionPage(context.Background(), &limit, &offset, first.NextCursor)
	if err != nil {
		t.Fatal(err)
	}
	if last.NextCursor != nil || last.IndexMigration || last.Examined != 1 || last.Count != 1 || last.Policies[0].ID != "retention-a" {
		t.Fatal(last)
	}
	if last.Policies[0].StateTTLSeconds != nil || last.Policies[0].EventTTLSeconds != nil || last.Policies[0].AuditTTLSeconds == nil || *last.Policies[0].AuditTTLSeconds != 120 {
		t.Fatal(last.Policies[0])
	}
	if count != 2 {
		t.Fatal(count)
	}
}
