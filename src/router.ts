import { configure, remoteModel, type Settings } from "./config";
import { Route, listen } from "./http";
import type { Telemetry } from "./routing";

const endpointOnly = "Remora에는 baseUrl을 등록하세요. 로컬 GGUF 엔진은 Manta Serve에서 실행하세요.";

export function routerSettings(data: Record<string, unknown>) {
  if (data.llamaServer !== undefined || (Array.isArray(data.models) && data.models.some(m => m?.gguf !== undefined)))
    throw new Error(endpointOnly);
  if (data.allocations !== undefined || (Array.isArray(data.models) && data.models.some(m => m?.allocation !== undefined)))
    throw new Error("GPU allocations belong to the serving backend");
  return configure(data, 0, (model, item) => remoteModel(model, item.baseUrl, Number(data.port ?? 0)));
}

export function startRouter(settings: Settings, sinks: Telemetry = {}) {
  if (settings.models.some(model => "local" in model && model.local)) throw new Error(endpointOnly);
  const routes = new Map(settings.models.map(model => [model.id, new Route(model)]));
  const server = listen(settings, routes, sinks, "remora");
  return { server, close: () => server.stop(true) };
}

if (import.meta.main) {
  let settings: Settings;
  try {
    settings = routerSettings(await Bun.file(process.argv[2]).json());
  } catch (err) {
    // Parse and filesystem errors can include raw configuration text.
    console.error(err instanceof Error && err.message === endpointOnly ? endpointOnly :
      "Remora 설정을 확인하세요. port, tokenFile과 모델별 baseUrl이 필요합니다.");
    process.exit(2);
  }
  const app = startRouter(settings, {
    record: event => console.log(JSON.stringify(event)),
    recordRequest: event => console.log(JSON.stringify(event)),
  });
  console.log("Remora", app.server.url.origin);
  for (const signal of ["SIGINT", "SIGTERM"] as const) process.once(signal, () => app.close());
}
