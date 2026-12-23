import type { Model } from "./config";

export function compatible(model: Model, body: Record<string, unknown>) {
  // Untyped, pre-existing providers retain passthrough. A named worker must opt in to tools.
  const usesTools = (Array.isArray(body.tools) && body.tools.length > 0) ||
    (body.tool_choice != null && body.tool_choice !== "none") ||
    (body.function_call != null && body.function_call !== "none") ||
    (Array.isArray(body.functions) && body.functions.length > 0) ||
    (Array.isArray(body.messages) && body.messages.some(m => m?.role === "tool" || m?.role === "function" ||
      m?.tool_calls?.length || m?.function_call));
  return !(body.stream && model.streaming === false) &&
    (!usesTools || (model.tools ?? (model.runtime !== "vllm" && model.runtime !== "ollama")));
}

export async function inspect(model: Model) {
  const wire = model.upstreamModel ?? model.id;
  const signal = AbortSignal.timeout(2500);
  const get = (url: string) => fetch(url, {
    signal, redirect: "error", headers: model.key ? { Authorization: "Bearer " + model.key } : {},
  });
  async function json(url: string) {
    const res = await get(url);
    if (!res.ok) { await res.body?.cancel(); throw new Error("Probe unavailable"); }
    return res.json();
  }
  const listed = json(model.baseUrl + "/models").then(
    (data: {data?: {id: string}[]}) => Array.isArray(data?.data) && data.data.some(m => m?.id === wire)
  ).catch(() => false);
  const root = model.baseUrl.slice(0, -3);
  let healthy: boolean | null = null, loaded: boolean | null = null, vramBytes: number | null = null;
  try {
    if (model.runtime === "vllm") {
      const res = await get(root + "/health");
      healthy = res.ok;
      await res.body?.cancel();
    } else if (model.runtime === "ollama") {
      const data = await json(root + "/api/ps") as {models?: {name: string; model: string; size_vram?: number}[]};
      if (Array.isArray(data?.models)) {
        const entry = data.models.find(m => m?.name === wire || m?.model === wire);
        loaded = !!entry;
        if (entry?.size_vram !== undefined && Number.isSafeInteger(entry.size_vram) && entry.size_vram >= 0)
          vramBytes = entry.size_vram;
      }
    }
  } catch { /* An unavailable auxiliary probe yields unknown measurements. */ }
  const modelListed = await listed;
  return { modelListed, healthy, loaded, vramBytes,
    ready: modelListed && (model.runtime !== "vllm" || healthy === true) && (!model.warmOnly || loaded === true) };
}
