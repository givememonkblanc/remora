// Compatibility entry point for callers of the original sandbox API.
import { createHandler, Route } from "./src/http.ts";

export function gatewayHandler({ token, routes, record, recordRequest }) {
  if (typeof token !== "string" || token.length < 24) throw new Error("A local gateway key is required");
  const targets = new Map();
  const aliases = new Map();
  for (const [alias, providers] of routes) {
    aliases.set(alias, providers.map(provider => {
      if (!targets.has(provider)) {
        targets.set(provider, new Route({
          id: provider.id, provider: provider.id, upstreamModel: provider.model, baseUrl: new URL(provider.url).origin,
          key: provider.key, parallel: 256, queue: 0, queueMs: 1000, timeoutMs: 10000,
          inputMicroUsd: provider.inputMicroUsd, outputMicroUsd: provider.outputMicroUsd,
        }, provider.url.toString()));
      }
      return targets.get(provider);
    }));
  }
  return createHandler(token, new Map(), aliases, { record, recordRequest });
}

export function startGateway(options) {
  return Bun.serve({ hostname: "127.0.0.1", port: 0, maxRequestBodySize: 1024 * 1024,
    fetch: gatewayHandler(options), error: () => Response.json({ error: { code: "internal_error" } }, { status: 500 }),
  });
}
