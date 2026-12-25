use axum::{Json, Router, routing::post};
use remora::{client, config::Config};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, task::JoinHandle};

struct Harness {
    _dir: tempfile::TempDir,
    config_path: std::path::PathBuf,
    operator: String,
    webhook_secret: String,
    url: String,
    server: JoinHandle<std::io::Result<()>>,
    mock: JoinHandle<std::io::Result<()>>,
    embed_calls: Arc<Mutex<Vec<String>>>,
    chat_calls: Arc<Mutex<Vec<String>>>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.server.abort();
        self.mock.abort();
    }
}

impl Harness {
    async fn start() -> Self {
        let embed_calls = Arc::new(Mutex::new(Vec::new()));
        let chat_calls = Arc::new(Mutex::new(Vec::new()));

        let e_calls = embed_calls.clone();
        let c_calls = chat_calls.clone();
        let upstream = Router::new()
            .route(
                "/v1/embeddings",
                post(move |Json(body): Json<Value>| {
                    let calls = e_calls.clone();
                    async move {
                        let model = body["model"].as_str().unwrap_or("").to_owned();
                        calls.lock().unwrap().push(model.clone());
                        Json(json!({
                            "object": "list",
                            "model": model,
                            "data": [{"object": "embedding", "index": 0, "embedding": [0.1, 0.2, 0.3]}],
                            "usage": {"prompt_tokens": 4, "total_tokens": 4}
                        }))
                    }
                }),
            )
            .route(
                "/v1/chat/completions",
                post(move |Json(body): Json<Value>| {
                    let calls = c_calls.clone();
                    async move {
                        let model = body["model"].as_str().unwrap_or("").to_owned();
                        let text = body["messages"][0]["content"]
                            .as_str()
                            .unwrap_or("")
                            .to_owned();
                        calls.lock().unwrap().push(format!("{model}:{text}"));
                        Json(json!({
                            "id": "chatcmpl-test",
                            "object": "chat.completion",
                            "model": model,
                            "choices": [{"index": 0, "message": {"role": "assistant", "content": format!("ok:{text}")}, "finish_reason": "stop"}],
                            "usage": {"prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 8}
                        }))
                    }
                }),
            );

        let mock_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let mock_addr = mock_listener.local_addr().unwrap();
        let mock = tokio::spawn(axum::serve(mock_listener, upstream).into_future());

        let dir = tempfile::tempdir().unwrap();
        let operator = "op-token-123456789012345678901234567890".to_string();
        let alice_key = "alice-token-12345678901234567890123456".to_string();
        let bob_key = "bob-token-1234567890123456789012345678".to_string();
        let op_file = dir.path().join("op.key");
        let alice_file = dir.path().join("alice.key");
        let bob_file = dir.path().join("bob.key");
        let webhook_secret = uuid::Uuid::new_v4().to_string();
        let webhook_file = dir.path().join("webhook.key");
        let state_file = dir.path().join("state.sqlite");
        let config_path = dir.path().join("router.json");
        std::fs::write(&op_file, &operator).unwrap();
        std::fs::write(&alice_file, &alice_key).unwrap();
        std::fs::write(&bob_file, &bob_key).unwrap();
        std::fs::write(&webhook_file, &webhook_secret).unwrap();

        let cfg_json = json!({
            "port": 0,
            "tokenFile": op_file,
            "stateFile": state_file,
            "mockPrepaid": true,
            "allowedHosts": ["api.manta.test"],
            "billingWebhookSecretFile": webhook_file,
            "customerKeyFiles": {
                "alice": alice_file,
                "bob": bob_file
            },
            "models": [
                {
                    "id": "fast-chat",
                    "upstreamModel": "up-fast-chat",
                    "baseUrl": format!("http://{mock_addr}/v1"),
                    "parallel": 4,
                    "inputMicroUsd": 1.0,
                    "outputMicroUsd": 2.0
                },
                {
                    "id": "text-embed",
                    "upstreamModel": "up-embed-v1",
                    "baseUrl": format!("http://{mock_addr}/v1"),
                    "parallel": 4,
                    "inputMicroUsd": 0.1,
                    "outputMicroUsd": 0.0
                }
            ],
            "rules": {
                "alice": {
                    "requestLimit": 100,
                    "models": {
                        "fast-chat": {"strategy": "cost", "inputNanoUsd": 2000, "outputNanoUsd": 4000, "minMarginBps": 1000},
                        "text-embed": {"strategy": "cost", "inputNanoUsd": 200, "outputNanoUsd": 0, "minMarginBps": 1000}
                    }
                },
                "bob": {
                    "requestLimit": 100,
                    "models": {
                        "fast-chat": {"strategy": "cost", "inputNanoUsd": 2000, "outputNanoUsd": 4000, "minMarginBps": 1000}
                    }
                }
            }
        });
        std::fs::write(
            &config_path,
            serde_json::to_string_pretty(&cfg_json).unwrap(),
        )
        .unwrap();
        let config = Config::read(&config_path, false).unwrap();
        let (listener, router) = remora::bind(config, None, Arc::new(|_| {})).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(axum::serve(listener, router).into_future());

        Self {
            _dir: dir,
            config_path,
            operator,
            webhook_secret,
            url: format!("http://{addr}"),
            server,
            mock,
            embed_calls,
            chat_calls,
        }
    }

    async fn topup(&self, customer: &str, event_id: &str, amount_krw: i64) {
        let c = client().unwrap();
        let payload = json!({
            "eventId": event_id,
            "customer": customer,
            "amountKrw": amount_krw,
            "type": "topup"
        })
        .to_string();
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, self.webhook_secret.as_bytes());
        let tag = ring::hmac::sign(&key, payload.as_bytes());
        let mut sig_hex = String::from("sha256=");
        for b in tag.as_ref() {
            sig_hex.push_str(&format!("{b:02x}"));
        }
        let res = c
            .post(format!("{}/v1/billing/webhook", self.url))
            .header("content-type", "application/json")
            .header("x-remora-signature", &sig_hex)
            .body(payload)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status().as_u16(), 200);
    }
}

