import { readFileSync } from "node:fs";
import { afterEach, expect, it, vi } from "vitest";
import { ActeonClient } from "./client.js";
const fixtures = JSON.parse(readFileSync(new URL("../../contract-fixtures/template-pagination.json", import.meta.url), "utf8"));
afterEach(() => vi.unstubAllGlobals());
it.each(["templates", "profiles"])("continues empty %s pages", async family => {
  const fixture = fixtures[family];
  let count = 0;
  const fetch = vi.fn(async (input: string, init: RequestInit) => {
    const url = new URL(input);
    expect(url.pathname).toBe("/v1/templates" + (family === "profiles" ? "/profiles" : ""));
    expect(init.method).toBe("GET");
    expect(new Headers(init.headers).get("Authorization")).toBe("Bearer test-key");
    expect(Object.fromEntries(url.searchParams)).toEqual(count ? {limit: "7", offset: "3", cursor: fixture.empty_page.next_cursor} : {limit: "7", offset: "3"});
    return Response.json(fixture[count++ ? "page" : "empty_page"]);
  });
  vi.stubGlobal("fetch", fetch);
  const client = new ActeonClient("http://localhost", {apiKey: "test-key"});
  const list = family === "templates" ? client.listTemplates.bind(client) : client.listProfiles.bind(client);
  const first = await list({limit: 7, offset: 3});
  expect(first).toMatchObject({count: 0, nextCursor: fixture.empty_page.next_cursor, examined: 3, indexMigration: true});
  const last = await list({limit: 7, offset: 3, cursor: first.nextCursor!});
  expect(last.nextCursor).toBeUndefined(); expect(last.examined).toBe(1); expect(last.indexMigration).toBe(false);
  const rows = "templates" in last ? last.templates : last.profiles;
  expect(rows[0].id).toBe(family + "-a");
  expect(fetch).toHaveBeenCalledTimes(2);
});
