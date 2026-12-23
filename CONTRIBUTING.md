# Working on Remora

Use a Rust toolchain with edition 2024 support, rustfmt, Clippy and a C compiler for bundled SQLite. Run these commands from the workspace root.

```sh
cargo fmt --all --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
```

Use loopback mocks on ephemeral ports. The tests need no provider accounts, GPUs or payment services. Keep keys, prompt bodies, responses and real ledger files out of logs, screenshots and bug reports.

## Where to start

| Change | Implementation | Regression coverage |
| --- | --- | --- |
| Filtering, price floors or ordering | [Rules](src/rules.rs) | [Customer routing](tests/commerce.rs) |
| Retry boundaries or streaming | [Proxy](src/proxy.rs) | [Router](tests/router.rs) |
| A playground scenario | [Playground](src/playground/mod.rs) | [Offline report](tests/playground.rs) |
| Local model lifecycle | [Serving](serving/src/main.rs) | [Serving tests](serving/tests/serving.rs) |

For a routing change, include a case where the policy permits a fallback and one where it must block it. Check the number of provider attempts and customer charges. Include the expected and actual HTTP status in a bug report.

If an intentional change affects the report, run `./remora playground --html > docs/playground.html`, review the new results in both languages and rerun the suite. The offline report test compares the file with a fresh set of local runs.
