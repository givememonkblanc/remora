"""Compare two isolated Remora offers on the same native Manta CLI and four public fixtures."""
import argparse
import concurrent.futures
import contextlib
import hashlib
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
import re
import runpy
import secrets
import subprocess
import tempfile
import threading
import time
from types import SimpleNamespace
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[1]
MANTA = ROOT.parent / "rustcode"
SUITE = MANTA / "eval/pilot.json"
TOOLS = ["list_dir", "glob_files", "grep_search", "read_file", "edit_file",
         "write_file", "apply_patch", "run_command", "ask_user_question"]
MODEL = "DeepSeek-V4-Flash-Vision-Exp"
LABELS = ("reference", "candidate")


def gateway(stack, binary, directory, upstream_key, compact_tools=False):
    def write(name, data):
        path = directory / name
        path.write_text(data)
        return str(path)

    keys = {label: secrets.token_urlsafe(32) for label in LABELS}
    offer = dict(inputNanoUsd=0, outputNanoUsd=0, minMarginBps=0)
    candidate_offer = dict(offer, advertisedTools=TOOLS)
    if compact_tools:
        candidate_offer["compactTools"] = True
    config = dict(port=0, stateFile=str(directory / "pilot.sqlite"), tokenFile=write("operator", secrets.token_urlsafe(32)),
                  customerKeyFiles={k: write(k, v) for k, v in keys.items()},
                  models=[dict(id=MODEL, baseUrl="http://127.0.0.1:8341/v1", keyFile=str(upstream_key),
                               parallel=2, timeoutMs=240000, tools=True, inputMicroUsd=0, outputMicroUsd=0)],
                  rules={k: dict(requestLimit=100, models={MODEL: offer if k == "reference"
                         else candidate_offer}) for k in LABELS})
    process = stack.enter_context(subprocess.Popen(
        [binary, "route", write("config.json", json.dumps(config))], stdout=subprocess.PIPE,
        text=True, env={"HOME": str(directory)}))
    stack.callback(process.terminate)
    match = re.search(r"127\.0\.0\.1:(\d+)", process.stdout.readline())
    if not match:
        raise RuntimeError("Remora failed to start")
    return urlsplit("http://" + match[0]), keys


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--remora", type=Path, default=ROOT / "target/debug/remora")
    parser.add_argument("--manta", type=Path, default=MANTA / "target/release/rustcode")
    parser.add_argument("--serve-key", type=Path, default=Path.home() / ".config/manta-serve/client.key")
    parser.add_argument("--compact-tools", action="store_true")
    args = parser.parse_args()
    paired = runpy.run_path(str(MANTA / "scripts/run-hard-pairs.py"))
    tasks = json.loads(SUITE.read_bytes())
    first = paired["pair_order"](tasks)
    servers = {}
    with contextlib.ExitStack() as stack:
        directory = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="coding-pilot-")))
        upstream, keys = gateway(stack, args.remora.resolve(), directory, args.serve_key.resolve(), args.compact_tools)
        for label in LABELS:
            server = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), paired["Relay"]))
            server.active, server.lock = {}, threading.Lock()
            server.upstream, server.key = upstream, keys[label]
            threading.Thread(target=server.serve_forever, daemon=True).start()
            stack.callback(server.shutdown)
            servers[label] = server

        def pair(task):
            for label in (LABELS if task["id"] in first else reversed(LABELS)):
                server = servers[label]
                key = secrets.token_urlsafe(24)
                calls = []
                with server.lock:
                    server.active[key] = calls
                settings = SimpleNamespace(steps=20, seconds=240, model=MODEL, trial_key=key, isolate=True,
                                           url=f"http://127.0.0.1:{server.server_port}/v1")
                start = time.monotonic()
                try:
                    row = paired["measure"].one(args.manta.resolve(), label, task, settings)
                finally:
                    with server.lock:
                        del server.active[key]
                row["elapsed_ms"] = round((time.monotonic() - start) * 1000)
                row["provider_calls"] = calls
                print(json.dumps(row), flush=True)

        print(json.dumps(dict(scope="tool-catalog", model=MODEL, workers=2, steps=20, seconds=240,
                              suite_sha256=hashlib.sha256(SUITE.read_bytes()).hexdigest(),
                              binary_sha256=hashlib.sha256(args.manta.read_bytes()).hexdigest(),
                              remora_sha256=hashlib.sha256(args.remora.read_bytes()).hexdigest(),
                              advertisedTools=TOOLS, compactTools=args.compact_tools)), flush=True)
        with concurrent.futures.ThreadPoolExecutor(2) as pool:
            list(pool.map(pair, tasks))


if __name__ == "__main__":
    main()
