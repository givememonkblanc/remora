import type { Model } from "./config";

// Keep an unavailable local engine isolated from other models.
export function launch(model: Model) {
  const config = model.local;
  if (!config) return;
  const args = [
    config.executable,
    "--model",
    config.file,
    "--alias",
    model.id,
    "--host",
    "127.0.0.1",
    "--port",
    String(config.port),
    "--api-key-file",
    config.keyFile,
    "--threads",
    String(config.threads),
    "--parallel",
    String(model.parallel),
    "--ctx-size",
    String(config.context * model.parallel),
    "--no-webui",
    "--log-disable",
  ];
  let stopping = false;
  let child: Bun.Subprocess | undefined;
  let retry: ReturnType<typeof setTimeout> | undefined;
  let failures = 0;
  function spawn() {
    const started = Date.now();
    try {
      child = Bun.spawn(args, { stdout: "ignore", stderr: "ignore", stdin: "ignore" });
      child.exited.then(() => {
        if (Date.now() - started > 60000) failures = 0;
        restart();
      });
    } catch {
      restart();
    }
  }
  function restart() {
    if (stopping) return;
    const delay = Math.min(30000, 1000 * 2 ** Math.min(failures++, 5));
    console.error("Local engine unavailable", model.id, "retry in ms", delay);
    retry = setTimeout(spawn, delay);
  }
  spawn();
  return {
    running: () => child?.exitCode === null && child.signalCode === null,
    async stop() {
      stopping = true;
      clearTimeout(retry);
      if (!child || child.exitCode !== null || child.signalCode !== null) return;
      child.kill("SIGTERM");
      const force = setTimeout(() => child?.kill("SIGKILL"), 5000);
      await child.exited;
      clearTimeout(force);
    },
  };
}
