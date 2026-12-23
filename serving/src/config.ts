import { configure as readSettings, file, integer, remoteModel, type Model as Endpoint, type Settings as RouterSettings } from "../../src/config";

export interface Model extends Endpoint {
  allocation?: string;
  local?: { executable: string; file: string; port: number; keyFile: string; context: number; threads: number };
}
export interface Settings extends RouterSettings<Model> {
  allocations?: Record<string, number>;
}

export function configure(data: Record<string, unknown>): Settings {
  const raw = data.allocations ?? {};
  if (typeof raw !== "object" || Array.isArray(raw)) throw new Error("Invalid allocations");
  const allocations: Record<string, number> = Object.create(null);
  for (const [id, limit] of Object.entries(raw)) {
    if (!/^[A-Za-z0-9_.:/-]{1,100}$/.test(id)) throw new Error("Invalid allocation ID");
    allocations[id] = integer(limit, 1, 256, "allocation limit");
  }
  const settings = readSettings<Model>(data, 8341, (model: Model, item, ports, token) => {
    if (item.allocation !== undefined) {
      if (typeof item.allocation !== "string" || !Object.hasOwn(allocations, item.allocation))
        throw new Error("Unknown allocation");
      model.allocation = item.allocation;
    }
    if (item.gguf === undefined) return remoteModel(model, item.baseUrl, Number(data.port ?? 8341));
    if (item.runtime !== undefined) throw new Error("Local GGUF engines use llama.cpp");
    if (item.upstreamModel !== undefined) throw new Error("Invalid upstream model for a local engine");
    const localPort = integer(item.port, 1, 65535, "engine port");
    if (ports.has(localPort) || item.baseUrl !== undefined || !model.key || model.key === token)
      throw new Error("Local models need a dedicated port and engine key");
    ports.add(localPort);
    model.local = {
      executable: file(data.llamaServer),
      file: file(item.gguf),
      port: localPort,
      keyFile: file(item.keyFile),
      context: integer(item.context ?? 4096, 128, 1048576, "context"),
      threads: integer(item.threads ?? 2, 1, 256, "threads"),
    };
    model.baseUrl = "http://127.0.0.1:" + localPort + "/v1";
    return model;
  });
  return { ...settings, allocations };
}
