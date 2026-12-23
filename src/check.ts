import { routerSettings, startRouter } from "./router";
import type { Settings } from "./config";
import type { Sample } from "../../llmops/src/telemetry/events";

export async function checkWorkers(settings: Settings) {
  let sample: Sample | undefined;
  const router = startRouter({ ...settings, port: 0 }, { recordRequest: result => { sample = result; } });
  const results = [];
  try {
    for (const model of settings.models) {
      const checks: Record<string, boolean> = {};
      const probes = ["json"];
      if (model.streaming !== false) probes.push("sse");
      if (model.tools) probes.push(model.streaming === false ? "json-tools" : "sse-tools");
      for (const probe of probes) {
        const stream = probe.startsWith("sse"), tools = probe.endsWith("-tools");
        const trace = crypto.randomUUID();
        try {
          const response = await fetch(new URL("/v1/chat/completions", router.server.url), {
            method: "POST", redirect: "error", signal: AbortSignal.timeout(model.timeoutMs + model.queueMs + 5000),
            headers: { Authorization: "Bearer " + settings.token, "Content-Type": "application/json", "X-Trace-Id": trace },
            body: JSON.stringify({
              model: model.id, stream, max_tokens: 64,
              messages: [{ role: "user", content: tools ? "Call remora_ping with no arguments." : "Reply with OK." }],
              ...(tools ? { tools: [{ type: "function", function: {
                name: "remora_ping", parameters: { type: "object", properties: {} },
              } }] } : {}),
            }),
          });
          if (response.body) for await (const _chunk of response.body) { /* consume to EOF */ }
          checks[probe] = response.ok && sample?.trace === trace && sample.result === "ok" &&
            (!tools || (sample.calls === 1 && sample.finish === "tool_calls"));
        } catch { checks[probe] = false; }
      }
      results.push({ model: model.id, runtime: model.runtime ?? "openai", checks, ok: Object.values(checks).every(Boolean) });
    }
  } finally {
    await router.close();
  }
  return results;
}

if (import.meta.main) {
  try {
    const results = await checkWorkers(routerSettings(await Bun.file(process.argv[2]).json()));
    for (const result of results) console.log(JSON.stringify(result));
    if (results.some(result => !result.ok)) process.exitCode = 1;
  } catch {
    console.error("Remora 워커 검사 설정을 확인하세요.");
    process.exitCode = 2;
  }
}
