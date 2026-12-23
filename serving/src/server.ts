import { homedir } from "node:os";
import { join } from "node:path";
import { configure, type Settings } from "./config";
import { Capacity } from "../../src/slots";
import { launch } from "./engine";
import { Route, listen } from "../../src/http";
import type { Telemetry } from "./routing";
export { Route, createHandler } from "../../src/http";

export function start(settings: Settings, sinks: Telemetry = {}) {
  const pools = new Map(Object.entries(settings.allocations ?? {}).map(([id, limit]) => [id, new Capacity(limit)]));
  const routes = new Map(settings.models.map(model => {
    let allocation;
    if (model.allocation !== undefined) {
      const capacity = pools.get(model.allocation);
      if (!capacity) throw new Error("Unknown allocation");
      allocation = { id: model.allocation, capacity };
    }
    return [model.id, new Route(model, undefined, allocation)] as const;
  }));
  const server = listen(settings, routes, sinks, "manta-serve");
  const engines = [...routes.values()].map(route => {
    const engine = launch(route.model);
    route.engine = engine;
    return engine;
  });
  return {
    server,
    async close() {
      await server.stop(true);
      await Promise.all(engines.map(engine => engine?.stop()));
    },
  };
}

if (import.meta.main) {
  const path =
    process.argv[2] ?? join(process.env.XDG_CONFIG_HOME || join(homedir(), ".config"), "manta-serve/config.json");
  let settings: Settings;
  try {
    settings = configure(await Bun.file(path).json());
  } catch {
    console.error("Manta Serve 설정과 키 파일 경로를 확인하세요.");
    process.exit(2);
  }
  const app = start(settings, {
    record: event => console.log(JSON.stringify(event)),
    recordRequest: event => console.log(JSON.stringify(event)),
  });
  console.log("Manta Serve", app.server.url.origin);
  for (const signal of ["SIGINT", "SIGTERM"] as const)
    process.once(signal, async () => {
      await app.close();
      process.exit(0);
    });
}
