import { expect, test } from "bun:test";
import { start } from "../src/server";
import { startRouter } from "../../src/router";

function setup(reply) {
  const calls = [], events = [];
  const worker = Bun.serve({ hostname: "127.0.0.1", port: 0, idleTimeout: 0, async fetch(req) {
    if (req.method === "GET") return Response.json({ data: ["a", "b", "c"].map(id => ({ id })) });
    const body = await req.json();
    calls.push(body.model);
    return reply(body);
  } });
  const token = crypto.randomUUID();
  const headers = { Authorization: "Bearer " + token, "Content-Type": "application/json" };
  const app = start({ port: 0, token, allocations: { shared: 1, separate: 1 },
    models: ["a", "b", "c"].map(id => ({ id, baseUrl: worker.url.origin + "/v1", key: "",
      allocation: id === "c" ? "separate" : "shared", parallel: 2, queue: 2, queueMs: 2000, timeoutMs: 4000 })),
    aliases: { same: ["a", "b"], independent: ["b", "c"] } }, { record: e => events.push(e) });
  const url = app.server.url;
  return { calls, events, token, url,
    chat(model, stream = false, signal) {
      return fetch(new URL("/v1/chat/completions", url), { method: "POST", headers, signal,
        body: JSON.stringify({ model, stream, messages: [{ role: "user", content: "private-fixture" }] }) });
    },
    async metrics() {
      return (await (await fetch(new URL("/metrics", url), { headers })).json()).models;
    },
    async close() { await app.close(); await worker.stop(true); },
  };
}

const success = () => Response.json({ choices: [{ index: 0, message: { role: "assistant", content: "OK" }, finish_reason: "stop" }] });

async function waitFor(check) {
  const deadline = performance.now() + 1500;
  do {
    if (await check()) return;
    await Bun.sleep(5);
  } while (performance.now() < deadline);
  throw new Error("Expected serving state was not reached");
}

test("공동 슬롯은 스트림이 끝날 때까지 유지되고 대기·스트림 취소 후 복구된다", async () => {
  const fixture = setup(body => body.stream ? new Response(new ReadableStream({ start(ctrl) {
    ctrl.enqueue(new TextEncoder().encode('data: {"choices":[{"delta":{"content":"OK"}}]}\n\n'));
  } }), { headers: { "Content-Type": "text/event-stream" } }) : success());
  const first = new AbortController(), waiter = new AbortController();
  try {
    const stream = await fixture.chat("a", true, first.signal);
    expect((await stream.body.getReader().read()).done).toBe(false);
    const cancelled = fixture.chat("b", false, waiter.signal).catch(e => e.name);
    await waitFor(async () => (await fixture.metrics())[1].waiting === 1);
    waiter.abort();
    expect(await cancelled).toBe("AbortError");
    await waitFor(async () => (await fixture.metrics())[1].waiting === 0);
    const next = fixture.chat("b");
    await waitFor(async () => (await fixture.metrics())[1].waiting === 1);
    expect((await fixture.metrics())[1]).toMatchObject({ allocationActive: 1, allocationLimit: 1, active: 0 });
    expect((await fixture.chat("c")).status).toBe(200);
    expect(fixture.calls).toEqual(["a", "c"]);
    first.abort();
    expect(await (await next).json()).toMatchObject({ choices: [{ finish_reason: "stop" }] });
    expect(fixture.calls).toEqual(["a", "c", "b"]);
    expect((await fixture.metrics()).map(m => m.allocationActive)).toEqual([0, 0, 0]);
  } finally { first.abort(); waiter.abort(); await fixture.close(); }
});

test("명시적 장치 유실은 같은 할당의 대기·후속 추론을 막고 독립 할당으로 전환한다", async () => {
  let release;
  const gate = new Promise(resolve => { release = resolve; });
  const fixture = setup(async body => {
    if (body.model !== "a") return success();
    await gate;
    return new Response(null, { status: 503, headers: { "X-Remora-Allocation-State": "unavailable" } });
  });
  try {
    const failed = fixture.chat("same");
    await waitFor(() => fixture.calls.includes("a"));
    const waiting = fixture.chat("b");
    await waitFor(async () => (await fixture.metrics())[1].waiting === 1);
    release();
    expect((await failed).status).toBe(503);
    expect((await waiting).status).toBe(503);
    expect(fixture.calls).toEqual(["a"]);
    expect((await fixture.chat("independent")).status).toBe(200);
    expect(fixture.calls).toEqual(["a", "c"]);
    expect(await fixture.metrics()).toMatchObject([{ allocationAvailable: false, allocationActive: 0 },
      { allocationAvailable: false, waiting: 0 }, { allocationAvailable: true }]);
    expect(fixture.events.at(-1)).toMatchObject({ allocation: "separate", attempt: 2 });
    const log = JSON.stringify(fixture.events);
    expect(log).not.toContain("private-fixture");
    expect(log).not.toContain(fixture.token);
  } finally { release(); await fixture.close(); }
});

test("일반 503은 장치 전체를 제외하지 않는다", async () => {
  const fixture = setup(body => body.model === "a" ? new Response(null, { status: 503 }) : success());
  try {
    expect((await fixture.chat("same")).status).toBe(200);
    expect(fixture.calls).toEqual(["a", "b"]);
    expect((await fixture.metrics())[0].allocationAvailable).toBe(true);
  } finally { await fixture.close(); }
});

test("Remora 라우터가 Serve의 고정 모델을 통해 독립 할당으로 전환한다", async () => {
  const fixture = setup(body => body.model === "a" ? new Response(null, { status: 503,
    headers: { "X-Remora-Allocation-State": "unavailable" } }) : success());
  const summaries = [], attempts = [];
  const token = crypto.randomUUID();
  const router = startRouter({ port: 0, token, models: ["a", "c"].map(id => ({ id: "worker-" + id,
    runtime: "manta-serve", upstreamModel: id, baseUrl: fixture.url.origin + "/v1", key: fixture.token,
    parallel: 1, queue: 0, queueMs: 1000, timeoutMs: 3000 })), aliases: { chat: ["worker-a", "worker-c"] } },
    { record: e => attempts.push(e), recordRequest: e => summaries.push(e) });
  try {
    const res = await fetch(new URL("/v1/chat/completions", router.server.url), { method: "POST",
      headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
      body: JSON.stringify({ model: "chat", messages: [{ role: "user", content: "private-fixture" }] }) });
    expect(res.status).toBe(200);
    expect(await res.json()).toMatchObject({ choices: [{ finish_reason: "stop" }] });
    expect(fixture.calls).toEqual(["a", "c"]);
    expect(attempts.map(e => e.http)).toEqual([503, 200]);
    expect(summaries).toMatchObject([{ trace: res.headers.get("X-Trace-Id"), model: "chat", result: "ok" }]);
    expect((await fixture.metrics())[1].allocationAvailable).toBe(false);
  } finally { await router.close(); await fixture.close(); }
});
