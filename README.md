# Remora by Manta

**Route one model name across providers without breaking a customer's region or margin rules.**

Remora is a self-hosted Rust gateway for OpenAI-compatible chat completions. Your app asks for `chat`. You decide where it can run, when to switch providers and how much to charge. Each request has one ledger entry with a breakdown of the attempts behind it.

[한국어](README.ko.md) · [Offline playground](docs/playground.html) · [Routing engine](src/rules.rs) · [Operator console](docs/routing-console.png)

## Try an outage

Download [playground.html](docs/playground.html) and open it in a modern browser. The file works offline. To generate the results yourself, run this from the repository root with Rust, Cargo and a C compiler installed.

```sh
cargo run --locked -p remora -- playground
```

Open the local URL it prints. No provider credentials, model downloads, GPU or payment account required.

![Remora recovers from a Korean provider outage through Japan and records one charge for two attempts](docs/playground.png)

Change one constraint at a time while the Korea provider is down.

| Allowed region | Margin floor | What happens to the same request |
| --- | ---: | --- |
| Both | 15% | Korea returns 503. Japan serves the request. Two attempts, one charge. |
| Korea | 15% | Japan is excluded. The client gets 503 and pays nothing. |
| Both | 50% | Japan falls below the margin floor. No fallback is allowed. |
| Japan | 50% | Neither provider qualifies. The gateway returns 403 before dispatch. |

At startup Remora runs 12 scenarios through the Rust gateway, two loopback mock providers and a fresh in-memory ledger per scenario. It closes those servers before serving the report. Switching controls selects a recorded result. Share your own copy with `./remora playground --html > report.html`.

## Test a routing policy offline

```sh
./remora plan examples/router.json examples/cases.json
```

Edit [the catalog and customer rules](examples/router.json) and [the expected routes](examples/cases.json). Compare exact provider order or a denial code for each request. A mismatch exits with status 1. This command checks seed rules with an empty history. It opens no sockets and reads no credential files or existing ledger.

## Run the API locally

On Unix, the included `./remora` launcher runs Cargo. Use `./remora demo --fail-primary` for a one-shot trace, or start a sandbox for your own client. This example generates two temporary keys without printing them.

```sh
work=$(mktemp -d)
./remora keygen "$work/operator.key"
./remora keygen "$work/customer.key"
REMORA_TOKEN="$(cat "$work/operator.key")" \
REMORA_CUSTOMER_TOKEN="$(cat "$work/customer.key")" \
./remora sandbox --fail-primary
```

Point your client at the printed base URL ending in `/v1`. Load the customer key from the temporary file, select `chat` and send a chat completion. Add `X-Remora-Region: kr` to see the fallback blocked. The operator key opens the local console. Stop the sandbox with Ctrl-C and delete the two temporary files when finished.

Add `--serving` to run through the Rust serving layer with mock vLLM and Ollama workers. A dedicated `metricsTokenFile` grants access to readiness and capacity counters on `GET /metrics`. See [Fin, Manta and Reef integration](docs/ecosystem.md).

## How a route is chosen

1. **Filter** the catalog by account, region, data scope, provider, model capabilities and minimum margin on both input and output prices. Region labels come from your configuration. Verify the actual processing location with each provider.
2. **Rank** eligible routes by priority, cost or recent latency. Preview the decision and rejected candidates with `POST /admin/simulate`.
3. **Dispatch** to at most two eligible providers. A retryable failure can trigger a fallback before streaming starts. Remora never replays a started stream.
4. **Account** for usage, latency and reported costs. A failed attempt with missing usage leaves total profit unknown. The optional prepaid sandbox uses simulated payments.

## Bring your own endpoints

Start with the [customer configuration example](docs/sales-rules.md#파일-설정). Replace the example URLs, model names, prices, regions and absolute paths. Store provider credentials in separate `keyFile` files. Launch with `./remora route /absolute/path/config.json`. The gateway binds to loopback. Keep the operator console and admin endpoints private.

The same router can use HTTP endpoints backed by vLLM, Ollama or the optional [Remora Serving](serving/README.md) process. Local GGUF execution and shared GPU slots live in the serving process. [Runtime boundaries](docs/runtime-and-gpu.md) · [Routing rules](docs/sales-rules.md) · [Benchmark methodology](docs/kpi.md)

## Development

Run `cargo test --workspace --locked` for the mock-based suite. [Contributing](CONTRIBUTING.md) covers the checks and how to refresh the offline example. The [Pretendard font license](src/console/pretendard-OFL.txt) covers the bundled console fonts.

## Route by Arena Fit results

Run `./remora plan examples/adaptive.json examples/adaptive-cases.json` to check six offline cases with synthetic scores. The optional `adaptive` strategy restricts both primary and fallback routes to an operator-approved Arena cohort. Short text favors lower cost. Code, tools and longer conversations favor higher pass counts. Existing policy, recent failures and capacity still apply.

Map Remora route IDs to exact Arena model IDs in a JSON object. Pipe one Arena `/api/fit?id=...` response to `./remora arena-fit fin map.json` or use the `manta` role. Review the resulting `arena` object in the routing console before publishing. The scores are pinned to the rule version. Remora uses local request heuristics and runtime health, and Reef displays aggregate selection counts. See the [setup guide in Korean](docs/adaptive.md).

### Verify responses before delivery

Set `arena.qualityReference` to an approved route ID to enable local output checks on one adaptive offer. A rejected generation may be retried once on that reference, within existing provider restrictions and the two-attempt limit. The gateway checks completion, JSON shape, declared function calls and common schema constraints. It cannot establish factual correctness or authorize a tool. Structured refusals and content filters never trigger a quality retry. This opt-in mode buffers up to 2,000,000 bytes, including streaming responses, before delivery. Use a separate alias if clients require immediate streaming. Inspect `plan.qualityRetry` and per-attempt ledger costs before rollout.

To exercise the verifier against 11 injected structural faults, three meaning-level faults and four controls, run `bun examples/quality-check.mjs "$PWD/target/debug/remora"` after `cargo build -p remora`. This uses a loopback mock and disposable credentials. The fact case uses a caller-supplied answer. Arithmetic and lookup keys are checked locally. Its timings include local database writes and do not predict hosted inference latency.

#### Semantic checks

With `qualityReference` enabled, Remora checks exact integer expressions and simple lookup keys locally. An app can bind a trusted fact with `"remora_verify":{"answer":"Oslo"}` or an exact action with `"remora_verify":{"tool":"lookup","arguments":{"key":"blue"}}`. The gateway removes this top-level field before sending any model request. These assertions do not authorize execution.

To request independent review, add `semanticJudge` to the Arena object. Choose a third approved route in the same alias, with a different upstream model from every generator. The judge never generates the delivered answer. It may receive the last user question, proposed answer and proposed tool arguments, so enable it only for workloads permitted to share that data. Its decision is fallible. Missing context or an unavailable judge can block delivery. Review attempts add provider cost and latency. See [the operating guide](docs/adaptive.md).
