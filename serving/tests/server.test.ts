import { expect, test } from "bun:test";
import { start } from "../src/server";
import { Slots } from "../src/slots";
import type { Model } from "../src/config";

const model: Model = {
  id: "fixture",
  baseUrl: "",
  key: "provider-only",
  parallel: 1,
  queue: 2,
  timeoutMs: 3000,
  queueMs: 1000,
};
const token = crypto.randomUUID();
const headers = { Authorization: "Bearer " + token, "content-type": "application/json" };

test("FIFO admission, bounded waiting, cancellation and expiry release exactly one slot", async () => {
  const slots = new Slots(model);
  const signal = new AbortController().signal;
  expect(await slots.enter(signal)).toBe("admitted");
  const first = slots.enter(signal);
  const abort = new AbortController();
  const second = slots.enter(abort.signal);
  expect(await slots.enter(signal)).toBe("full");
  abort.abort();
  expect(await second).toBe("cancelled");
  const last = slots.enter(signal);
  slots.leave();
  expect(await first).toBe("admitted");
  expect(slots.waiting.size).toBe(1);
  slots.leave();
  expect(await last).toBe("admitted");
  slots.leave();
  expect(slots.active).toBe(0);
  const expiring = new Slots({ ...model, queueMs: 5 });
  await expiring.enter(signal);
  expect(await expiring.enter(signal)).toBe("expired");
  expect(expiring.waiting.size).toBe(0);
  expiring.leave();
});

test("auth, exact routing, tool streaming, held slots, isolation and sanitized failures", async () => {
  const started = Promise.withResolvers<void>();
  const finish = Promise.withResolvers<void>();
  const calls: unknown[] = [];
  const upstream = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(req) {
      if (req.headers.get("authorization") !== "Bearer provider-only") return new Response("bad", { status: 401 });
      if (req.method === "GET") return Response.json({ data: [{ id: "fixture" }, { id: "second" }] });
      const body = (await req.json()) as { stream: boolean; model: string };
      calls.push(body);
      if (body.stream)
        return new Response(
          new ReadableStream({
            async start(out) {
              out.enqueue(new TextEncoder().encode("data: first\n\n"));
              started.resolve();
              await finish.promise;
              out.enqueue(new TextEncoder().encode("data: [DONE]\n\n"));
              out.close();
            },
          }),
          { headers: { "content-type": "text/event-stream; charset=utf-8" } },
        );
      if (body.model === "second") return Response.json({ choices: [{ message: { content: "done" } }] });
      return new Response("private diagnostic", { status: 503 });
    },
  });
  const primary = { ...model, baseUrl: upstream.url.origin + "/v1", queue: 0, timeoutMs: 30000 };
  const app = start({ port: 0, token, models: [primary, { ...primary, id: "second" }] });
  const url = app.server.url.origin;
  const chat = (body: object) =>
    fetch(url + "/v1/chat/completions", { method: "POST", headers, body: JSON.stringify(body) });
  const request = {
    model: "fixture",
    messages: [{ role: "user", content: "private prompt" }],
    tools: [{ type: "function" }],
  };
  try {
    expect((await fetch(url + "/v1/models")).status).toBe(401);
    expect((await fetch(url + "/v1/models", { headers })).status).toBe(200);
    expect((await chat({ ...request, model: "typo" })).status).toBe(404);
    expect(calls.length).toBe(0);
    const streaming = chat({ ...request, stream: true });
    await started.promise;
    const response = await streaming;
    const reader = response.body!.getReader();
    expect(new TextDecoder().decode((await reader.read()).value)).toBe("data: first\n\n");
    expect((await chat(request)).status).toBe(429);
    expect((await chat({ ...request, model: "second" })).status).toBe(200);
    finish.resolve();
    expect(new TextDecoder().decode((await reader.read()).value)).toBe("data: [DONE]\n\n");
    expect((await reader.read()).done).toBe(true);
    const failure = await chat(request);
    expect(failure.status).toBe(503);
    expect(await failure.text()).not.toContain("private diagnostic");
    expect(calls).toHaveLength(3);
    expect(calls[0]).toEqual({ ...request, stream: true });
    const report = (await (await fetch(url + "/metrics", { headers })).json()) as { models: unknown[] };
    expect(report.models[0]).toMatchObject({ ready: true, active: 0, completed: 1, rejected: 1, failed: 1 });
    expect(JSON.stringify(report)).not.toContain("private");
    expect(JSON.stringify(report)).not.toContain(model.key);
  } finally {
    finish.resolve();
    await app.close();
    await upstream.stop(true);
  }
}, 45000);

test("a timed-out generation returns its slot", async () => {
  const upstream = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(req) {
      if (req.method === "GET") return Response.json({ data: [{ id: "fixture" }] });
      await Bun.sleep(250);
      return Response.json({});
    },
  });
  const app = start({ port: 0, token, models: [{ ...model, baseUrl: upstream.url.origin, timeoutMs: 30 }] });
  try {
    const url = app.server.url.origin;
    const response = await fetch(url + "/v1/chat/completions", {
      method: "POST",
      headers,
      body: JSON.stringify({ model: "fixture", messages: [{}] }),
    });
    expect(response.status).toBe(504);
    const metrics = (await (await fetch(url + "/metrics", { headers })).json()) as { models: unknown[] };
    expect(metrics.models[0]).toMatchObject({ active: 0, timedOut: 1, failed: 0 });
  } finally {
    await app.close();
    await upstream.stop(true);
  }
});

test("disconnect after the first SSE frame aborts generation and releases capacity", async () => {
  const cancelled = Promise.withResolvers<void>();
  const upstream = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    idleTimeout: 0,
    fetch(req) {
      if (req.method === "GET") return Response.json({ data: [{ id: "fixture" }] });
      req.signal.addEventListener("abort", () => cancelled.resolve(), { once: true });
      return new Response(
        new ReadableStream({
          start(controller) {
            controller.enqueue(new TextEncoder().encode("data: frame\n\n"));
          },
          cancel() {
            cancelled.resolve();
          },
        }),
        { headers: { "content-type": "text/event-stream" } },
      );
    },
  });
  const app = start({ port: 0, token, models: [{ ...model, baseUrl: upstream.url.origin, timeoutMs: 30000 }] });
  try {
    const controller = new AbortController();
    const url = app.server.url.origin;
    const result = await fetch(url + "/v1/chat/completions", {
      method: "POST",
      headers,
      signal: controller.signal,
      body: JSON.stringify({ model: "fixture", messages: [{}], stream: true }),
    });
    await result.body!.getReader().read();
    controller.abort();
    await cancelled.promise;
    const metrics = (await (await fetch(url + "/metrics", { headers })).json()) as { models: unknown[] };
    expect(metrics.models[0]).toMatchObject({ cancelled: 1, active: 0, completed: 0, timedOut: 0 });
  } finally {
    await app.close();
    await upstream.stop(true);
  }
}, 10000);
