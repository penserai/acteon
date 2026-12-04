package acteon

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"reflect"
	"testing"
)

func TestDlqRecoveryWireContract(t *testing.T) {
	data, err := os.ReadFile("../../contract-fixtures/dlq-recovery.json")
	if err != nil {
		t.Fatal(err)
	}
	var f map[string]json.RawMessage
	if err := json.Unmarshal(data, &f); err != nil {
		t.Fatal(err)
	}
	cases := [][4]string{
		{"GET", "", "", "empty_page"}, {"GET", "/a%2Fb", "", "record"},
		{"POST", "/a%2Fb/claim", "claim_request", "claim"}, {"POST", "/a%2Fb/replay", "token_request", "record"},
		{"POST", "/a%2Fb/acknowledge", "acknowledge_request", "record"}, {"POST", "/a%2Fb/discard", "discard_request", "record"},
		{"POST", "/a%2Fb/resolve", "resolve_request", "record"}, {"POST", "/a%2Fb/replay", "token_request", "conflict"},
	}
	count := 0
	equalJSON := func(a, b []byte) {
		t.Helper()
		var x, y any
		if err := json.Unmarshal(a, &x); err != nil {
			t.Error(err)
		}
		if err := json.Unmarshal(b, &y); err != nil {
			t.Error(err)
		}
		if !reflect.DeepEqual(x, y) {
			t.Errorf("wire mismatch: %s != %s", a, b)
		}
	}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if count >= len(cases) {
			t.Error("unexpected retry")
			w.WriteHeader(500)
			return
		}
		c := cases[count]
		count++
		if r.Method != c[0] || r.URL.EscapedPath() != "/v1/dlq/entries"+c[1] {
			t.Errorf("unexpected request: %s %s", r.Method, r.URL)
		}
		if r.Header.Get("Authorization") != "Bearer test-key" {
			t.Error("missing credentials")
		}
		if c[1] == "" && (r.URL.Query().Get("cursor") != "opaque:next/page" || r.URL.Query().Get("include_resolved") != "true" || r.URL.Query().Get("limit") != "7") {
			t.Error("query drift")
		}
		if c[2] != "" {
			var body json.RawMessage
			if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
				t.Error(err)
			}
			equalJSON(body, f[c[2]])
		}
		if c[2] == "token_request" {
			equalJSON([]byte(r.Header.Get("x-acteon-execution-permits")), f["permits"])
		}
		w.Header().Set("Content-Type", "application/json")
		if c[3] == "conflict" {
			w.WriteHeader(409)
			_, _ = w.Write([]byte(`{"error":"uncertain"}`))
			return
		}
		_, _ = w.Write(f[c[3]])
	}))
	defer server.Close()
	client := NewClient(server.URL, WithAPIKey("test-key"))
	ctx := context.Background()
	page, err := client.DlqEntries(ctx, &ListDlqParams{Cursor: "opaque:next/page", Limit: 7, IncludeResolved: true})
	if err != nil {
		t.Fatal(err)
	}
	if len(page.Entries) != 0 || page.NextCursor == nil || *page.NextCursor != "opaque:next/page" {
		t.Fatal("empty continuation lost")
	}
	record, err := client.DlqEntry(ctx, "a/b")
	if err != nil {
		t.Fatal(err)
	}
	var expected DlqRecord
	if err := json.Unmarshal(f["record"], &expected); err != nil {
		t.Fatal(err)
	}
	equalJSON(record.Action, expected.Action)
	equalJSON(record.ReplayOutcome, expected.ReplayOutcome)
	var claimRequest DlqClaimRequest
	_ = json.Unmarshal(f["claim_request"], &claimRequest)
	claim, err := client.DlqClaim(ctx, "a/b", &claimRequest)
	if err != nil {
		t.Fatal(err)
	}
	var permits []PermitReference
	_ = json.Unmarshal(f["permits"], &permits)
	if _, err := client.DlqReplay(ctx, "a/b", claim.ClaimToken, permits); err != nil {
		t.Fatal(err)
	}
	var ack DlqAcknowledgeRequest
	_ = json.Unmarshal(f["acknowledge_request"], &ack)
	if _, err := client.DlqAcknowledge(ctx, "a/b", &ack); err != nil {
		t.Fatal(err)
	}
	var discard DlqDiscardRequest
	_ = json.Unmarshal(f["discard_request"], &discard)
	if _, err := client.DlqDiscard(ctx, "a/b", &discard); err != nil {
		t.Fatal(err)
	}
	var resolve DlqResolveRequest
	_ = json.Unmarshal(f["resolve_request"], &resolve)
	if _, err := client.DlqResolve(ctx, "a/b", &resolve); err != nil {
		t.Fatal(err)
	}
	_, err = client.DlqReplay(ctx, "a/b", claim.ClaimToken, permits)
	if e, ok := err.(*HTTPError); !ok || e.Status != 409 {
		t.Fatalf("lost conflict: %v", err)
	}
	if count != 8 {
		t.Fatalf("unexpected attempts: %d", count)
	}
}

func TestDlqCountLowerBoundAndLegacyDefaults(t *testing.T) {
	data, err := os.ReadFile("../../contract-fixtures/dlq-recovery.json")
	if err != nil {
		t.Fatal(err)
	}
	var f map[string]json.RawMessage
	if err := json.Unmarshal(data, &f); err != nil {
		t.Fatal(err)
	}
	var stats DlqStatsResponse
	if err := json.Unmarshal(f["stats"], &stats); err != nil {
		t.Fatal(err)
	}
	if !stats.Recoverable || stats.CountIsExact {
		t.Fatal("lower bound lost")
	}
	if err := json.Unmarshal([]byte(`{"enabled":true,"count":2}`), &stats); err != nil {
		t.Fatal(err)
	}
	if stats.Recoverable || !stats.CountIsExact {
		t.Fatal("legacy count defaults lost")
	}
}
