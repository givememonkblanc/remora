<p align="center">
  <img src="docs/brand/social.png" alt="Remora — Local LLM gateway and cost router" width="100%">
</p>

<p align="center">
  <a href="https://github.com/givememonkblanc/remora/actions/workflows/ci.yml"><img src="https://github.com/givememonkblanc/remora/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/givememonkblanc/remora/releases"><img src="https://img.shields.io/github/v/release/givememonkblanc/remora?include_prereleases&label=release" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-Apache_2.0-blue.svg" alt="License: Apache-2.0"></a>
  <img src="https://img.shields.io/badge/Rust-single%20binary-orange.svg" alt="Rust · single binary">
  <a href="https://github.com/givememonkblanc/remora/stargazers"><img src="https://img.shields.io/github/stars/givememonkblanc/remora?style=social" alt="GitHub stars"></a>
</p>

<h3 align="center">Route each coding request to a model and see what it costs.</h3>

<p align="center">
  Connect <strong>OpenAI</strong> and <strong>Anthropic</strong> clients to one Rust gateway. Use local models for routine work and escalate harder edits. In a four-task pilot, routing cut costs by <strong>43.6%</strong> with two tasks solved on each path.
</p>

<p align="center">
  <a href="#install-10-seconds">Install</a> ·
  <a href="#getting-started-step-by-step-30-seconds">Getting Started</a> ·
  <a href="#measured-benchmarks-honest-numbers-including-caveats">Benchmarks</a> ·
  <a href="#why-remora">Why Remora</a> ·
  <a href="docs/playground.html">Offline Playground</a> ·
  <a href="README.ko.md">한국어</a>
</p>

---

<p align="center">
  <img src="docs/remora-demo.gif" alt="Remora live operator console, routing policy, failover, and SQLite ledger" width="100%">
  <br>
  <sub>Live Remora console: adaptive routing, automatic failover, and per-attempt SQLite cost ledger. (<a href="https://github.com/givememonkblanc/remora/releases/tag/v0.2.0">Full HD narrated tour in Releases</a>)</sub>
</p>

---

## Quickest Way to Try (`remora claude` — 10 seconds)

```sh
# 1. Install single Rust binary (Linux / macOS)
curl -fsSL https://raw.githubusercontent.com/givememonkblanc/remora/main/install.sh | sh

# 2. Start & paste any API key in the 1-click English/Korean web console (0600 local key)
remora start

# 3. Run Claude Code (or any agent) through Remora — get a live cost receipt on exit
remora claude
# or: remora run aider / remora run opencode / remora run manta
```

```text
┌─ Remora Session Summary ─────────────────────────────────────┐
  18 turns · $0.2410 actual (11 routine · 7 flagship)
  Models: gemini-3.5-flash-lite (11), gpt-5.4 (7)
  Console: http://127.0.0.1:8343/console?page=overview
└──────────────────────────────────────────────────────────────┘
```

---

## Why Remora?

Coding agents burn most of their bill repeating giant JSON tool schemas and sending trivial `grep`/`read_file`/test-pass turns to $15–$40/M flagship models. Remora sits on loopback (`127.0.0.1:8343`) under **Claude Code, OpenCode, Aider, Cline, Cursor, or Manta** and fixes both in one single binary:

| Capability | **Remora** | LiteLLM | OpenRouter | Direct API |
| --- | :---: | :---: | :---: | :---: |
| Single Rust binary (no Python / Postgres / Redis) | **Yes** | No | SaaS | — |
| Native **Claude Code** (`/v1/messages`) + **OpenAI** (`/v1/chat/completions`) | **Yes** | Yes | Partial | Single |
| 1-command wrapper + session cost receipt (`remora claude` / `remora run`) | **Yes** | No | No | No |
| 0% fee markup & keys stay on disk (`0600`) | **Yes** | Yes | No | Yes |
| Tool-aware coding router (cheap search/read → flagship edit/debug) | **Yes** | Manual | Basic | No |
| Automatic JSON tool-schema compaction (`compactTools`, **-57.9%** Turn-1 tokens) | **Yes** | No | No | No |
| Cross-provider wire adapter (Anthropic ↔ OpenAI ↔ Gemini `thought_signature` ↔ GPT-5) | **Yes** | Partial | Yes | No |
| Zero-YAML `remora start` + EN/KO web console + SQLite cost ledger | **Yes** | Separate DB | Cloud UI | No |

