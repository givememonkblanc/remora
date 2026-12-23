# Remora

[![CI](https://github.com/givememonkblanc/remora/actions/workflows/ci.yml/badge.svg)](https://github.com/givememonkblanc/remora/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

**Cut coding-agent LLM API bills by 43–50% without dropping pass rate.**

Remora is a single-binary, self-hosted **Rust** OpenAI-compatible routing gateway built for coding agents. Point **Manta, OpenCode, Aider, Cline, Cursor**, or any OpenAI SDK at `http://127.0.0.1:8343/v1` and use one model alias (`remora-gate`). Remora automatically:

1. **Routes routine coding turns** (repo search, initial file reads, clean test runs, final summaries) to a cheap or `$0` local model (`DeepSeek`, `Ollama`, `Gemini Flash-Lite`).
2. **Escalates hard turns** (complex edits, tracebacks, tool failures, multi-file debugging, user follow-ups) to your flagship model (`GPT-5.4`, `Gemini 4 Neon`, `Claude Sonnet 4.6`).
3. **Compacts bloated JSON tool schemas (`compactTools`)** — stripping redundant prose without dropping constraints or property names (**-57.9%** Turn-1 input tokens on coding loops).
4. **Bridges cross-provider wire quirks** — automatically adapts Gemini `thought_signature` and OpenAI `max_completion_tokens` so multi-turn cross-provider handoffs do not fail with HTTP 400.
5. **Tracks exact per-attempt cost, latency, and fallbacks** in a local SQLite ledger with a built-in web console (zero external database, zero SaaS lock-in).

[한국어 문서](README.ko.md) · [Offline Playground](docs/playground.html) · [Manta CLI](https://github.com/givememonkblanc/manta) · [Routing Engine](src/rules.rs)

![Remora routing architecture](docs/routing-architecture.png)

---

## Install (10 seconds)

### Prebuilt binary (Linux / macOS)

```sh
curl -fsSL https://raw.githubusercontent.com/givememonkblanc/remora/main/install.sh | sh
```

### Build from source (Rust 1.85+)

```sh
git clone https://github.com/givememonkblanc/remora.git
cd remora
cargo build --release --locked --bin remora
install -m 755 target/release/remora ~/.local/bin/remora
```

---

## 30-Second Quick Start (Zero YAML)

Pair with **[Manta CLI](https://github.com/givememonkblanc/manta)** for automatic bootstrap and a one-click browser link, or launch standalone:

```sh
# 1. Try the offline outage & routing playground (no API keys required)
cargo run --locked -p remora -- playground

# 2. Or launch the local gateway + connect API keys in your browser
remora route ~/.config/remora/router.json
# Open http://127.0.0.1:8343/console?page=connect to paste OpenAI / Gemini / Anthropic keys or add Ollama.
# Keys are saved locally with 0600 permissions and hot-reloaded into `remora-gate` with zero restart.
```

### Works with any OpenAI-compatible coding agent

Point your existing coding agent at Remora — **no switching tools required**:

```sh
export OPENAI_BASE_URL="http://127.0.0.1:8343/v1"
export OPENAI_API_KEY="$(cat ~/.config/remora/manta.key)"
```

| Tool | Configuration |
| --- | --- |
| **[Manta CLI](https://github.com/givememonkblanc/manta)** | Native first-class support (`remora-gate` default + `/remora` one-click console link) |
| **OpenCode** | Set custom OpenAI-compatible provider base URL `http://127.0.0.1:8343/v1`, model `remora-gate` |
| **Aider** | `aider --openai-api-base http://127.0.0.1:8343/v1 --model openai/remora-gate` |
| **Cline / Roo Code** | API Provider: `OpenAI Compatible`, Base URL: `http://127.0.0.1:8343/v1`, Model ID: `remora-gate` |
| **Any OpenAI SDK** | `baseURL: "http://127.0.0.1:8343/v1"`, `model: "remora-gate"` |

![Remora Operator Console](docs/console.png)

---

## Measured Benchmarks (Honest Numbers, Including Caveats)

All runs below were executed through the live Rust gateway with per-attempt SQLite metering.

### 1. Docker SWE-bench Verified — Cross-Provider Routing Pilot (4 paired tasks)

Tasks: `flask-5014`, `requests-1142`, `pytest-10081`, `django-10999` (25-step / 240s budget).

| Path | Resolved | Model Breakdown | Total Cost (USD) | Cost / Resolved | Savings |
| --- | :---: | --- | ---: | ---: | ---: |
| **GPT-5.4 Direct** (baseline) | 2 / 4 | 40 GPT-5.4 calls | $0.8327 | $0.4163 | — |
| **Remora** (`Flash-Lite` + `GPT-5.4` + `compactTools`) | **2 / 4** (parity) | 47 Flash-Lite ($0.1612) + 16 GPT-5.4 ($0.3084) | **$0.4696** | **$0.2348** | **-43.6%** |

### 2. Docker SWE-bench Verified — Hard Hybrid Pilot (`15m–1h` & `1–4h`, fair comparison)

Both baseline and Remora had `compactTools` enabled so the comparison isolates **multi-model routing** (`pytest-10051`, `astropy-13453`, `django-10973`, `django-10554`).

| Path | Resolved | Local `$0` Calls | GPT-5.4 Calls | Total Cost (USD) | Cost / Resolved |
| --- | :---: | ---: | ---: | ---: | ---: |
| **GPT-5.4 + `compactTools`** | 2 / 4 | 0 | 43 | $1.4885 | $0.7442 |
| **Remora Hybrid** (`Local DeepSeek $0` + `GPT-5.4`) | **2 / 4** (parity) | 37 ($0.00) | 30 | **$1.2572** | **$0.6286** (-15.5% overall; **-46.1%** on the 2 resolved hard tasks) |

### 3. Tool Schema Compaction & Deterministic Arena Replay

| Benchmark | Result | Notes |
| --- | --- | --- |
| **Coding pilot Turn-1 input (`compactTools`)** | **3,373 → 1,419 tokens (-57.9%)** | 4/4 (100% ≤ 60s) acceptance parity |
| **512-task Arena deterministic replay** | **-50.10% cost, 496/496 (100%) retained** | Offline reproducible via `remora plan` |

> **Honest caveats:** The SWE-bench runs above are small 4-task pilots (not a full 500-task leaderboard claim). Routing routine turns to slower/smaller models can add wall-clock seconds per task (e.g. `flask-5014`: 29.2s → 38.9s) and increase raw token count on cheap tiers while reducing total USD bill. We are expanding the open reproducible benchmark suite next.

---

## How Routing Works

1. **Filter** candidates by account policy, region (`X-Remora-Region`), data scope (`X-Remora-Local-Only`), tool/streaming capability, and per-token margin floor.
2. **Classify & Rank** locally with zero extra LLM calls (`src/adaptive.rs`):
   - Short/routine tool turns (initial search, first reads, clean test outputs, passing summaries) → cheapest/local qualified model.
   - Failures, tracebacks, `>= 4` reads without an edit, complex issues, or user follow-ups → highest-scoring flagship model.
3. **Compact & Adapt** (`src/rules.rs`, `src/proxy.rs`): optionally strips verbose schema descriptions (`compactTools`) and normalizes provider wire differences (`thought_signature`, `max_completion_tokens`).
4. **Failover & Meter**: at most two upstream attempts before streaming begins (never replays a started stream), recorded atomically in SQLite WAL (`src/store.rs`).

![Remora Routing Console](docs/routing-console.png)

---

## Try Offline Without Any API Keys

### 1. Outage & Margin Playground

Download [docs/playground.html](docs/playground.html) and open it locally, or regenerate it yourself:

```sh
cargo run --locked -p remora -- playground
```

![Offline outage playground](docs/playground.png)

### 2. Offline Policy Verification (`remora plan`)

Test routing rules in CI without opening sockets or reading credentials:

```sh
./remora plan examples/router.json examples/cases.json
./remora plan examples/adaptive.json examples/adaptive-cases.json
```

### 3. Local Sandbox with Synthetic Keys

```sh
work=$(mktemp -d)
./remora keygen "$work/operator.key"
./remora keygen "$work/customer.key"
REMORA_TOKEN="$(cat "$work/operator.key")" \
REMORA_CUSTOMER_TOKEN="$(cat "$work/customer.key")" \
./remora sandbox --fail-primary
```

---

## Architecture & Deep Dives

- [Adaptive & Tool-Aware Coding Routing](docs/adaptive.md)
- [Sales Rules, Region Lock & Margin Guardrails](docs/sales-rules.md)
- [KPI & Throughput Methodology](docs/kpi.md)
- [Local GPU / vLLM / Ollama Serving Layer (`serving/`)](serving/README.md)
- [Manta, Fin & Reef Ecosystem Integration](docs/ecosystem.md)
- [Security Policy](SECURITY.md) · [Contributing](CONTRIBUTING.md)

## Development

```sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

The operator console bundles Pretendard under the SIL Open Font License 1.1 ([license](src/console/pretendard-OFL.txt)). Remora source code is licensed under [Apache-2.0](LICENSE).
