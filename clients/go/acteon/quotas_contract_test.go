package acteon

import (
	"encoding/json"
	"os"
	"reflect"
	"testing"
)

func TestQuotaContractPreservesFalseAndEmptyReplacements(t *testing.T) {
	data, err := os.ReadFile("../../contract-fixtures/quotas.json")
	if err != nil {
		t.Fatal(err)
	}
	var fixture map[string]json.RawMessage
	if err := json.Unmarshal(data, &fixture); err != nil {
		t.Fatal(err)
	}
	for name, request := range map[string]any{"create": &CreateQuotaRequest{}, "update": &UpdateQuotaRequest{}} {
		if err := json.Unmarshal(fixture[name], request); err != nil {
			t.Fatal(err)
		}
		got, err := json.Marshal(request)
		if err != nil {
			t.Fatal(err)
		}
		var wantValue, gotValue any
		if err := json.Unmarshal(fixture[name], &wantValue); err != nil {
			t.Fatal(err)
		}
		if err := json.Unmarshal(got, &gotValue); err != nil {
			t.Fatal(err)
		}
		if !reflect.DeepEqual(wantValue, gotValue) {
			t.Fatalf("%s: got %s, want %s", name, got, fixture[name])
		}
	}
	var legacy CreateQuotaRequest
	if err := json.Unmarshal(fixture["legacy_create"], &legacy); err != nil {
		t.Fatal(err)
	}
	if legacy.Enabled != nil {
		t.Fatal("legacy request must preserve server default")
	}
}

func TestQuotaStructuredWirePreservesNativeStrings(t *testing.T) {
	data, err := os.ReadFile("../../contract-fixtures/quotas.json")
	if err != nil {
		t.Fatal(err)
	}
	var fixture struct {
		Structured []struct {
			NativeCreate CreateQuotaRequest `json:"native_create"`
			WireCreate   json.RawMessage    `json:"wire_create"`
			WireResponse json.RawMessage    `json:"wire_response"`
		} `json:"structured"`
	}
	if err := json.Unmarshal(data, &fixture); err != nil {
		t.Fatal(err)
	}
	for _, entry := range fixture.Structured {
		encoded, err := json.Marshal(entry.NativeCreate)
		if err != nil {
			t.Fatal(err)
		}
		var want, got any
		if err := json.Unmarshal(entry.WireCreate, &want); err != nil {
			t.Fatal(err)
		}
		if err := json.Unmarshal(encoded, &got); err != nil {
			t.Fatal(err)
		}
		if !reflect.DeepEqual(want, got) {
			t.Fatalf("create: got %s, want %s", encoded, entry.WireCreate)
		}
		var policy QuotaPolicy
		if err := json.Unmarshal(entry.WireResponse, &policy); err != nil {
			t.Fatal(err)
		}
		if policy.Window != "120" || policy.OverageBehavior != entry.NativeCreate.OverageBehavior {
			t.Fatalf("native policy lost values: %+v", policy)
		}
		encoded, err = json.Marshal(policy)
		if err != nil {
			t.Fatal(err)
		}
		if err := json.Unmarshal(entry.WireResponse, &want); err != nil {
			t.Fatal(err)
		}
		if err := json.Unmarshal(encoded, &got); err != nil {
			t.Fatal(err)
		}
		if !reflect.DeepEqual(want, got) {
			t.Fatalf("policy: got %s, want %s", encoded, entry.WireResponse)
		}
		update := UpdateQuotaRequest{OverageBehavior: &policy.OverageBehavior}
		encoded, err = json.Marshal(update)
		if err != nil {
			t.Fatal(err)
		}
		var decoded UpdateQuotaRequest
		if err := json.Unmarshal(encoded, &decoded); err != nil {
			t.Fatal(err)
		}
		if decoded.OverageBehavior == nil || *decoded.OverageBehavior != policy.OverageBehavior {
			t.Fatal("update behavior lost")
		}
	}
}
