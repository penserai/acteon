import { readFileSync } from "node:fs";
import { afterEach, expect, it, vi } from "vitest";
import { ActeonClient } from "./client.js";
const fixture = JSON.parse(readFileSync(new URL("../../contract-fixtures/retention-pagination.json", import.meta.url), "utf8"));
afterEach(() => vi.unstubAllGlobals());
it("continues an empty retention page with the same query and opaque cursor", async () => {
  let count = 0;
  const fetch = vi.fn(async (input: string, init: RequestInit) => {
    const url = new URL(input);
    expect(url.pathname).toBe("/v1/retention");
    expect(init.method).toBe("GET");
    expect(new Headers(init.headers).get("Authorization")).toBe("Bearer test-key");
    expect(Object.fromEntries(url.searchParams)).toEqual(count ? {limit: "7", offset: "3", cursor: fixture.empty_page.next_cursor} : {limit: "7", offset: "3"});
    return Response.json(fixture[count++ ? "page" : "empty_page"]);
  });
  vi.stubGlobal("fetch", fetch);
  const client = new ActeonClient("http://localhost", {apiKey: "test-key"});
  const first = await client.listRetention(7, 3);
  expect(first).toEqual({policies: [], count: 0, nextCursor: fixture.empty_page.next_cursor, examined: 3, indexMigration: true});
  const last = await client.listRetention(7, 3, first.nextCursor!);
  expect(last.nextCursor).toBeNull(); expect(last.examined).toBe(1); expect(last.indexMigration).toBe(false);
  expect(last.policies[0].id).toBe("retention-a"); expect(last.policies[0].auditTtlSeconds).toBe(120);
  expect(last.policies[0].stateTtlSeconds).toBeUndefined();
  expect(last.policies[0].eventTtlSeconds).toBeUndefined();
  expect(last.policies[0].timelineTtlSeconds).toBeNull();
  expect(fetch).toHaveBeenCalledTimes(2);
});
