import { startRouter } from "./src/router.ts";

// Fixed output and synthetic prices make routing and accounting reproducible offline.
export function startSandbox({ token, primaryStatus = 200, truncate = false, record, recordRequest }) {
  const mocks = [];
  function provider(id, status, inputMicroUsd, outputMicroUsd) {
    const key = crypto.randomUUID();
    const model = id + "-chat";
    const server = Bun.serve({
      hostname: "127.0.0.1", port: 0,
      async fetch(req) {
        if (req.headers.get("authorization") !== "Bearer " + key) return new Response(null, { status: 401 });
        if (req.method === "GET" && new URL(req.url).pathname === "/v1/models") return Response.json({ data: [{ id: model }] });
        if (req.method !== "POST" || new URL(req.url).pathname !== "/v1/chat/completions")
          return new Response(null, { status: 404 });
        const body = await req.json();
        if (body.model !== model) return new Response(null, { status: 404 });
        if (status !== 200) return new Response("private upstream diagnostic", { status });
        const base = { id: "chatcmpl-" + crypto.randomUUID(), created: Math.floor(Date.now() / 1000), model };
        const usage = { prompt_tokens: 8, completion_tokens: 2, total_tokens: 10 };
        const tool = body.tools?.[0]?.function?.name;
        const message = tool ? { role: "assistant", content: null, tool_calls: [{
          id: "call_mock", type: "function", function: { name: tool, arguments: "{}" },
        }] } : { role: "assistant", content: "모의 응답" };
        const finish_reason = tool ? "tool_calls" : "stop";
        if (!body.stream) return Response.json({ ...base, object: "chat.completion", usage,
          choices: [{ index: 0, message, finish_reason }] });
        const delta = tool ? { ...message, tool_calls: [{ ...message.tool_calls[0], index: 0 }] } : message;
        const frames = [{ choices: [{ index: 0, delta, finish_reason: null }] },
          { choices: [{ index: 0, delta: {}, finish_reason }] }];
        if (body.stream_options?.include_usage) frames.push({ choices: [], usage });
        const events = frames.map(frame => "data: " + JSON.stringify({
          ...base, object: "chat.completion.chunk", ...frame,
        }) + "\n\n");
        if (!truncate) events.push("data: [DONE]\n\n");
        return new Response(events.join(""), { headers: { "Content-Type": "text/event-stream" } });
      },
    });
    mocks.push(server);
    return { id: id + "/chat", provider: id, upstreamModel: model, key, baseUrl: server.url.origin + "/v1",
      parallel: 2, queue: 2, queueMs: 1000, timeoutMs: 10000, inputMicroUsd, outputMicroUsd };
  }
  if (typeof token !== "string" || token.length < 24) throw new Error("A local gateway key is required");
  const first = provider("mock-a", primaryStatus, 1, 2);
  const second = provider("mock-b", 200, 2, 3);
  const app = startRouter({ token, port: 0, models: [first, second], aliases: { chat: [first.id, second.id] } }, { record, recordRequest });
  return { url: app.server.url, async close() { await app.close(); await Promise.all(mocks.map(s => s.stop(true))); } };
}

if (import.meta.main) {
  const demo = process.argv.includes("--demo");
  const token = demo ? crypto.randomUUID() : (process.env.REMORA_TOKEN ?? process.env.GATEWAY_DEMO_TOKEN);
  if (!token || token.length < 24) {
    console.error("REMORA_TOKEN에 24자 이상의 로컬 키를 지정하세요.");
    process.exit(2);
  }
  const sandbox = startSandbox({ token, primaryStatus: process.argv.includes("--fail-primary") ? 503 : 200,
    record: event => console.log(JSON.stringify(event)) });
  if (demo) {
    try {
      console.log("Remora by Manta · 로컬 데모");
      const res = await fetch(new URL("/v1/chat/completions", sandbox.url), {
        method: "POST", headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
        body: JSON.stringify({ model: "chat", messages: [{ role: "user", content: "게이트웨이 연결 확인" }] }),
      });
      if (!res.ok) throw new Error("모의 요청 실패 (HTTP " + res.status + ")");
      const data = await res.json();
      console.log("응답 모델 · " + data.model);
    } finally {
      await sandbox.close();
    }
  } else {
    console.log(sandbox.url.origin + "/v1");
    for (const signal of ["SIGINT", "SIGTERM"]) process.once(signal, () => sandbox.close());
  }
}
