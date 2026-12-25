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
        let state_file = dir.path().join("state.sqlite");
        let config_path = dir.path().join("router.json");
        std::fs::write(&op_file, &operator).unwrap();
        std::fs::write(&alice_file, &alice_key).unwrap();
        std::fs::write(&bob_file, &bob_key).unwrap();

        let cfg_json = json!({
            "port": 0,
            "tokenFile": op_file,
            "stateFile": state_file,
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
            url: format!("http://{addr}"),
            server,
            mock,
            embed_calls,
            chat_calls,
        }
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

    // 3. Embeddings succeed twice under rpmLimit = 2, then 3rd returns 429.
    for _ in 0..2 {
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
    assert_eq!(
        *h.embed_calls.lock().unwrap(),
        vec!["up-embed-v1", "up-embed-v1"]
    );

    let limited = c
        .post(format!("{}/v1/embeddings", h.url))
        .header("authorization", format!("Bearer {secret}"))
        .json(&json!({"model": "text-embed", "input": "third"}))
        .send()
        .await
        .unwrap();
    assert_eq!(limited.status().as_u16(), 429);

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
