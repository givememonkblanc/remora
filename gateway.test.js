import { afterEach, expect, test } from "bun:test";
import { startSandbox } from "./sandbox.js";

let app;
afterEach(async () => { await app?.close(); });
function setup(options) {
  const token = crypto.randomUUID(), events = [];
  app = startSandbox({ token, record: e => events.push(e), ...options });
  const headers = { Authorization: "Bearer " + token, "Content-Type": "application/json" };
  const url = path => new URL(path, app.url);
  const chat = (extra, customHeaders) => fetch(url("/v1/chat/completions"), {
    method: "POST", headers: { ...headers, ...customHeaders },
    body: JSON.stringify({ model: "chat", messages: [{ role: "user", content: "private prompt marker" }], ...extra }),
  });
  return { token, events, chat, url, headers };
}

test("인증, 공개 별칭 목록, 입력 거절", async () => {
  const { url, headers, chat, events } = setup();
  expect((await fetch(url("/v1/models"))).status).toBe(401);
  const list = await (await fetch(url("/v1/models"), { headers })).json();
  expect(list.data.map(m => m.id)).toEqual(["chat", "mock-a/chat", "mock-b/chat"]);
  expect((await chat({ model: "unknown" })).status).toBe(404);
  expect((await chat({ messages: [] })).status).toBe(400);
  expect((await chat({}, { "X-Trace-Id": "private" })).status).toBe(400);
  expect(events).toHaveLength(0);
});

test("503 뒤 다른 공급자가 응답하고 시도별 지연과 추정 비용만 기록", async () => {
  const { chat, events, token } = setup({ primaryStatus: 503 });
  const trace = crypto.randomUUID();
  const res = await chat({}, { "X-Trace-Id": trace });
  expect(res.headers.get("x-trace-id")).toBe(trace);
  expect((await res.json()).model).toBe("mock-b-chat");
  expect(events).toMatchObject([
    { trace, attempt: 1, http: 503, estimatedMicroUsd: null },
    { trace, attempt: 2, http: 200, result: "ok", input: 8, output: 2, estimatedMicroUsd: 22 },
  ]);
  expect(events.every(e => e.elapsedMs >= e.attemptMs && e.attemptMs >= 0)).toBe(true);
  for (const privateValue of [token, "private prompt marker", "모의 응답", "private upstream diagnostic"])
    expect(JSON.stringify(events)).not.toContain(privateValue);
});

test("공급자 고정과 영구 오류에서 전환하지 않음", async () => {
  const { chat, events } = setup({ primaryStatus: 400 });
  const rejected = await chat({});
  expect(rejected.status).toBe(400);
  expect(await rejected.text()).not.toContain("private upstream diagnostic");
  expect(events).toHaveLength(1);
  expect((await (await chat({ model: "mock-b/chat" })).json()).model).toBe("mock-b-chat");
});

test("Manta 형태의 SSE 도구 호출과 사용량 프레임", async () => {
  const { chat, events } = setup();
  const res = await chat({ stream: true, stream_options: { include_usage: true },
    tools: [{ type: "function", function: { name: "private_tool_name", parameters: { type: "object" } } }] });
  expect(res.headers.get("content-type")).toBe("text/event-stream");
  const payload = await res.text();
  expect(payload).toContain('"name":"private_tool_name"');
  expect(payload).toContain("[DONE]");
  expect(events).toMatchObject([{ result: "ok", estimatedMicroUsd: 12 }]);
  expect(JSON.stringify(events)).not.toContain("private_tool_name");
});

test("사용량 미보고는 미상, 이미 시작된 스트림은 재전송하지 않음", async () => {
  const { chat, events } = setup({ truncate: true });
  try { await (await chat({ stream: true })).text(); } catch { /* aborted response */ }
  expect(events).toMatchObject([{ attempt: 1, result: "interrupted", input: null, estimatedMicroUsd: null }]);
  expect(events).toHaveLength(1);
});

test("429는 별칭에서만 전환하고 사용량 없는 정상 스트림은 비용 미상", async () => {
  const { chat, events } = setup({ primaryStatus: 429 });
  expect((await chat({ model: "mock-a/chat" })).status).toBe(429);
  const res = await chat({ stream: true });
  expect(await res.text()).toContain("[DONE]");
  expect(events).toMatchObject([
    { provider: "mock-a", result: "upstream_error" },
    { provider: "mock-a", result: "upstream_error" },
    { provider: "mock-b", result: "ok", input: null, output: null, estimatedMicroUsd: null },
  ]);
});

test("중계 한 번으로 같은 trace에 공급자 시도 두 건과 Reef 모델 요청 한 건을 연결", async () => {
  const { store } = await import("../llmops/src/telemetry/store.ts");
  const reef = store(":memory:");
  try {
    const { chat, events } = setup({ primaryStatus: 503, recordRequest: reef.add });
    const id = crypto.randomUUID();
    const res = await chat({ stream: true, stream_options: { include_usage: true } }, { "X-Trace-Id": id });
    expect(await res.text()).toContain("[DONE]");
    expect(res.headers.get("x-trace-id")).toBe(id);
    expect(events.map(e => [e.trace, e.http])).toEqual([[id, 503], [id, 200]]);
    const rows = reef.detail(id);
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({ phase: "model", model: "chat", result: "ok", trace: id, input: 8, output: 2 });
    expect(rows[0].firstMs).toBeLessThanOrEqual(rows[0].ms);
    expect(JSON.stringify(rows)).not.toContain("private prompt marker");
  } finally {
    reef.close();
  }
});

test("라우터는 엔진 실행 설정을 거부한다", async () => {
  const { routerSettings } = await import("./src/router.ts");
  expect(() => routerSettings({ models: [{ id: "local", gguf: "/unused" }] })).toThrow("Manta Serve");
});

test("분리된 Manta Serve의 생성 시간 초과가 두 번째 공급자 호출로 이어지지 않는다", async () => {
  const { start } = await import("./serving/src/server.ts");
  const { startRouter } = await import("./src/router.ts");
  const token = crypto.randomUUID();
  const calls = [];
  const mock = Bun.serve({ hostname: "127.0.0.1", port: 0, async fetch(req) {
    calls.push((await req.json()).model);
    await Bun.sleep(150);
    return Response.json({ choices: [] });
  } });
  const primary = { id: "primary", key: "", baseUrl: mock.url.origin, parallel: 1, queue: 0, queueMs: 100, timeoutMs: 40 };
  const backend = start({ port: 0, token, models: [primary] });
  const events = [];
  const router = startRouter({ port: 0, token, aliases: { chat: ["primary", "backup"] }, models: [
    { ...primary, baseUrl: backend.server.url.origin + "/v1", timeoutMs: 3000, key: token },
    { ...primary, id: "backup" },
  ] }, { record: event => events.push(event) });
  try {
    const response = await fetch(new URL("/v1/chat/completions", router.server.url), {
      method: "POST", headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
      body: JSON.stringify({ model: "chat", messages: [{ role: "user", content: "fixture" }] }),
    });
    expect(response.status).toBe(504);
    expect(events.map(e => e.model)).toEqual(["primary"]);
    expect(calls).toEqual(["primary"]);
  } finally {
    await router.close();
    await backend.close();
    await mock.stop(true);
  }
});
