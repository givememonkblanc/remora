import { timingSafeEqual } from "node:crypto";
import type { Model, Settings } from "./config";
import { inspect, compatible } from "./runtime";
import { Slots, Capacity } from "./slots";
import { dispatch, type Telemetry } from "./routing";

function error(status: number, code: string, trace?: string, allowFallback = false) {
  return Response.json(
    { error: { message: code, type: "serving_error", code } },
    {
      status,
      headers: {
        "Cache-Control": "no-store",
        ...(!allowFallback ? { "X-Remora-Fallback": "stop" } : {}),
        ...(trace ? { "X-Trace-Id": trace } : {}),
        ...(status === 429 ? { "Retry-After": "1" } : {}),
      },
    },
  );
}

export class Route {
  slots: Slots;
  engine?: { running(): boolean };
  totals = { received: 0, completed: 0, failed: 0, rejected: 0, cancelled: 0, timedOut: 0, waitMs: 0 };
  private probe?: { until: number; value: ReturnType<typeof inspect> };
  constructor(readonly model: Model, private endpoint = model.baseUrl + "/chat/completions",
    readonly allocation?: { id: string; capacity: Capacity }) {
    this.slots = new Slots(model, allocation?.capacity);
  }

  private headers() {
    const headers = new Headers({ "Content-Type": "application/json" });
    if (this.model.key) headers.set("Authorization", "Bearer " + this.model.key);
    return headers;
  }

  private inspect() {
    const now = performance.now();
    if (!this.probe || this.probe.until <= now)
      this.probe = { until: now + 3000, value: inspect(this.model) };
    return this.probe.value;
  }

  async status() {
    const probe = await this.inspect();
    const pool = this.allocation?.capacity;
    return {
      ...probe,
      id: this.model.id,
      engine: this.engine ? "llama.cpp" : this.model.runtime ?? "openai",
      tools: this.model.tools, streaming: this.model.streaming, warmOnly: this.model.warmOnly,
      ready: probe.ready && (this.engine?.running() ?? true) && this.slots.capacity.available,
      ...(pool ? { allocation: this.allocation!.id, allocationActive: pool.active,
        allocationLimit: pool.limit, allocationAvailable: pool.available } : {}),
      active: this.slots.active,
      parallel: this.model.parallel,
      waiting: this.slots.waiting.size,
      queue: this.model.queue,
      ...this.totals,
    };
  }

  async chat(req: Request, body: Record<string, unknown>, trace: string, retryable?: () => void) {
    this.totals.received++;
    const arrival = performance.now();
    if (this.slots.capacity.available && (this.model.runtime === "vllm" || this.model.runtime === "ollama")) {
      const state = await this.inspect();
      if (!state.ready && !req.signal.aborted) {
        this.totals.rejected++;
        retryable?.();
        return error(503, "runtime_unavailable", trace, true);
      }
    }
    const admission = await this.slots.enter(req.signal);
    this.totals.waitMs += Math.round(performance.now() - arrival);
    if (admission !== "admitted") {
      if (admission === "cancelled") this.totals.cancelled++;
      else { this.totals.rejected++; retryable?.(); }
      if (admission === "unavailable") return error(503, "allocation_unavailable", trace, true);
      return error(admission === "cancelled" ? 499 : 429, "queue_" + admission, trace, admission !== "cancelled");
    }
    const controller = new AbortController();
    let settled = false;
    const end = (result: "completed" | "cancelled" | "failed" | "timedOut") => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      req.signal.removeEventListener("abort", cancel);
      this.totals[result]++;
      if (result !== "completed") controller.abort();
      this.slots.leave();
    };
    const cancel = () => end("cancelled");
    const timer = setTimeout(() => end("timedOut"), this.model.timeoutMs);
    req.signal.addEventListener("abort", cancel, { once: true });
    if (req.signal.aborted) {
      cancel();
      return error(499, "cancelled", trace);
    }
    try {
      if (this.engine && !this.engine.running()) {
        end("failed");
        retryable?.();
        return error(503, "engine_unavailable", trace, true);
      }
      const headers = this.headers();
      if (retryable && !req.headers.has("x-remora-request-id")) headers.set("X-Trace-Id", trace);
      const upstream = await fetch(this.endpoint, {
        method: "POST",
        headers,
        body: JSON.stringify(body),
        signal: controller.signal,
        redirect: "error",
      });
      if (!upstream.ok || !upstream.body) {
        if (upstream.status === 503 && upstream.headers.get("X-Remora-Allocation-State") === "unavailable")
          this.allocation?.capacity.disable();
        const eligible = [429, 502, 503, 504].includes(upstream.status) && upstream.headers.get("X-Remora-Fallback") !== "stop";
        if (eligible) retryable?.();
        end("failed");
        return error(upstream.status >= 400 ? upstream.status : 502, "upstream_error", trace, eligible);
      }
      const type = upstream.headers.get("content-type")?.split(";")[0]?.trim().toLowerCase();
      if (type !== (body.stream ? "text/event-stream" : "application/json")) {
        end("failed");
        return error(502, "unexpected_response_type", trace);
      }
      const reader = upstream.body.getReader();
      // A generation slot is occupied through the last byte, including streaming tool calls.
      const output = new ReadableStream<Uint8Array>({
        async pull(stream) {
          try {
            const chunk = await reader.read();
            if (chunk.done) {
              end("completed");
              stream.close();
            } else stream.enqueue(chunk.value);
          } catch {
            end("failed");
            stream.error(new Error("Generation interrupted"));
          }
        },
        cancel() {
          cancel();
          return reader.cancel().catch(() => {});
        },
      });
      return new Response(output, {
        headers: {
          "Content-Type": type,
          "Cache-Control": "no-store",
          "X-Trace-Id": trace,
        },
      });
    } catch {
      const interrupted = controller.signal.aborted;
      end("failed");
      if (req.signal.aborted) return error(499, "cancelled", trace);
      return interrupted ? error(504, "generation_timeout", trace) : error(502, "engine_unavailable", trace);
    }
  }
}