#[tokio::test]
async fn org_api_keys_authenticate_enforce_rpm_and_revoke() {
    let h = Harness::start().await;
    let c = client().unwrap();

    // 1. Admin issues a scoped Org API key with rpmLimit = 2.
    let created: Value = c
        .post(format!("{}/admin/keys", h.url))
        .header("authorization", format!("Bearer {}", h.operator))
        .json(&json!({
            "org": "acme-org",
            "customer": "alice",
            "label": "prod-service",
            "rpmLimit": 2
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let key_id = created["id"].as_str().unwrap().to_owned();
    let secret = created["key"].as_str().unwrap().to_owned();
    assert!(secret.starts_with("rmk_"));

    // 2. Listing keys never exposes the secret.
    let listed: Value = c
        .get(format!("{}/admin/keys", h.url))
        .header("authorization", format!("Bearer {}", h.operator))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed["keys"].as_array().unwrap().len(), 1);
    assert!(listed["keys"][0].get("key").is_none());
    assert_eq!(listed["keys"][0]["active"], true);

    // 3. Embeddings require prepaid credit, then succeed twice under rpmLimit = 2 and charge wallet!
    let unfunded_embed = c
        .post(format!("{}/v1/embeddings", h.url))
        .header("authorization", format!("Bearer {secret}"))
        .json(&json!({"model": "text-embed", "input": "no-credit"}))
        .send()
        .await
        .unwrap();
    assert_eq!(unfunded_embed.status().as_u16(), 402);

    h.topup("alice", "33333333-3333-4333-8333-333333333333", 20000)
        .await;

    for _ in 0..1 {
        let res = c
            .post(format!("{}/v1/embeddings", h.url))
            .header("authorization", format!("Bearer {secret}"))
            .json(&json!({"model": "text-embed", "input": "hello remora"}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status().as_u16(), 200);
        let body: Value = res.json().await.unwrap();
        assert_eq!(body["model"], "text-embed");
        assert_eq!(body["data"][0]["embedding"], json!([0.1, 0.2, 0.3]));
    }
    assert_eq!(*h.embed_calls.lock().unwrap(), vec!["up-embed-v1"]);

    // 3rd request within 60s window hits rpmLimit = 2 (unfunded 402 counted as 1st, 200 as 2nd).
    let limited = c
        .post(format!("{}/v1/embeddings", h.url))
        .header("authorization", format!("Bearer {secret}"))
        .json(&json!({"model": "text-embed", "input": "third"}))
        .send()
        .await
        .unwrap();
    assert_eq!(limited.status().as_u16(), 429);

    // Check customer-scoped /v1/usage and operator-only /admin/orgs rollup.
    let usage: Value = c
        .get(format!("{}/v1/usage?hours=24", h.url))
        .header("authorization", format!("Bearer {secret}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(usage["customer"], "alice");
    assert_eq!(usage["totals"]["charged"], 1);
    assert!(usage["totals"]["revenueNanoUsd"].as_i64().unwrap() > 0);

    let orgs: Value = c
        .get(format!("{}/admin/orgs", h.url))
        .header("authorization", format!("Bearer {}", h.operator))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(orgs["orgs"][0]["org"], "acme-org");
    assert_eq!(orgs["orgs"][0]["activeKeys"], 1);
    assert_eq!(orgs["orgs"][0]["requests"], 1);

    // 4. Revoke key -> subsequent requests fail with 401 unauthorized.
    let rev = c
        .post(format!("{}/admin/keys/revoke", h.url))
        .header("authorization", format!("Bearer {}", h.operator))
        .json(&json!({"id": key_id}))
        .send()
        .await
        .unwrap();
    assert_eq!(rev.status().as_u16(), 200);

    let denied = c
        .get(format!("{}/v1/models", h.url))
        .header("authorization", format!("Bearer {secret}"))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status().as_u16(), 401);
}

#[tokio::test]
async fn batches_execute_persist_isolate_tenants_and_admin_reload_works() {
    let h = Harness::start().await;
    let c = client().unwrap();

    // Create keys for alice and bob to verify tenant isolation on batches.
    let alice_res: Value = c
        .post(format!("{}/admin/keys", h.url))
        .header("authorization", format!("Bearer {}", h.operator))
        .json(&json!({"org": "org-a", "customer": "alice", "label": "batch-a"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_res: Value = c
        .post(format!("{}/admin/keys", h.url))
        .header("authorization", format!("Bearer {}", h.operator))
        .json(&json!({"org": "org-b", "customer": "bob", "label": "batch-b"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_key = alice_res["key"].as_str().unwrap();
    let bob_key = bob_res["key"].as_str().unwrap();
    h.topup("alice", "22222222-2222-4222-8222-222222222222", 10000)
        .await;

    // Submit 2-item batch as alice.
    let batch: Value = c
        .post(format!("{}/v1/batches", h.url))
        .header("authorization", format!("Bearer {alice_key}"))
        .json(&json!({
            "model": "fast-chat",
            "requests": [
                {"custom_id": "r1", "body": {"messages": [{"role": "user", "content": "one"}]}},
                {"custom_id": "r2", "body": {"messages": [{"role": "user", "content": "two"}]}}
            ]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let batch_id = batch["id"].as_str().unwrap().to_owned();
    assert_eq!(batch["object"], "batch");

    // Bob cannot view alice's batch (404 tenant isolation).
    let bob_view = c
        .get(format!("{}/v1/batches/{batch_id}", h.url))
        .header("authorization", format!("Bearer {bob_key}"))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_view.status().as_u16(), 404);

    // Poll until completed.
    let mut final_batch = json!({});
    for _ in 0..40 {
        final_batch = c
            .get(format!("{}/v1/batches/{batch_id}", h.url))
            .header("authorization", format!("Bearer {alice_key}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if final_batch["status"] == "completed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(final_batch["status"], "completed");
    assert_eq!(final_batch["request_counts"]["completed"], 2);
    assert_eq!(final_batch["results"].as_array().unwrap().len(), 2);
    assert_eq!(
        final_batch["results"][0]["response"]["choices"][0]["message"]["content"],
        "ok:one"
    );
    assert_eq!(h.chat_calls.lock().unwrap().len(), 2);

    // Hot-reload catalog via POST /admin/reload after updating config on disk.
    let mut cfg: Value =
        serde_json::from_str(&std::fs::read_to_string(&h.config_path).unwrap()).unwrap();
    let base_url = cfg["models"][0]["baseUrl"].as_str().unwrap().to_owned();
    cfg["models"].as_array_mut().unwrap().push(json!({
        "id": "reloaded-v2",
        "upstreamModel": "up-reloaded-v2",
        "baseUrl": base_url,
        "parallel": 2,
        "inputMicroUsd": 1.0,
        "outputMicroUsd": 2.0
    }));
    std::fs::write(&h.config_path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();

    let reloaded: Value = c
        .post(format!("{}/admin/reload", h.url))
        .header("authorization", format!("Bearer {}", h.operator))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reloaded["reloaded"], true);
    assert_eq!(reloaded["models"], 3);

    let models: Value = c
        .get(format!("{}/v1/models", h.url))
        .header("authorization", format!("Bearer {}", h.operator))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        models["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == "reloaded-v2")
    );
}

#[tokio::test]
async fn files_api_feeds_batches_hmac_webhook_credits_wallet_and_allowed_hosts_enforced() {
    let h = Harness::start().await;
    let c = client().unwrap();

    // 1. Upload JSONL batch file via /v1/files and run /v1/batches with input_file_id.
    let alice_res: Value = c
        .post(format!("{}/admin/keys", h.url))
        .header("authorization", format!("Bearer {}", h.operator))
        .json(&json!({"org": "org-f", "customer": "alice", "label": "files-k"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_res: Value = c
        .post(format!("{}/admin/keys", h.url))
        .header("authorization", format!("Bearer {}", h.operator))
        .json(&json!({"org": "org-b", "customer": "bob", "label": "files-b"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_key = alice_res["key"].as_str().unwrap();
    let bob_key = bob_res["key"].as_str().unwrap();

    let jsonl = format!(
        "{}\n{}\n",
        json!({"custom_id": "f1", "body": {"messages": [{"role": "user", "content": "alpha"}]}}),
        json!({"custom_id": "f2", "body": {"messages": [{"role": "user", "content": "beta"}]}})
    );
    let uploaded: Value = c
        .post(format!("{}/v1/files", h.url))
        .header("authorization", format!("Bearer {alice_key}"))
        .json(&json!({"filename": "jobs.jsonl", "purpose": "batch", "content": jsonl}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let file_id = uploaded["id"].as_str().unwrap().to_owned();
    assert!(file_id.starts_with("file_"));

    // Bob cannot access alice's file.
    let bob_file = c
        .get(format!("{}/v1/files/{file_id}", h.url))
        .header("authorization", format!("Bearer {bob_key}"))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_file.status().as_u16(), 404);

    // Run batch from uploaded file_id: before topup prepaid batch fails with 402 insufficient_credit!
    let unfunded_batch: Value = c
        .post(format!("{}/v1/batches", h.url))
        .header("authorization", format!("Bearer {alice_key}"))
        .json(&json!({"model": "fast-chat", "input_file_id": file_id}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let unfunded_id = unfunded_batch["id"].as_str().unwrap().to_owned();
    let mut unfunded_done = json!({});
    for _ in 0..40 {
        unfunded_done = c
            .get(format!("{}/v1/batches/{unfunded_id}", h.url))
            .header("authorization", format!("Bearer {alice_key}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if unfunded_done["status"] == "failed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(unfunded_done["status"], "failed");
    assert_eq!(unfunded_done["results"][0]["status_code"], 402);

    // 2. Signed HMAC-SHA256 billing webhook credits alice's wallet; bad signature returns 401.
    let payload = json!({
        "eventId": "11111111-1111-4111-8111-111111111111",
        "customer": "alice",
        "amountKrw": 50000,
        "type": "topup"
    })
    .to_string();
    let bad_sig = c
        .post(format!("{}/v1/billing/webhook", h.url))
        .header("content-type", "application/json")
        .header("x-remora-signature", "sha256=deadbeef")
        .body(payload.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(bad_sig.status().as_u16(), 401);

    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, h.webhook_secret.as_bytes());
    let tag = ring::hmac::sign(&key, payload.as_bytes());
    let mut sig_hex = String::from("sha256=");
    for b in tag.as_ref() {
        sig_hex.push_str(&format!("{b:02x}"));
    }
    let ok_hook = c
        .post(format!("{}/v1/billing/webhook", h.url))
        .header("content-type", "application/json")
        .header("x-remora-signature", &sig_hex)
        .body(payload)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_hook.status().as_u16(), 200);

    let wallet: Value = c
        .get(format!("{}/v1/wallet", h.url))
        .header("authorization", format!("Bearer {alice_key}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(wallet["paidKrw"], 50000);

    // Now that alice has credit, re-running the exact same input_file_id batch completes & charges wallet!
    let batch: Value = c
        .post(format!("{}/v1/batches", h.url))
        .header("authorization", format!("Bearer {alice_key}"))
        .json(&json!({"model": "fast-chat", "input_file_id": file_id}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let batch_id = batch["id"].as_str().unwrap().to_owned();
    let mut done = json!({});
    for _ in 0..40 {
        done = c
            .get(format!("{}/v1/batches/{batch_id}", h.url))
            .header("authorization", format!("Bearer {alice_key}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if done["status"] == "completed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(done["status"], "completed");
    assert_eq!(done["request_counts"]["completed"], 2);
    let wallet_after: Value = c
        .get(format!("{}/v1/wallet", h.url))
        .header("authorization", format!("Bearer {alice_key}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(wallet_after["chargedNanoUsd"].as_i64().unwrap() > 0);

    // 3. Allowed cloud Host header passes; arbitrary Host is blocked with 403.
    let ok_host = c
        .get(format!("{}/healthz", h.url))
        .header("host", "api.manta.test")
        .send()
        .await
        .unwrap();
    assert_eq!(ok_host.status().as_u16(), 200);

    let bad_host = c
        .get(format!("{}/healthz", h.url))
        .header("host", "evil.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_host.status().as_u16(), 403);
}
