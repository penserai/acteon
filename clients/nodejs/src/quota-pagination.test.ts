import { readFileSync } from "node:fs";
import { afterEach, expect, it, vi } from "vitest";
import { ActeonClient } from "./client.js";
const fixture = JSON.parse(readFileSync(new URL("../../contract-fixtures/quota-pagination.json", import.meta.url), "utf8"));
afterEach(() => vi.unstubAllGlobals());
it("continues an empty quota page with the same query and opaque cursor", async () => {
  let count = 0;
  const fetch = vi.fn(async (input: string, init: RequestInit) => {
    const url = new URL(input);
    expect(url.pathname).toBe("/v1/quotas");
    expect(init.method).toBe("GET");
    expect(new Headers(init.headers).get("Authorization")).toBe("Bearer test-key");
    expect(Object.fromEntries(url.searchParams)).toEqual(count ? {provider: "email", principal: "alice", limit: "7", offset: "3", cursor: fixture.empty_page.next_cursor} : {provider: "email", principal: "alice", limit: "7", offset: "3"});
    return Response.json(fixture[count++ ? "page" : "empty_page"]);
  });
  vi.stubGlobal("fetch", fetch);
  const client = new ActeonClient("http://localhost", {apiKey: "test-key"});
  const first = await client.listQuotas("email", "alice", {limit: 7, offset: 3});
  expect(first).toEqual({quotas: [], count: 0, nextCursor: fixture.empty_page.next_cursor, examined: 3, indexMigration: true});
  const last = await client.listQuotas("email", "alice", {limit: 7, offset: 3, cursor: first.nextCursor!});
  expect(last.nextCursor).toBeNull(); expect(last.examined).toBe(1); expect(last.indexMigration).toBe(false);
  expect(last.quotas[0].id).toBe("quota-a"); expect(last.quotas[0].maxActions).toBe(120);
  expect(fetch).toHaveBeenCalledTimes(2);
});
