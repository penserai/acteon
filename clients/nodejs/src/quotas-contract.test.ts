import { readFileSync } from "node:fs";
import { expect, it } from "vitest";
import { createQuotaRequestToApi, updateQuotaRequestToApi, parseQuotaPolicy } from "./models.js";

const fixture = JSON.parse(readFileSync(new URL("../../contract-fixtures/quotas.json", import.meta.url), "utf8"));

it("quota requests preserve false flags and empty replacements", () => {
  expect(createQuotaRequestToApi({
    maxActions: 42, window: "daily", overageBehavior: "block", enabled: false,
    perPrincipal: true, description: "Disabled quota", labels: { team: "ops" },
  })).toEqual(fixture.create);
  expect(updateQuotaRequestToApi({
    maxActions: 84, window: "hourly", overageBehavior: "warn", enabled: true,
    perPrincipal: false, description: "", labels: {},
  })).toEqual(fixture.update);
  expect(createQuotaRequestToApi({ maxActions: 100, window: "hourly", overageBehavior: "warn" })).not.toHaveProperty("enabled");
});

it("structured windows and behaviors preserve native string accessors", () => {
  for (const entry of fixture.structured) {
    const native = entry.native_create;
    expect(createQuotaRequestToApi({
      maxActions: native.max_actions, window: native.window, overageBehavior: native.overage_behavior,
      enabled: native.enabled, perPrincipal: native.per_principal,
      description: native.description, labels: native.labels,
    })).toEqual(entry.wire_create);
    const policy = parseQuotaPolicy(entry.wire_response);
    expect(policy.window).toBe("120");
    expect(policy.overageBehavior).toBe(native.overage_behavior);
    expect(updateQuotaRequestToApi({overageBehavior: policy.overageBehavior})).toEqual({overage_behavior: entry.wire_create.overage_behavior});
  }
});
