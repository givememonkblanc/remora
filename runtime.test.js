import { expect, test } from "bun:test";
import { startRouter, routerSettings } from "./src/router";
import { configure } from "./serving/src/config";
import { checkWorkers } from "./src/check";
import { mkdtempSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";

const token = crypto.randomUUID();
const headers = { Authorization: "Bearer " + token, "Content-Type": "application/json" };
const tool = { type: "function", function: { name: "remora_ping", parameters: { type: "object", properties: {} } } };

function worker(runtime, wire, options = {}) {
  const calls = [], paths = [];
  const server = Bun.serve({ port: 0, hostname: "127.0.0.1", async fetch(req) {
    const path = new URL(req.url).pathname;
    paths.push(path);
    if (req.headers.get("authorization") !== "Bearer fixture-key") return new Response(null, { status: 401 });
    if (path === "/worker/v1/models") return Response.json({ data: [{ id: wire }] });
    if (runtime === "vllm" && path === "/worker/health") return new Response(null, { status: options.health ?? 200 });
    if (runtime === "ollama" && path === "/worker/api/ps") {
      if (options.psError) return new Response(null, { status: 500 });
      return Response.json({ models: options.cold ? [] : [{ name: wire, size_vram: 16777216 }] });
    }
    if (path !== "/worker/v1/chat/completions") return new Response(null, { status: 404 });
    const body = await req.json();
    calls.push(body.model);
    if (body.model !== wire) return new Response(null, { status: 404 });
    if (options.status) return new Response(null, { status: options.status });
    const tools = body.tools?.length > 0;
    const choice = { index: 0, finish_reason: tools ? "tool_calls" : "stop" };
    const message = tools ? { role: "assistant", tool_calls: [{ index: 0, id: "call1", type: "function",
      function: { name: "remora_ping", arguments: "{}" } }] } : { role: "assistant", content: "OK" };
    if (!body.stream) return Response.json({ choices: [{ ...choice, message }] });
    return new Response("data: " + JSON.stringify({ choices: [{ ...choice, delta: message }] }) + "\n\ndata: [DONE]\n\n",
      { headers: { "Content-Type": "text/event-stream" } });
  } });
  return { server, calls, paths, model: { id: runtime, runtime, tools: options.tools ?? false, upstreamModel: wire,
    key: "fixture-key", baseUrl: server.url.origin + "/worker/v1", parallel: 1, queue: 1, queueMs: 200, timeoutMs: 2000 } };
}
function chat(router, model, extra = {}) {
  return fetch(new URL("/v1/chat/completions", router.server.url), { method: "POST", headers,
    body: JSON.stringify({ model, messages: [{ role: "user", content: "fixture" }], ...extra }) });
}

test("런타임별 준비 상태와 고정 모델 합성 검사, 기능 미지원 후보에는 요청 본문을 보내지 않는다", async () => {
  const a = worker("ollama", "model-a:latest"), b = worker("vllm", "served-b", { tools: true });
  const settings = { port: 0, token, models: [a.model, b.model], aliases: { chat: ["ollama", "vllm"] } };
  const router = startRouter(settings);
  try {
    const res = await chat(router, "chat", { stream: true, tools: [tool] });
    expect(await res.text()).toContain("[DONE]");
    expect(a.calls).toEqual([]);
    expect(b.calls).toEqual(["served-b"]);
    expect((await chat(router, "ollama", { tools: [tool] })).status).toBe(400);
    expect((await chat(router, "ollama", { messages: [{ role: "tool", content: "private history" }] })).status).toBe(400);
    const metrics = await (await fetch(new URL("/metrics", router.server.url), { headers })).json();
    expect(metrics.models).toMatchObject([{ engine: "ollama", loaded: true, vramBytes: 16777216, ready: true },
      { engine: "vllm", healthy: true, ready: true }]);
    expect(await checkWorkers(settings)).toMatchObject([
      { ok: true, checks: { json: true, sse: true } },
      { ok: true, checks: { json: true, sse: true, "sse-tools": true } },
    ]);
    expect(a.paths).toContain("/worker/api/ps");
    expect(b.paths).toContain("/worker/health");
  } finally { await router.close(); await a.server.stop(true); await b.server.stop(true); }
});

test("콜드 모델과 관측 불가를 구분하고 warmOnly, 비정상 vLLM, 스트림 금지를 시행한다", async () => {
  const a = worker("ollama", "cold:latest", { cold: true });
  const b = worker("vllm", "sick", { health: 503 });
  const c = worker("ollama", "unknown", { psError: true });
  const router = startRouter({ port: 0, token, models: [{ ...a.model, warmOnly: true }, b.model,
    { ...c.model, id: "unknown", streaming: false }], aliases: { chat: ["vllm", "unknown"] } });
  try {
    expect((await chat(router, "ollama")).status).toBe(503);
    expect((await chat(router, "chat")).status).toBe(200);
    expect((await chat(router, "unknown", { stream: true })).status).toBe(400);
    expect([...a.calls, ...b.calls]).toHaveLength(0);
    const data = await (await fetch(new URL("/metrics", router.server.url), { headers })).json();
    expect(data.models).toMatchObject([{ loaded: false, ready: false }, { healthy: false, ready: false },
      { loaded: null, vramBytes: null, ready: true }]);
  } finally { await router.close(); await Promise.all([a,b,c].map(w => w.server.stop(true))); }
});

test("라우터와 서빙 설정의 경계, 런타임 플래그와 장치 참조 검증", () => {
  const dir = mkdtempSync(join(tmpdir(), "remora-runtime-"));
  try {
    const tokenFile = join(dir, "key"); writeFileSync(tokenFile, token, { mode: 0o600 });
    const model = { id: "a", baseUrl: "https://mock.invalid/v1", runtime: "ollama", warmOnly: true, tools: true };
    const data = { tokenFile, models: [model] };
    expect(routerSettings(data).models[0]).toMatchObject(model);
    for (const bad of [{ runtime: "other" }, { runtime: "vllm" }, { tools: 1 }, { baseUrl: "https://mock.invalid/" }])
      expect(() => routerSettings({ ...data, models: [{ ...model, ...bad }] })).toThrow();
    const serving = { ...data, allocations: { gpu1: 1 }, models: [{ ...model, allocation: "gpu1" }] };
    expect(configure(serving).models[0].allocation).toBe("gpu1");
    expect(() => routerSettings(serving)).toThrow();
    expect(() => configure({ ...serving, allocations: {} })).toThrow();
    expect(() => configure({ ...serving, allocations: { gpu1: 0 } })).toThrow();
  } finally { rmSync(dir, { recursive: true, force: true }); }
});

test("check CLI는 임시 설정의 모의 워커를 검사하고 실패를 종료 코드로 전달한다", async () => {
  const dir = mkdtempSync(join(tmpdir(), "remora-check-"));
  const a = worker("vllm", "fixture", { tools: true });
  const tokenFile = join(dir, "token"), keyFile = join(dir, "worker-key"), config = join(dir, "models.json");
  try {
    writeFileSync(tokenFile, token, { mode: 0o600 });
    writeFileSync(keyFile, "fixture-key", { mode: 0o600 });
    for (const wire of ["fixture", "missing"]) {
      writeFileSync(config, JSON.stringify({ tokenFile, models: [{ id: "local", upstreamModel: wire,
        runtime: "vllm", tools: true, baseUrl: a.model.baseUrl, keyFile }] }));
      const child = Bun.spawn([process.execPath, "--no-env-file", join(import.meta.dir, "src/check.ts"), config], {
        cwd: dir, env: { HOME: dir, PATH: dirname(process.execPath) + ":/usr/bin:/bin" }, stdout: "pipe", stderr: "pipe",
      });
      const [code, stdout, stderr] = await Promise.all([child.exited, child.stdout.text(), child.stderr.text()]);
      const ok = wire === "fixture";
      expect(code).toBe(ok ? 0 : 1);
      expect(JSON.parse(stdout)).toEqual({ model: "local", runtime: "vllm", checks: { json: ok, sse: ok, "sse-tools": ok }, ok });
      expect(stderr).toBe("");
    }
  } finally { await a.server.stop(true); rmSync(dir, { recursive: true, force: true }); }
});
