package acteon

import (
	"encoding/json"
	"fmt"
	"strconv"
	"strings"
)

// Quota model strings retain source compatibility. Parameterized behaviors use
// degrade:PROVIDER / notify:TARGET; custom response windows use decimal seconds.
func quotaBehaviorWire(value string) any {
	if target, ok := strings.CutPrefix(value, "degrade:"); ok {
		return map[string]any{"degrade": map[string]string{"fallback_provider": target}}
	}
	if target, ok := strings.CutPrefix(value, "notify:"); ok {
		return map[string]any{"notify": map[string]string{"target": target}}
	}
	return value
}

func quotaBehaviorNative(raw json.RawMessage) (string, error) {
	var text string
	if err := json.Unmarshal(raw, &text); err == nil {
		return text, nil
	}
	var variant map[string]map[string]string
	if err := json.Unmarshal(raw, &variant); err != nil {
		return "", err
	}
	if body, ok := variant["degrade"]; ok {
		return "degrade:" + body["fallback_provider"], nil
	}
	if body, ok := variant["notify"]; ok {
		return "notify:" + body["target"], nil
	}
	return "", fmt.Errorf("unsupported quota behavior")
}

func quotaMarshal(value any, behavior *string, window *string) ([]byte, error) {
	raw, err := json.Marshal(value)
	if err != nil {
		return nil, err
	}
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(raw, &fields); err != nil {
		return nil, err
	}
	if behavior != nil {
		encoded, err := json.Marshal(quotaBehaviorWire(*behavior))
		if err != nil {
			return nil, err
		}
		fields["overage_behavior"] = encoded
	}
	if window != nil {
		if seconds, err := strconv.ParseUint(*window, 10, 64); err == nil {
			fields["window"], err = json.Marshal(map[string]any{"custom": map[string]uint64{"seconds": seconds}})
			if err != nil {
				return nil, err
			}
		}
	}
	return json.Marshal(fields)
}

func quotaUnmarshal(raw []byte, destination any) error {
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(raw, &fields); err != nil {
		return err
	}
	if rawBehavior, ok := fields["overage_behavior"]; ok && string(rawBehavior) != "null" {
		behavior, err := quotaBehaviorNative(rawBehavior)
		if err != nil {
			return err
		}
		fields["overage_behavior"], _ = json.Marshal(behavior)
	}
	if rawWindow, ok := fields["window"]; ok && len(rawWindow) > 0 && rawWindow[0] == '{' {
		var value struct {
			Custom *struct {
				Seconds uint64 `json:"seconds"`
			} `json:"custom"`
		}
		if err := json.Unmarshal(rawWindow, &value); err != nil {
			return err
		}
		if value.Custom == nil {
			return fmt.Errorf("unsupported quota window")
		}
		fields["window"], _ = json.Marshal(strconv.FormatUint(value.Custom.Seconds, 10))
	}
	normalized, err := json.Marshal(fields)
	if err != nil {
		return err
	}
	return json.Unmarshal(normalized, destination)
}

type createQuotaWire CreateQuotaRequest
type updateQuotaWire UpdateQuotaRequest
type quotaPolicyWire QuotaPolicy
type quotaUsageWire QuotaUsage

func (q CreateQuotaRequest) MarshalJSON() ([]byte, error) {
	return quotaMarshal(createQuotaWire(q), &q.OverageBehavior, nil)
}
func (q *CreateQuotaRequest) UnmarshalJSON(raw []byte) error {
	return quotaUnmarshal(raw, (*createQuotaWire)(q))
}
func (q UpdateQuotaRequest) MarshalJSON() ([]byte, error) {
	return quotaMarshal(updateQuotaWire(q), q.OverageBehavior, nil)
}
func (q *UpdateQuotaRequest) UnmarshalJSON(raw []byte) error {
	return quotaUnmarshal(raw, (*updateQuotaWire)(q))
}
func (q QuotaPolicy) MarshalJSON() ([]byte, error) {
	return quotaMarshal(quotaPolicyWire(q), &q.OverageBehavior, &q.Window)
}
func (q *QuotaPolicy) UnmarshalJSON(raw []byte) error {
	return quotaUnmarshal(raw, (*quotaPolicyWire)(q))
}
func (q QuotaUsage) MarshalJSON() ([]byte, error) {
	return quotaMarshal(quotaUsageWire(q), &q.OverageBehavior, &q.Window)
}
func (q *QuotaUsage) UnmarshalJSON(raw []byte) error {
	return quotaUnmarshal(raw, (*quotaUsageWire)(q))
}
