#!/usr/bin/env python3
"""Pilot: Run Gemini models on a small SWE-bench sample, generate patches, log cost/usage.

This is the data-collection stage. It calls the Gemini API for each (task, model)
and records tokens + estimated cost + the generated patch. Actual pass/fail is
decided later by the SWE-bench harness (Docker) or an offline judge.
"""
import argparse
import json
import os
import time
import urllib.request
import urllib.error
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DATA_DIR = ROOT / "swebench-data"
OUT_DIR = ROOT / "swebench-results"
OUT_DIR.mkdir(parents=True, exist_ok=True)

def load_env(path):
    out = {}
    for line in Path(path).read_text().splitlines():
        line = line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        k, v = line.split("=", 1)
        out[k.strip()] = v.strip().strip('"').strip("'")
    return out

ENV = load_env(ROOT.parent / "dnj-voice/runtime/secrets/gemini-live.env")
GEMINI_KEY = ENV.get("GEMINI_API_KEY")

# Cost per 1M tokens (USD, approximate public pricing). Used for cost estimation.
# These are placeholders; refine with actual Gemini pricing.
MODEL_COST = {
    "gemini-3.1-flash-lite": {"in": 0.10, "out": 0.40},
    "gemini-3.5-flash-lite": {"in": 0.10, "out": 0.40},
    "gemini-3.5-flash": {"in": 0.30, "out": 2.50},
    "gemini-3.6-flash": {"in": 0.30, "out": 2.50},
    "gemini-3.8-flash": {"in": 0.30, "out": 2.50},
    "gemini-3.1-pro-preview": {"in": 1.25, "out": 10.00},
    "gemini-2.5-pro": {"in": 1.25, "out": 10.00},
}

def call_gemini(model, prompt, max_tokens=4096, temperature=0.2, retries=3):
    url = f"https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={GEMINI_KEY}"
    body = {
        "contents": [{"parts": [{"text": prompt}]}],
        "generationConfig": {
            "maxOutputTokens": max_tokens,
            "temperature": temperature,
            "responseMimeType": "text/plain",
        },
    }
    req = urllib.request.Request(url, data=json.dumps(body).encode(), headers={"Content-Type": "application/json"})
    last_err = None
    for attempt in range(retries):
        try:
            with urllib.request.urlopen(req, timeout=180) as r:
                return json.loads(r.read().decode())
        except urllib.error.HTTPError as e:
            last_err = e
            if e.code in (429, 500, 503):
                time.sleep(2 * (attempt + 1))
                continue
            raise
        except Exception as e:
            last_err = e
            time.sleep(2 * (attempt + 1))
    raise RuntimeError(f"Gemini call failed after {retries}: {last_err}")

def build_prompt(problem):
    return f"""You are a senior software engineer fixing a bug in an open-source repository.

TASK: Fix the bug described below. You must produce a complete, correct git diff patch
that, when applied to the repository at the given base commit, makes the failing tests pass.

REPOSITORY: {problem['repo']}
INSTANCE: {problem['instance_id']}

PROBLEM STATEMENT:
{problem['problem_statement']}

FAILING TESTS (these must pass after your patch):
{json.dumps(problem['FAIL_TO_PASS'], indent=2)}

INSTRUCTIONS:
1. Read the problem carefully and identify the root cause.
2. Write a minimal, correct patch in unified diff format.
3. Output ONLY the patch (starting with 'diff --git') wrapped in a fenced code block.
4. Do not include explanations or extra text.

Your patch:
"""

def extract_patch(text):
    """Extract a unified diff patch from model output (handles fenced blocks)."""
    import re
    # Strip markdown fences
    fence = re.search(r"```(?:diff|patch)?\s*(.*?)```", text, re.DOTALL)
    if fence:
        text = fence.group(1)
    # Keep only lines that look like a unified diff
    lines = text.splitlines()
    out = []
    for line in lines:
        if line.startswith(("diff --git", "index ", "--- ", "+++ ", "@@ ", "+", "-", " ", "\\ No newline")):
            out.append(line)
    return "\n".join(out).strip()

def estimate_cost(model, in_tokens, out_tokens):
    price = MODEL_COST.get(model, {"in": 0.0, "out": 0.0})
    return (in_tokens / 1e6) * price["in"] + (out_tokens / 1e6) * price["out"]

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--tasks", type=int, default=5, help="number of SWE-bench tasks to run")
    parser.add_argument("--models", nargs="+", default=["gemini-3.5-flash", "gemini-3.6-flash", "gemini-3.1-pro-preview"])
    parser.add_argument("--start", type=int, default=0, help="start index into task list")
    parser.add_argument("--max-tokens", type=int, default=4096)
    parser.add_argument("--out", default="pilot.jsonl")
    args = parser.parse_args()

    with open(DATA_DIR / "swebench-verified-sample64.jsonl") as f:
        tasks = [json.loads(l) for l in f]

    tasks = tasks[args.start:args.start + args.tasks]
    out_path = OUT_DIR / args.out

    with out_path.open("a", encoding="utf-8") as f:
        for task in tasks:
            for model in args.models:
                prompt = build_prompt(task)
                rec = {"instance_id": task["instance_id"], "model": model}
                try:
                    resp = call_gemini(model, prompt, max_tokens=args.max_tokens)
                    text = resp.get("candidates", [{}])[0].get("content", {}).get("parts", [{}])[0].get("text", "")
                    usage = resp.get("usageMetadata", {})
                    in_tok = usage.get("promptTokenCount", 0)
                    out_tok = usage.get("candidatesTokenCount", 0)
                    patch = extract_patch(text)
                    rec.update({
                        "ok": True,
                        "in_tokens": in_tok,
                        "out_tokens": out_tok,
                        "cost_usd": estimate_cost(model, in_tok, out_tok),
                        "patch": patch,
                        "raw_len": len(text),
                    })
                except Exception as e:
                    rec.update({"ok": False, "error": str(e)[:300]})
                f.write(json.dumps(rec, ensure_ascii=False) + "\n")
                f.flush()
                print(f"{task['instance_id']} {model}: ok={rec.get('ok')} in={rec.get('in_tokens')} out={rec.get('out_tokens')} cost=${rec.get('cost_usd', 0):.4f}", flush=True)
    print(f"Done. Wrote {out_path}")

if __name__ == "__main__":
    main()
