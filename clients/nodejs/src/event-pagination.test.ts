import { readFileSync } from "node:fs";
import { afterEach, expect, it, vi } from "vitest";
import { ActeonClient } from "./client.js";
const fixture = JSON.parse(readFileSync(new URL("../../contract-fixtures/event-pagination.json", import.meta.url), "utf8"));
afterEach(() => vi.unstubAllGlobals());
it("continues an empty event page with the same query and opaque cursor", async () => {
  let count = 0;
  const fetch = vi.fn(async (input: string, init: RequestInit) => {
    const url = new URL(input);
    expect(url.pathname).toBe("/v1/events");
    expect(init.method).toBe("GET");
    expect(new Headers(init.headers).get("Authorization")).toBe("Bearer test-key");
    expect(Object.fromEntries(url.searchParams)).toEqual(count ? {status: "open", limit: "7", cursor: fixture.empty_page.next_cursor} : {status: "open", limit: "7"});
    return Response.json(fixture[count++ ? "page" : "empty_page"]);
  });
  vi.stubGlobal("fetch", fetch);
  const client = new ActeonClient("http://localhost", {apiKey: "test-key"});
  const first = await client.listEvents({status: "open", limit: 7});
  expect(first).toEqual({events: [], count: 0, nextCursor: fixture.empty_page.next_cursor, examined: 3, indexMigration: true});
  const last = await client.listEvents({status: "open", limit: 7, cursor: first.nextCursor!});
  expect(last.nextCursor).toBeUndefined(); expect(last.examined).toBe(1); expect(last.indexMigration).toBe(false);
  expect(last.events[0].fingerprint).toBe("event:a");
  expect(fetch).toHaveBeenCalledTimes(2);
});