export function createHandler(token: string, routes: Map<string, Route>, aliases: Map<string, Route[]>, sinks: Telemetry, owner = "remora") {
  const bearer = Buffer.from("Bearer " + token);
  return async (req: Request) => {
    const url = new URL(req.url);
    if (
      !["127.0.0.1", "localhost"].includes(url.hostname) ||
      (req.headers.has("origin") && req.headers.get("origin") !== url.origin)
    )
      return error(403, "forbidden");
    if (req.method === "GET" && url.pathname === "/healthz") return Response.json({ status: "ok" });
    const auth = Buffer.from(req.headers.get("authorization") ?? "");
    if (auth.length !== bearer.length || !timingSafeEqual(auth, bearer)) return error(401, "unauthorized");
    if (req.method === "GET" && url.pathname === "/v1/models") {
      const data = [...aliases.keys(), ...routes.keys()].map((id) => ({ id, object: "model", owned_by: owner }));
      return Response.json({ object: "list", data });
    }
    if (req.method === "GET" && url.pathname === "/metrics") {
      const models = await Promise.all([...routes.values()].map((route) => route.status()));
      return Response.json({ models }, { headers: { "Cache-Control": "no-store" } });
    }
    if (req.method !== "POST" || url.pathname !== "/v1/chat/completions") return error(404, "unknown_route");
    const trace = req.headers.get("x-trace-id") ?? crypto.randomUUID();
    if (!/^[a-f\d]{8}-(?:[a-f\d]{4}-){3}[a-f\d]{12}$/i.test(trace)) return error(400, "invalid_trace");
    const requestId = req.headers.get("x-remora-request-id");
    if (requestId !== null && !/^[a-f\d]{8}-(?:[a-f\d]{4}-){3}[a-f\d]{12}$/i.test(requestId))
      return error(400, "invalid_request_id", trace);
    const body = (await req.json().catch(() => null)) as Record<string, unknown> | null;
    if (
      !body ||
      typeof body.model !== "string" ||
      !Array.isArray(body.messages) ||
      !body.messages.length ||
      (body.stream !== undefined && typeof body.stream !== "boolean")
    )
      return error(400, "invalid_request", trace);
    const targets = aliases.get(body.model);
    if (targets) {
      const candidates = targets.filter(route => compatible(route.model, body));
      if (!candidates.length) return error(400, "unsupported_capability", trace);
      return dispatch(req, body, trace.toLowerCase(), candidates, sinks);
    }
    const route = routes.get(body.model);
    if (!route) return error(404, "model_not_found", trace);
    if (!compatible(route.model, body)) return error(400, "unsupported_capability", trace);
    if (requestId || owner === "remora" || route.model.provider || route.model.inputMicroUsd !== undefined || route.model.outputMicroUsd !== undefined)
      return dispatch(req, body, trace.toLowerCase(), [route], sinks);
    return route.chat(req, route.model.upstreamModel ? { ...body, model: route.model.upstreamModel } : body, trace);
  };
}

export function listen(settings: Settings, routes: Map<string, Route>, sinks: Telemetry, owner: string) {
  const aliases = new Map(Object.entries(settings.aliases ?? {}).map(([alias, ids]) =>
    [alias, ids.map(id => routes.get(id)!)]));
  return Bun.serve({
    hostname: "127.0.0.1", port: settings.port, idleTimeout: 0, maxRequestBodySize: 16 * 1024 * 1024,
    error: () => error(500, "internal_error"),
    fetch: createHandler(settings.token, routes, aliases, sinks, owner),
  });
}
