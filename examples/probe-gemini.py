#!/usr/bin/env python3
"""Probe Gemini models: verify they respond and estimate cost/quality tiers.
Prints only model IDs and short status. Never prints secrets.
"""
import json
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent

def load_env(path):
    out = {}
    for line in Path(path).read_text().splitlines():
        line = line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        k, v = line.split("=", 1)
        out[k.strip()] = v.strip().strip('"').strip("'")
    return out

env = load_env(ROOT / "dnj-voice/runtime/secrets/gemini-live.env")
key = env.get("GEMINI_API_KEY")

# Candidate models: cheap/fast -> expensive/capable
models = [
    "gemini-3.1-flash-lite",
    "gemini-3.1-flash",
    "gemini-3.5-flash",
    "gemini-3.6-flash",
    "gemini-3.8-flash",
    "gemini-3.1-pro-preview",
    "gemini-3.5-flash-lite",
    "gemini-2.5-flash-lite",
    "gemini-2.5-flash",
    "gemini-2.5-pro",
]

def generate(model, prompt):
    url = f"https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={key}"
    body = {
        "contents": [{"parts": [{"text": prompt}]}],
        "generationConfig": {"maxOutputTokens": 50},
    }
    req = urllib.request.Request(url, data=json.dumps(body).encode(), headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=30) as r:
        return json.loads(r.read().decode())

print("=== Gemini candidate probe ===")
for m in models:
    try:
        resp = generate(m, "Say OK")
        text = resp.get("candidates", [{}])[0].get("content", {}).get("parts", [{}])[0].get("text", "")
        usage = resp.get("usageMetadata", {})
        print(f"OK   {m:35s} reply={text!r:12.12} in={usage.get('promptTokenCount')} out={usage.get('candidatesTokenCount')}")
    except Exception as e:
        print(f"FAIL {m:35s} {type(e).__name__}: {str(e)[:80]}")