```mermaid
flowchart LR
    Agent["Claude Code / OpenCode<br/>Aider / Cline / Manta"] -->|"POST /v1/messages<br/>or /v1/chat/completions"| Compact["1. Compact Tool Schemas<br/>(-57.9% Turn-1 tokens)"]
    Compact --> Router["2. Zero-LLM Coding Classifier<br/>(routine vs hard edit/debug)"]
    Router -->|"read / grep / test pass"| Cheap["Cheap / Local Tier<br/>Flash-Lite · DeepSeek · Ollama ($0)"]
    Router -->|"traceback / multi-file edit"| Flagship["Flagship Tier<br/>Claude Sonnet · GPT-5.4 · Gemini Pro"]
    Cheap -.->|"429 / 5xx auto-failover"| Flagship
    Cheap --> Ledger[("SQLite WAL Ledger<br/>Per-turn cost & EN/KO Console")]
    Flagship --> Ledger
```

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

## Getting Started (Step-by-Step, 30 Seconds)

New to Remora? No config files, no Docker, and no GPU required.

### Step 1 — Install

```sh
curl -fsSL https://raw.githubusercontent.com/givememonkblanc/remora/main/install.sh | sh
```

### Step 2 — Start Remora

```sh
remora start
```

Remora automatically creates `~/.config/remora/` (`0600` keys) and prints a one-time setup link:

```text
Remora http://127.0.0.1:8343
  Setup / Console (1-time link, 60s): http://127.0.0.1:8343/console/t/a1b2c3d4...

  Claude Code:
    export ANTHROPIC_BASE_URL="http://127.0.0.1:8343"
    export ANTHROPIC_API_KEY="$(cat ~/.config/remora/manta.key)"
```

### Step 3 — Connect at least one provider in your browser

Open the printed `http://127.0.0.1:8343/console/t/...` link and paste any API key (**Anthropic**, **OpenAI**, **Gemini**, **DeepSeek API**, **OpenRouter**) or add a local **Ollama** model (`http://127.0.0.1:11434/v1`).

- Keys are written locally to `~/.config/remora/*.key` with `0600` permissions.
- `remora-gate` hot-reloads immediately — **no restart needed**.

![Remora Provider Connection Console](docs/connect-en.png)

### Step 4 — Point your coding agent at Remora

#### Claude Code (1-command wrapper — auto-starts Remora & prints session cost receipt!)
```sh
remora claude
```
*(Or set the environment variables manually in your shell:)*
```sh
export ANTHROPIC_BASE_URL="http://127.0.0.1:8343"
export ANTHROPIC_API_KEY="$(cat ~/.config/remora/manta.key)"
claude
```
*(Remora automatically maps `claude-*` requests to `remora-gate`, compacts tool schemas, routes routine turns cheaply, and streams native Anthropic SSE back to Claude Code.)*

#### OpenCode / Aider / Cline / Cursor / Manta / OpenAI SDK
```sh
remora run aider --model openai/remora-gate
# or export manually:
export OPENAI_BASE_URL="http://127.0.0.1:8343/v1"
export OPENAI_API_KEY="$(cat ~/.config/remora/manta.key)"
```

