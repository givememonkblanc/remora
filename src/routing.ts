import { Meter } from "../../llmops/src/telemetry/meter";
import type { Sample } from "../../llmops/src/telemetry/events";
import type { Model } from "./config";

export interface Target {
  model: Model;
  allocation?: { id: string };
  chat(req: Request, body: Record<string, unknown>, trace: string, retryable?: () => void): Promise<Response>;
}

interface Attempt {
  requestId?: string;
  at: number;
  outcome: string;
  trace: string;
  alias: string;
  model: string;
  provider: string;
  runtime?: Model["runtime"];
  allocation?: string;
  attempt: number;
  http: number;
  result: string;
  attemptMs: number;
  elapsedMs: number;
  input: number | null;
  output: number | null;
  estimatedMicroUsd: number | null;
}

export interface Telemetry {
  record?: (event: Attempt) => void;
  recordRequest?: (event: Sample) => void;
}

function save<T>(sink: ((event: T) => void) | undefined, event: T) {
  try { sink?.(event); } catch { console.error("Telemetry write failed"); }
}

export async function dispatch(req: Request, body: Record<string, unknown>, trace: string,
  targets: Target[], sinks: Telemetry) {
  const at = Date.now();
  const start = performance.now();
  const elapsed = () => Math.round(performance.now() - start);
  for (const [index, target] of targets.entries()) {
    const attempt = performance.now();
    const model = target.model;
    const wireModel = model.upstreamModel ?? model.id;
    let eligible = false;
    const res = await target.chat(req, { ...body, model: wireModel }, trace, () => { eligible = true; });
    const retry = eligible && index + 1 < targets.length && !req.signal.aborted;
    const streaming = body.stream === true;
    const meter = new Meter(streaming, elapsed);
    let settled = false;
    function finish(result: string) {
      if (settled) return;
      settled = true;
      const input = meter.input !== undefined && meter.input >= 0 ? meter.input : null;
      const output = meter.output !== undefined && meter.output >= 0 ? meter.output : null;
      const cost = input !== null && output !== null && model.inputMicroUsd !== undefined && model.outputMicroUsd !== undefined
        ? input * model.inputMicroUsd + output * model.outputMicroUsd : null;
      const ms = elapsed();
      save(sinks.record, { trace, at, requestId: req.headers.get("x-remora-request-id")?.toLowerCase(),
        outcome: result === "ok" ? meter.result() : result, alias: body.model as string, provider: model.provider ?? model.id, runtime: model.runtime, model: wireModel,
        allocation: target.allocation?.id, attempt: index + 1, http: res.status, result, attemptMs: Math.round(performance.now() - attempt),
        elapsedMs: ms, input, output, estimatedMicroUsd: cost });
      if (!retry) save(sinks.recordRequest, { trace, at, phase: "model", model: body.model as string,
        http: res.status, ms, result: result === "ok" ? meter.result() : result, input: input ?? undefined,
        output: output ?? undefined, firstMs: meter.firstMs, finish: meter.finish, calls: meter.calls.size,
        available: Array.isArray(body.tools) ? body.tools.length : 0 });
    }
    if (!res.ok || !res.body) {
      finish(req.signal.aborted ? "cancelled" : "upstream_error");
      if (!retry) return res;
      await res.body?.cancel();
      continue;
    }
    if (!streaming) {
      try {
        const bytes = new Uint8Array(await res.arrayBuffer());
        const data = JSON.parse(new TextDecoder().decode(bytes));
        if (!Array.isArray(data?.choices) || data.error) throw new Error("Invalid completion");
        meter.feed(bytes);
        meter.feed();
        finish("ok");
        return new Response(bytes, { headers: res.headers });
      } catch {
        finish(req.signal.aborted ? "cancelled" : "invalid_response");
        return Response.json({ error: { type: "serving_error", code: "invalid_response", message: "invalid_response" } },
          { status: req.signal.aborted ? 499 : 502, headers: { "X-Trace-Id": trace, "Cache-Control": "no-store", "X-Remora-Fallback": "stop" } });
      }
    }
    const reader = res.body.getReader();
    // Once the response starts, the request belongs to this target until EOF or cancellation.
    const output = new ReadableStream<Uint8Array>({
      async pull(out) {
        try {
          const chunk = await reader.read();
          if (chunk.done) {
            meter.feed();
            if (!meter.done || meter.invalid) throw new Error("Incomplete stream");
            finish("ok");
            out.close();
          } else {
            meter.feed(chunk.value);
            if (meter.invalid) throw new Error("Invalid stream");
            out.enqueue(chunk.value);
          }
        } catch {
          finish(req.signal.aborted ? "cancelled" : "interrupted");
          out.error(new Error("Upstream interrupted"));
          await reader.cancel().catch(() => {});
        }
      },
      cancel() { finish("cancelled"); return reader.cancel().catch(() => {}); },
    });
    return new Response(output, { headers: res.headers });
  }
  throw new Error("Empty model alias");
}
