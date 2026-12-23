import { expect, test } from "bun:test";
import { mkdtempSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { configure } from "../src/config";
import { start } from "../src/server";

const token = crypto.randomUUID();
const headers = { Authorization: "Bearer " + token, "Content-Type": "application/json" };

test("settings accept legacy models and reject ambiguous aliases and invalid prices", () => {
  const dir = mkdtempSync(join(tmpdir(), "serve-alias-"));
  try {
    const tokenFile = join(dir, "token");
    writeFileSync(tokenFile, token, { mode: 0o600 });
    const model = { id: "primary", baseUrl: "https://mock.invalid/v1" };
    const data = { tokenFile, models: [model] };
    expect(configure(data).aliases).toBeUndefined();
    expect(configure({ ...data, aliases: { chat: ["primary"] } }).aliases).toEqual({ chat: ["primary"] });
    for (const aliases of [{ primary: ["primary"] }, { chat: [] }, { chat: ["missing"] }, { chat: ["primary", "primary"] }])
      expect(() => configure({ ...data, aliases })).toThrow();
    expect(() => configure({ ...data, models: [{ ...model, inputMicroUsd: -1 }] })).toThrow();
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("an alias shares the direct route's slot and counters, retries explicit 504 but never a local timeout", async () => {
  const entered = Promise.withResolvers<void>();
  const release = Promise.withResolvers<void>();
  const calls: string[] = [];
  let behavior = "hold";
  const mock = Bun.serve({ hostname: "127.0.0.1", port: 0, async fetch(req) {
    if (req.method === "GET") return Response.json({ data: [{ id: "up-a" }, { id: "up-b" }] });
    const { model } = await req.json() as { model: string };
    calls.push(model);
    if (model === "up-a") {
      if (behavior === "hold") { entered.resolve(); await release.promise; }
      if (behavior === "timeout") await Bun.sleep(400);
      if (behavior === "504") return new Response(null, { status: 504 });
    }
    return Response.json({ choices: [{ message: { content: model } }] });
  } });
  const base = { baseUrl: mock.url.origin, key: "", parallel: 1, queue: 0, queueMs: 100, timeoutMs: 200 };
  const app = start({ port: 0, token, aliases: { chat: ["a", "b"] }, models: [
    { ...base, id: "a", upstreamModel: "up-a" }, { ...base, id: "b", upstreamModel: "up-b" },
  ] });
  const chat = (model: string) => fetch(new URL("/v1/chat/completions", app.server.url), {
    method: "POST", headers, body: JSON.stringify({ messages: [{}], model }),
  });
  try {
    const first = chat("a");
    await entered.promise;
    expect(await (await chat("chat")).text()).toContain("up-b");
    release.resolve();
    expect((await first).status).toBe(200);
    behavior = "504";
    expect(await (await chat("chat")).text()).toContain("up-b");
    behavior = "timeout";
    expect((await chat("chat")).status).toBe(504);
    expect(calls).toEqual(["up-a", "up-b", "up-a", "up-b", "up-a"]);
    const report = await (await fetch(new URL("/metrics", app.server.url), { headers })).json() as { models: object[] };
    expect(report.models).toMatchObject([
      { id: "a", ready: true, rejected: 1, active: 0, timedOut: 1, failed: 1 },
      { id: "b", ready: true, active: 0, completed: 2 },
    ]);
  } finally {
    release.resolve();
    await app.close();
    await mock.stop(true);
  }
});

test("a pinned Remora request records its IDs locally without leaking them to the engine", async () => {
  const trace = crypto.randomUUID(), requestId = crypto.randomUUID(), events: unknown[] = [];
  let leaked = false;
  const mock = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch(req) {
    leaked = req.headers.has("x-remora-request-id") || req.headers.has("x-trace-id");
    return Response.json({ choices: [{ message: { content: "" }, finish_reason: "stop" }] });
  } });
  const app = start({ port: 0, token, models: [
    { id: "pinned", baseUrl: mock.url.origin, key: "", parallel: 1, queue: 0, queueMs: 100, timeoutMs: 5000 },
  ] }, { record: e => events.push(e) });
  try {
    const chat = (id: string) => fetch(new URL("/v1/chat/completions", app.server.url), {
      method: "POST", headers: { ...headers, "x-trace-id": trace, "x-remora-request-id": id },
      body: JSON.stringify({ model: "pinned", messages: [{content:"private-prompt"}] }),
    });
    expect((await chat("invalid")).status).toBe(400);
    const res = await chat(requestId);
    await res.text();
    expect(res.headers.get("x-trace-id")).toBe(trace);
    expect(events).toMatchObject([{trace, requestId, outcome:"empty", http:200, attempt:1}]);
    expect(JSON.stringify(events)).not.toContain("private-prompt");
    expect(leaked).toBe(false);
  } finally {
    await app.close();
    await mock.stop(true);
  }
});
