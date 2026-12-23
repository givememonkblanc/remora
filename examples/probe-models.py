#!/usr/bin/env python3
"""Probe available GPT/Gemini models via env keys. Prints only model IDs, never secrets."""
import json
import os
import sys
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

openai_env = load_env(ROOT / "dnj-voice/runtime/secrets/openai-realtime.env")
gemini_env = load_env(ROOT / "dnj-voice/runtime/secrets/gemini-live.env")

def get(url, headers, timeout=20):
    req = urllib.request.Request(url, headers=headers)
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.loads(r.read().decode())

print("=== OpenAI models ===")
key = openai_env.get("OPENAI_API_KEY")
if key:
    try:
        data = get("https://api.openai.com/v1/models", {"Authorization": f"Bearer {key}"})
        ids = [m["id"] for m in data.get("data", [])]
        for i in sorted(ids):
            if "gpt" in i or "o1" in i or "o3" in i:
                print(i)
    except Exception as e:
        print("ERROR:", type(e).__name__, str(e)[:200])
else:
    print("no openai key")

print("\n=== Gemini models ===")
key = gemini_env.get("GEMINI_API_KEY")
if key:
    try:
        data = get(f"https://generativelanguage.googleapis.com/v1beta/models?key={key}", headers={})
        for m in data.get("models", []):
            name = m.get("name", "")
            if name.startswith("models/gemini"):
                print(name.replace("models/", ""))
    except Exception as e:
        print("ERROR:", type(e).__name__, str(e)[:200])
else:
    print("no gemini key")
