use remora::client;
use serde_json::{Value, json};
use std::{fs, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    time::timeout,
};
use uuid::Uuid;

struct Sandbox {
    process: Child,
    base: String,
    metrics: String,
    operator: String,
    customer: String,
    monitor: String,
}

impl Sandbox {
    async fn start() -> Self {
        let key = || Uuid::new_v4().to_string();
        let (operator, customer, monitor) = (key(), key(), key());
        let mut process = Command::new(env!("CARGO_BIN_EXE_remora"))
            .env_clear()
            .env("REMORA_TOKEN", &operator)
            .env("REMORA_CUSTOMER_TOKEN", &customer)
            .env("REMORA_METRICS_TOKEN", &monitor)
            .args(["sandbox", "--serving", "--fail-primary"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
        let base = lines.next_line().await.unwrap().unwrap();
        let _console = lines.next_line().await.unwrap().unwrap();
        let metrics = lines
            .next_line()
            .await
            .unwrap()
            .unwrap()
            .strip_prefix("Remora Serving · ")
            .unwrap()
            .to_owned();
        for url in [&base, &metrics] {
            assert!(url.starts_with("http://127.0.0.1:"));
        }
        process.stdout = Some(lines.into_inner().into_inner());
        Self {
            process,
            base,
            metrics,
            operator,
            customer,
            monitor,
        }
    }
    async fn verify(mut self) {
        let http = client().unwrap();
        for (endpoint, service) in [(&self.base, "remora"), (&self.metrics, "manta-serve")] {
            let origin = reqwest::Url::parse(endpoint).unwrap();
            let health = http
                .get(origin.join("/healthz").unwrap())
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            assert_eq!(health, json!({"status":"ok", "service":service}));
        }
        let models = http
            .get(&self.metrics)
            .bearer_auth(&self.monitor)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let rows = models["models"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert!(row["ready"].is_boolean());
            for name in [
                "active",
                "parallel",
                "waiting",
                "queue",
                "completed",
                "failed",
                "timedOut",
                "cancelled",
                "rejected",
            ] {
                assert!(row[name].is_u64());
            }
        }
        assert_eq!(rows[0]["failed"], 1);
        assert_eq!(rows[1]["completed"], 1);
        let url = format!("{}/admin/ledger", self.base.trim_end_matches("/v1"));
        let ledger = http
            .get(url)
            .bearer_auth(&self.operator)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(ledger["customers"][0]["charged"], 1);
        assert_eq!(ledger["customers"][0]["revenueNanoUsd"], 33000);
        assert_eq!(ledger["recent"][0]["http"], 503);
        assert_eq!(ledger["recent"][1]["http"], 200);
        self.process.start_kill().unwrap();
        let out = self.process.wait_with_output().await.unwrap();
        let logs = String::from_utf8(out.stdout).unwrap();
        assert!(out.stderr.is_empty());
        assert_eq!(logs.lines().count(), 2);
        for secret in [
            &self.operator[..],
            &self.customer,
            &self.monitor,
            "private-marker",
            "모의 응답",
            "private_tool",
        ] {
            assert!(!logs.contains(secret) && !ledger.to_string().contains(secret));
        }
    }
}

#[tokio::test]
async fn agent_tool_catalog_does_not_trigger_a_tool_or_double_charge() {
    timeout(Duration::from_secs(15), async {
        let sandbox = Sandbox::start().await;
        let output = client()
            .unwrap()
            .post(format!("{}/chat/completions", sandbox.base))
            .bearer_auth(&sandbox.customer)
            .json(&json!({"model":"chat","stream":true,"max_tokens":4096,
                "messages":[{"role":"user","content":"private-marker"}],
                "tools":[{"type":"function","function":{"name":"private_tool"}}]}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(
            output.contains("모의 응답")
                && output.contains("[DONE]")
                && !output.contains("tool_calls")
        );
        sandbox.verify().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires REMORA_TEST_MANTA_BIN pointing to a local Manta executable"]
async fn native_manta_acp_turn() {
    timeout(Duration::from_secs(25), async {
        let sandbox = Sandbox::start().await;
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        let config = root.path().join("config/rustcode");
        let outbox = root.path().join("data/rustcode/reef-outbox");
        for path in [&work, &config, &outbox] {
            fs::create_dir_all(path).unwrap()
        }
        fs::write(
            config.join("config.toml"),
            "max_steps=2\n[budget]\nmax_model_attempts=1\ntimeout_secs=15\n",
        )
        .unwrap();
        let bin = fs::canonicalize(std::env::var_os("REMORA_TEST_MANTA_BIN").unwrap()).unwrap();
        let mut manta = Command::new(bin)
            .env_clear()
            .current_dir(&work)
            .env("HOME", root.path())
            .env("XDG_CONFIG_HOME", root.path().join("config"))
            .env("XDG_DATA_HOME", root.path().join("data"))
            .env("OPENAI_API_KEY", &sandbox.customer)
            .args([
                "--acp",
                "--backend",
                "native",
                "--provider",
                "openai",
                "--model",
                "chat",
                "--base-url",
                &sandbox.base,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut input = manta.stdin.take().unwrap();
        let mut lines = BufReader::new(manta.stdout.take().unwrap()).lines();
        let mut session = Value::Null;
        for (id, method) in [(1, "initialize"), (2, "session/new"), (3, "session/prompt")] {
            let params = match id {
                1 => json!({"protocolVersion":1,"clientCapabilities":{}}),
                2 => json!({"cwd":work,"mcpServers":[]}),
                _ => {
                    json!({"sessionId":session,"prompt":[{"type":"text","text":"private-marker"}]})
                }
            };
            let rpc = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
            input
                .write_all(format!("{rpc}\n").as_bytes())
                .await
                .unwrap();
            loop {
                let msg: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_ne!(msg["method"], "session/request_permission");
                if msg["id"] != id {
                    continue;
                }
                assert!(msg["error"].is_null());
                let result = &msg["result"];
                if id == 2 {
                    session = result["sessionId"].clone();
                    assert!(session.is_string());
                }
                if id == 3 {
                    assert_eq!(result["stopReason"], "end_turn");
                    let run = &result["_meta"]["manta"];
                    assert_eq!(run["outcome"], "turn_finished");
                    assert_eq!(run["usage"]["model_attempts"], 1);
                    assert_eq!(run["usage"]["tool_calls"], 0);
                    assert_eq!(run["usage"]["tokens"], 10);
                }
                break;
            }
        }
        drop(input);
        manta.wait().await.unwrap();
        let batches = fs::read_dir(outbox)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(batches.len(), 1);
        let batch = fs::read_to_string(batches[0].path()).unwrap();
        assert!(!batch.contains("private-marker") && !batch.contains(&sandbox.customer));
        let batch: Value = serde_json::from_str(&batch).unwrap();
        assert_eq!(
            batch["spans"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["phase"] == "model")
                .count(),
            1
        );
        sandbox.verify().await;
    })
    .await
    .unwrap();
}
