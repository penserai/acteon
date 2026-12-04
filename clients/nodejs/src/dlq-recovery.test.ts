import { readFileSync } from "node:fs";
import { afterEach, expect, it, vi } from "vitest";
import { ActeonClient } from "./client.js";
import { HttpError } from "./errors.js";
const fixture = JSON.parse(readFileSync(new URL("../../contract-fixtures/dlq-recovery.json", import.meta.url), "utf8"));
afterEach(() => vi.unstubAllGlobals());
it("executes all recovery routes with shared wire fixtures and preserves cursor and failure results", async () => {
  const cases = [
    ["GET", "", "", "empty_page"], ["GET", "/a%2Fb", "", "record"],
    ["POST", "/a%2Fb/claim", "claim_request", "claim"], ["POST", "/a%2Fb/replay", "token_request", "record"],
    ["POST", "/a%2Fb/acknowledge", "acknowledge_request", "record"], ["POST", "/a%2Fb/discard", "discard_request", "record"],
    ["POST", "/a%2Fb/resolve", "resolve_request", "record"], ["POST", "/a%2Fb/replay", "token_request", "conflict"],
  ];
  let count = 0;
  const fetch = vi.fn(async (input: string, init: RequestInit) => {
    const [method, suffix, bodyKey, responseKey] = cases[count++];
    const url = new URL(input);
    expect(url.pathname).toBe(`/v1/dlq/entries${suffix}`);
    expect(init.method).toBe(method);
    expect(new Headers(init.headers).get("Authorization")).toBe("Bearer test-key");
    if (!suffix) {
      expect(url.searchParams.get("cursor")).toBe("opaque:next/page");
      expect(url.searchParams.get("include_resolved")).toBe("true");
      expect(url.searchParams.get("limit")).toBe("7");
    }
    if (bodyKey) expect(JSON.parse(init.body as string)).toEqual(fixture[bodyKey]);
    if (suffix.endsWith("replay")) expect(JSON.parse(new Headers(init.headers).get("x-acteon-execution-permits")!)).toEqual(fixture.permits);
    return responseKey === "conflict" ? new Response('{"error":"uncertain"}', { status: 409 }) : Response.json(fixture[responseKey]);
  });
  vi.stubGlobal("fetch", fetch);
  const client = new ActeonClient("http://localhost", { apiKey: "test-key" });
  const page = await client.dlqEntries({cursor: "opaque:next/page", limit: 7, includeResolved: true});
  expect(page.entries).toEqual([]); expect(page.nextCursor).toBe("opaque:next/page");
  const record = await client.dlqEntry("a/b");
  expect(record.action?.payload).toEqual({value: "original"});
  expect(record.replayOutcome).toEqual(fixture.record.replay_outcome);
  const claim = await client.dlqClaim("a/b", {requestId: fixture.claim_request.request_id, leaseSeconds: 60});
  expect(claim.claimToken).toBe(fixture.claim.claim_token);
  const permits = [{id: "permit-1", acceptedRevision: 3}];
  await client.dlqReplay("a/b", claim.claimToken, permits);
  await client.dlqAcknowledge("a/b", {claimToken: claim.claimToken, receipt: fixture.acknowledge_request.receipt});
  await client.dlqDiscard("a/b", {claimToken: claim.claimToken, reason: fixture.discard_request.reason});
  await client.dlqResolve("a/b", {attemptId: fixture.resolve_request.attempt_id, resolution: "acknowledged", evidence: fixture.resolve_request.evidence});
  await expect(client.dlqReplay("a/b", claim.claimToken, permits)).rejects.toEqual(new HttpError(409, '{"error":"uncertain"}'));
  expect(fetch).toHaveBeenCalledTimes(8);
});

it("preserves bounded count semantics and legacy defaults", async () => {
  const { parseDlqStatsResponse } = await import("./models.js");
  expect(parseDlqStatsResponse(fixture.stats)).toEqual({enabled: true, count: 2, recoverable: true, countIsExact: false});
  expect(parseDlqStatsResponse({enabled: true, count: 2})).toEqual({enabled: true, count: 2, recoverable: false, countIsExact: true});
});