| Tool | Configuration |
| --- | --- |
| **Claude Code** | `ANTHROPIC_BASE_URL=http://127.0.0.1:8343` + `ANTHROPIC_API_KEY=$(cat ~/.config/remora/manta.key)` |
| **[Manta CLI](https://github.com/givememonkblanc/manta)** | Native first-class support (`remora-gate` default + `/remora` one-click console link) |
| **OpenCode** | Custom OpenAI-compatible base URL `http://127.0.0.1:8343/v1`, model `remora-gate` |
| **Aider** | `aider --openai-api-base http://127.0.0.1:8343/v1 --model openai/remora-gate` |
| **Cline / Roo Code** | API Provider: `OpenAI Compatible`, Base URL: `http://127.0.0.1:8343/v1`, Model ID: `remora-gate` |
| **Any OpenAI SDK** | `baseURL: "http://127.0.0.1:8343/v1"`, `model: "remora-gate"` |

### Step 5 — Watch your real-time savings

Open `http://127.0.0.1:8343/console?page=overview` (auto-detects English / Korean, with a 1-click `EN / 한국어` toggle in the header) to inspect every turn, which model served it, token counts, and estimated USD cost in your local SQLite ledger.

### FAQ

<details>
<summary><strong>Do I need a GPU or local model to use Remora?</strong></summary>

No. Remora works great with cloud-only APIs too — for example **Gemini** (`flash-lite` + `gemini-4-neon`), **Anthropic** (`claude-haiku-4-5` + `claude-sonnet-4-6`), or **DeepSeek API + GPT-5.4**. Adding a local Ollama/DeepSeek model simply drops routine turns to `$0`.
</details>

<details>
<summary><strong>What if I only have one API key?</strong></summary>

You still save immediately: `compactTools` trims ~58% of Turn-1 tool-schema tokens, and pasting an Anthropic or Gemini key automatically configures both a fast/cheap tier and a flagship tier inside `remora-gate`.
</details>

<details>
<summary><strong>Where are my API keys and prompts stored?</strong></summary>

100% locally on your machine (`~/.config/remora/*.key` with `0600` permissions, loopback-only `127.0.0.1:8343`). Remora never sends telemetry to any cloud server and adds 0% fee markup.
</details>

<details>
<summary><strong>Can I use Codex or AGY subscriptions alongside Remora?</strong></summary>

Remora routes API keys and local models over HTTP. To switch seamlessly between `remora-gate`, OpenAI Codex (`app-server`), and Google AGY (`acp`) with automatic conversation handoff, use **[Manta CLI](https://github.com/givememonkblanc/manta)** (`/model`).
</details>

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

> **Honest caveats:** The SWE-bench runs above are 4-task pilots (not a full 500-task leaderboard claim). Routing routine turns to smaller/local models can add wall-clock seconds per task (e.g. `flask-5014`: 29.2s → 38.9s) and increase raw token count on cheap tiers while reducing total USD bill. Expanding to a larger open reproducible suite is next on the roadmap.

---

## How Routing Works

1. **Filter** candidates by account policy, region (`X-Remora-Region`), data scope (`X-Remora-Local-Only`), tool/streaming capability, and per-token margin floor.
2. **Classify & Rank** locally with zero extra LLM calls (`src/adaptive.rs`):
   - Short/routine tool turns (initial search, first reads, clean test outputs, passing summaries) → cheapest/local qualified model.
   - Failures, tracebacks, `>= 4` reads without an edit, complex issues, or user follow-ups → highest-scoring flagship model.
3. **Compact & Adapt** (`src/rules.rs`, `src/proxy.rs`): strips verbose schema descriptions (`compactTools`) and normalizes provider wire differences (`thought_signature`, `max_completion_tokens`).
4. **Failover & Meter**: at most two upstream attempts before streaming begins (never replays a started stream), recorded atomically in SQLite WAL (`src/store.rs`).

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

---

<p align="center">
  <sub>If Remora saves you money on coding-agent API bills, consider giving the repo a ⭐ — it helps other developers discover it!</sub>
</p>

---

<p align="center">
  <strong>Manta Ecosystem</strong>
  <br>
  <a href="https://github.com/givememonkblanc/manta">Manta CLI</a> ·
  <a href="https://github.com/givememonkblanc/manta-ide">Manta IDE</a> ·
  <strong>Remora</strong> ·
  <a href="https://github.com/givememonkblanc/fin">Fin</a> ·
  <a href="https://github.com/givememonkblanc/manta-lab">Manta Lab</a> ·
  Manta Train (private)
</p>
