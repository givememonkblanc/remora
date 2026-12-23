"""Download SWE-bench dataset and save as a compact JSONL for routing experiments."""
import json
import os
from pathlib import Path
from datasets import load_dataset

OUT = Path(__file__).resolve().parent.parent / "swebench-data"
OUT.mkdir(parents=True, exist_ok=True)

# SWE-bench Verified is the canonical, high-quality subset with human-verified tests.
# Use a small sample for fast iteration; set SWE_FULL=1 to pull the full set.
FULL = os.environ.get("SWE_FULL", "0") == "1"
SPLIT = os.environ.get("SWE_SPLIT", "test")

print(f"Loading SWE-bench Verified ({SPLIT}, full={FULL})...", flush=True)
ds = load_dataset("princeton-nlp/SWE-bench_Verified", split=SPLIT)

if not FULL:
    # Deterministic 64-task sample (same seed every run).
    ds = ds.select(range(min(64, len(ds))))

rows = []
for ex in ds:
    rows.append({
        "instance_id": ex.get("instance_id"),
        "repo": ex.get("repo"),
        "base_commit": ex.get("base_commit"),
        "problem_statement": ex.get("problem_statement"),
        "hints_text": ex.get("hints_text"),
        "patch": ex.get("patch"),
        "test_patch": ex.get("test_patch"),
        "FAIL_TO_PASS": ex.get("FAIL_TO_PASS"),
        "PASS_TO_PASS": ex.get("PASS_TO_PASS"),
        "version": ex.get("version"),
    })

out_path = OUT / ("swebench-verified.jsonl" if FULL else "swebench-verified-sample64.jsonl")
with out_path.open("w", encoding="utf-8") as f:
    for r in rows:
        f.write(json.dumps(r, ensure_ascii=False) + "\n")

print(f"Wrote {len(rows)} rows -> {out_path}")
