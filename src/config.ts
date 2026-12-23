import { readFileSync, statSync } from "node:fs";
import { isAbsolute } from "node:path";

export interface Model {
  id: string;
  upstreamModel?: string;
  provider?: string;
  runtime?: "openai" | "vllm" | "ollama" | "manta-serve";
  tools?: boolean;
  streaming?: boolean;
  warmOnly?: boolean;
  inputMicroUsd?: number;
  outputMicroUsd?: number;
  baseUrl: string;
  key: string;
  parallel: number;
  queue: number;
  queueMs: number;
  timeoutMs: number;
}

export interface Settings<T extends Model = Model> {
  port: number;
  token: string;
  models: T[];
  aliases?: Record<string, string[]>;
}

const validId = (value: unknown): value is string =>
  typeof value === "string" && /^[A-Za-z0-9_.:/-]{1,100}$/.test(value);

function price(value: unknown): number | undefined {
  if (value === undefined) return;
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) throw new Error("Invalid model price");
  return value;
}

export function integer(value: unknown, min: number, max: number, name: string): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < min || value > max)
    throw new Error("Invalid " + name);
  return value;
}

export function file(value: unknown): string {
  if (typeof value !== "string" || !isAbsolute(value) || !statSync(value).isFile())
    throw new Error("Expected an absolute path to a file");
  return value;
}

function secret(path: unknown) {
  const value = readFileSync(file(path), "utf8").trim();
  if (!/^[!-~]+$/.test(value)) throw new Error("Expected a single non-empty key");
  return value;
}

export function configure<T extends Model>(data: Record<string, unknown>, defaultPort: number,
  configureModel: (model: Model, item: Record<string, unknown>, ports: Set<number>, token: string) => T): Settings<T> {
  const port = data.port === undefined ? defaultPort : integer(data.port, 1, 65535, "port");
  const token = secret(data.tokenFile);
  if (token.length < 24) throw new Error("Local token is too short");
  if (!Array.isArray(data.models) || !data.models.length) throw new Error("No models");
  const ids = new Set<string>();
  const ports = new Set([port]);
  const models: T[] = [];
  for (const item of data.models) {
    const id = item?.id;
    if (!validId(id) || ids.has(id))
      throw new Error("Invalid or duplicate model ID");
    ids.add(id);
    if ((item.provider !== undefined && !validId(item.provider)) ||
        (item.upstreamModel !== undefined && !validId(item.upstreamModel)))
      throw new Error("Invalid provider or upstream model");
    if (item.runtime !== undefined && !["vllm", "ollama", "openai", "manta-serve"].includes(item.runtime))
      throw new Error("Invalid runtime");
    for (const flag of ["tools", "streaming", "warmOnly"]) {
      if (item[flag] !== undefined && typeof item[flag] !== "boolean") throw new Error("Invalid " + flag);
    }
    if (item.warmOnly && item.runtime !== "ollama") throw new Error("warmOnly requires Ollama");
    const model: Model = {
      provider: item.provider,
      runtime: item.runtime,
      tools: item.tools,
      streaming: item.streaming,
      warmOnly: item.warmOnly,
      upstreamModel: item.upstreamModel,
      inputMicroUsd: price(item.inputMicroUsd),
      outputMicroUsd: price(item.outputMicroUsd),
      id,
      baseUrl: "",
      key: item.keyFile === undefined ? "" : secret(item.keyFile),
      parallel: integer(item.parallel ?? 1, 1, 256, "parallel"),
      queue: integer(item.queue ?? 8, 0, 1024, "queue"),
      queueMs: integer(item.queueMs ?? 15000, 1, 300000, "queueMs"),
      timeoutMs: integer(item.timeoutMs ?? 120000, 1, 1800000, "timeoutMs"),
    };
    models.push(configureModel(model, item, ports, token));
  }
  const aliases = data.aliases;
  if (aliases === undefined) return { port, token, models };
  if (!aliases || typeof aliases !== "object" || Array.isArray(aliases)) throw new Error("Invalid aliases");
  for (const [alias, targets] of Object.entries(aliases)) {
    if (!validId(alias) || ids.has(alias) || !Array.isArray(targets) || targets.length < 1 || targets.length > 2 ||
        new Set(targets).size !== targets.length || !targets.every(id => ids.has(id)))
      throw new Error("Invalid alias or targets");
  }
  return { port, token, models, aliases: aliases as Record<string, string[]> };
}

export function remoteModel(model: Model, baseUrl: unknown, routerPort: number): Model {
  if (typeof baseUrl !== "string") throw new Error("Expected a model base URL");
  const url = new URL(baseUrl);
  const loopback = ["127.0.0.1", "localhost", "[::1]"].includes(url.hostname);
  if (
    !(url.protocol === "https:" || (loopback && url.protocol === "http:")) ||
    url.username ||
    url.password ||
    url.search ||
    url.hash ||
    (loopback && Number(url.port || (url.protocol === "https:" ? 443 : 80)) === routerPort)
  )
    throw new Error("Expected an HTTPS or loopback HTTP model base URL");
  model.baseUrl = url.href.replace(/\/+$/, "");
  if ((model.runtime === "vllm" || model.runtime === "ollama") && !model.baseUrl.endsWith("/v1"))
    throw new Error("Runtime base URL must end in /v1");
  return model;
}
