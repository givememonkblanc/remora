use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use remora::{client, config::Config};
use serde_json::{Value, json};
use std::{
    fs,
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, process::Command, task::JoinSet};
use uuid::Uuid;

#[derive(Default)]
struct Fixture {
    url: String,
    token: String,
    upstream: String,
    attempts: Arc<Mutex<Vec<Value>>>,
    calls: Arc<Mutex<Vec<String>>>,
    tokenized: Arc<Mutex<Vec<Value>>>,
    generations: Arc<Mutex<Vec<Value>>>,
    tasks: JoinSet<std::io::Result<()>>,
}

impl Fixture {
    async fn new(mode: &'static str) -> Self {
        Self::configured(mode, |_| {}).await
    }
    async fn configured(mode: &'static str, configure: impl FnOnce(&mut Config)) -> Self {
        let mut f = Self {
            token: Uuid::new_v4().to_string(),
            ..Default::default()
        };
        let calls = f.calls.clone();
        let tokenized = f.tokenized.clone();
        let generations = f.generations.clone();
        let mock=Router::new()
            .route("/worker/tokenize",post(move |headers:HeaderMap,Json(body):Json<Value>|{
                let tokenized=tokenized.clone();
                async move {
                    if headers.get("authorization").is_none_or(|v| v!="Bearer worker-secret"){
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    tokenized.lock().unwrap().push(body);
                    if mode=="context-error" {
                        return Json(json!({"private":"private diagnostic"})).into_response();
                    }
                    Json(json!({"count":60,"max_model_len":if mode=="context-small"{80}else{256}})).into_response()
                }
            }))
            .route("/worker/health",get(move|| async move {if mode=="down"{StatusCode::SERVICE_UNAVAILABLE}else{StatusCode::OK}}))
            .route("/worker/api/ps",get(move||async move{
                if mode=="unknown"{return StatusCode::SERVICE_UNAVAILABLE.into_response();}
                let models=if mode=="cold"{json!([])}else{json!([{"name":"b:latest","size_vram":4096}])};
                Json(json!({"models":models})).into_response()
            }))
            .route("/worker/v1/models",get(||async{Json(json!({"data":[{"id":"a"},{"id":"b:latest"}]}))}))
            .route("/worker/v1/chat/completions",post(move|headers:HeaderMap,Json(body):Json<Value>|{
                let calls=calls.clone();
                let generations=generations.clone();
                async move {
                    if headers.get("authorization").is_none_or(|v|v!="Bearer worker-secret"){return StatusCode::UNAUTHORIZED.into_response();}
                    let id=body["model"].as_str().unwrap();
                    calls.lock().unwrap().push(id.to_owned());
                    generations.lock().unwrap().push(body.clone());
                    if id=="a" && matches!(mode,"503"|"400"|"stop"|"429"|"context-busy"|"local"){
                        let mut res=(StatusCode::from_u16(mode.parse().unwrap_or(503)).unwrap(),"private diagnostic").into_response();
                        if mode=="stop" {res.headers_mut().insert("x-remora-fallback","stop".parse().unwrap());}
                        return res;
                    }
                    let tool=body["tools"][0]["function"]["name"].as_str();
                    let msg=if let Some(name)=tool {json!({"tool_calls":[{"index":0,"id":"private-id","type":"function","function":{"name":name,"arguments":"{}"}}]})}
                        else{json!({"content":"private response"})};
                    let reason=if tool.is_some(){"tool_calls"}else{"stop"};
                    let usage=json!({"prompt_tokens":8,"completion_tokens":2});
                    if body["stream"]==true {
                        let frame=json!({"choices":[{"index":0,"delta":msg,"finish_reason":reason}]});
                        let mut text=format!("data: {frame}\r\n\r\n");
                        if body["stream_options"]["include_usage"]==true{
                            text.push_str(&format!("data: {}\n\n",json!({"choices":[],"usage":usage})));
                        }
                        if mode!="truncated"{text.push_str("data: [DONE]\n\n");}
                        return ([("content-type","text/event-stream; charset=utf-8")],text).into_response();
                    }
                    Json(json!({"model":id,"choices":[{"message":msg,"finish_reason":reason}],"usage":usage})).into_response()
                }
            }));
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        f.upstream = format!("http://{}/worker/v1", listener.local_addr().unwrap());
        f.tasks.spawn(axum::serve(listener, mock).into_future());
        let mut config:Config=serde_json::from_value(json!({"tokenFile":"","localOnly":mode=="local","models":[
            {"id":"v","runtime":"vllm","provider":"worker-a","dataScope":if mode=="context-blocked"{"external"}else{"local"},
             "contextWindow":mode.starts_with("context").then_some(100),
             "upstreamModel":"a","tools":true,"baseUrl":f.upstream,"inputMicroUsd":1,"outputMicroUsd":2},
            {"id":"o","runtime":"ollama","provider":"worker-b","upstreamModel":"b:latest","baseUrl":f.upstream,"warmOnly":mode=="cold",
             "streaming":mode!="unknown","inputMicroUsd":2,"outputMicroUsd":3}
        ],"aliases":{"chat":["v","o"],"reverse":["o","v"]}})).unwrap();
        config.token = f.token.clone();
        configure(&mut config);
        for model in &mut config.models {
            model.key = "worker-secret".into();
        }
        config.validate(false).unwrap();
        let log = f.attempts.clone();
        let (listener, app) =
            remora::bind(config, None, Arc::new(move |v| log.lock().unwrap().push(v)))
                .await
                .unwrap();
        f.url = format!("http://{}", listener.local_addr().unwrap());
        f.tasks.spawn(axum::serve(listener, app).into_future());
        f
    }
    fn chat(&self, model: &str, mut body: Value) -> reqwest::RequestBuilder {
        body["model"] = json!(model);
        if body.get("messages").is_none() {
            body["messages"] = json!([{"role":"user","content":"private prompt"}]);
        }
        client()
            .unwrap()
            .post(format!("{}/v1/chat/completions", self.url))
            .bearer_auth(&self.token)
            .json(&body)
    }
    async fn get(&self, path: &str) -> Value {
        client()
            .unwrap()
            .get(format!("{}{path}", self.url))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn region_limits_discovery_direct_calls_and_tokenization() {
    let f = Fixture::configured("context-busy", |c| {
        c.allowed_regions = Some(vec!["KR".into()]);
        c.models[0].region = Some("jp".into());
        c.models[1].region = Some("kr".into());
        c.aliases.insert("jp-only".into(), vec!["v".into()]);
    })
    .await;
    let models = f.get("/v1/models").await;
    let ids: Vec<_> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["chat", "reverse", "o"]);
    let metrics = f.get("/metrics").await;
    assert_eq!(metrics["models"].as_array().unwrap().len(), 1);
    assert_eq!(metrics["models"][0]["region"], "kr");
    for (request, status) in [
        (f.chat("v", json!({})), 403),
        (
            f.chat("chat", json!({})).header("x-remora-region", "jp"),
            403,
        ),
        (
            f.chat("chat", json!({}))
                .header("x-remora-local-only", "true"),
            403,
        ),
        (
            f.chat("chat", json!({})).header("x-remora-region", "kr,jp"),
            400,
        ),
        (
            f.chat("chat", json!({}))
                .header("x-remora-region", "kr")
                .header("x-remora-region", "jp"),
            400,
        ),
    ] {
        assert_eq!(request.send().await.unwrap().status(), status);
    }
    assert!(f.calls.lock().unwrap().is_empty());
    let res = f
        .chat("chat", json!({"provider":{"order":["worker-a"]}}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(*f.calls.lock().unwrap(), ["b:latest"]);
    assert!(f.tokenized.lock().unwrap().is_empty());
    let untagged = Fixture::new("ok").await;
    assert_eq!(
        untagged
            .chat("chat", json!({}))
            .header("x-remora-region", "kr")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert!(untagged.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn region_filter_precedes_the_two_attempt_limit() {
    let f = Fixture::configured("503", |c| {
        c.models[0].region = Some("KR".into());
        c.models[1].region = Some("jp".into());
        for (id,wire) in [("busy","a"),("ready","b:latest")] {
            c.models.push(serde_json::from_value(json!({"id":id,"region":"kr","upstreamModel":wire,"baseUrl":c.models[0].base_url})).unwrap());
        }
        c.aliases.insert("pool".into(), ["v","o","ready"].map(String::from).to_vec());
        c.aliases.insert("cap".into(), ["v","o","busy","ready"].map(String::from).to_vec());
    }).await;
    for (alias, status, expected) in [
        ("chat", 503, vec!["a"]),
        ("pool", 200, vec!["a", "b:latest"]),
        ("cap", 503, vec!["a", "a"]),
    ] {
        let res = f
            .chat(alias, json!({}))
            .header("x-remora-region", "Kr")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), status);
        assert_eq!(std::mem::take(&mut *f.calls.lock().unwrap()), expected);
    }
    assert!(
        f.attempts
            .lock()
            .unwrap()
            .iter()
            .filter(|v| v["phase"] != "model")
            .all(|v| v["region"] == "kr")
    );
}

#[test]
fn invalid_region_policies_do_not_disable_restrictions() {
    for regions in [
        json!(null),
        json!([]),
        json!([""]),
        json!(["us--east"]),
        json!(["kr,jp"]),
    ] {
        let value = json!({"models":[{"id":"v","baseUrl":"https://example.invalid/v1"}],"tokenFile":"","allowedRegions":regions});
        if let Ok(mut c) = serde_json::from_value::<Config>(value) {
            c.token = Uuid::new_v4().to_string();
            assert!(c.validate(false).is_err());
        }
    }
}

#[tokio::test]
async fn authentication_and_validation_precede_inference() {
    let f = Fixture::new("ok").await;
    assert_eq!(
        client()
            .unwrap()
            .get(format!("{}/v1/models", f.url))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        f.get("/v1/models").await["data"].as_array().unwrap().len(),
        4
    );
    for (request, code) in [
        (f.chat("bad", json!({})), 404),
        (f.chat("chat", json!({"messages":[]})), 400),
        (
            f.chat("chat", json!({})).header("x-trace-id", "private"),
            400,
        ),
        (
            f.chat("chat", json!({}))
                .header("origin", "https://external.invalid"),
            403,
        ),
    ] {
        assert_eq!(request.send().await.unwrap().status(), code);
    }
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn fallback_cost_trace_and_privacy() {
    for mode in ["503", "429"] {
        let f = Fixture::new(mode).await;
        let trace = Uuid::new_v4().to_string();
        let res = f
            .chat("chat", json!({}))
            .header("x-trace-id", &trace)
            .send()
            .await
            .unwrap();
        assert_eq!(res.headers()["x-trace-id"], trace);
        assert_eq!(res.json::<Value>().await.unwrap()["model"], "b:latest");
        let events = f.attempts.lock().unwrap();
        assert_eq!(events.len(), 3);
        assert!(events.iter().all(|v| v["trace"] == trace));
        assert_eq!(events[1]["estimatedMicroUsd"], 22.);
        assert_eq!(events[2]["phase"], "model");
        assert_eq!(events[2]["input"], 8);
        let summary = serde_json::to_string(&*events).unwrap();
        for marker in ["private", "worker-secret", &f.token] {
            assert!(!summary.contains(marker));
        }
    }
}

#[tokio::test]
async fn permanent_failure_and_fixed_model_never_retry() {
    for (mode, model) in [("stop", "chat"), ("400", "chat"), ("503", "v")] {
        let f = Fixture::new(mode).await;
        let res = f.chat(model, json!({})).send().await.unwrap();
        assert!(!res.status().is_success());
        assert!(!res.text().await.unwrap().contains("private"));
        assert_eq!(*f.calls.lock().unwrap(), ["a"]);
    }
}

#[tokio::test]
async fn tool_history_and_streaming_filter_candidates() {
    let f = Fixture::new("ok").await;
    let request = json!({"stream":true,"tools":[{"type":"function","function":{"name":"private_tool"}}],"stream_options":{"include_usage":true}});
    let text = f
        .chat("reverse", request)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(text.contains("private_tool") && text.contains("[DONE]"));
    assert_eq!(
        f.chat(
            "o",
            json!({"messages":[{"role":"tool","content":"private"}]})
        )
        .send()
        .await
        .unwrap()
        .status(),
        400
    );
    assert_eq!(*f.calls.lock().unwrap(), ["a"]);
    let log = f.attempts.lock().unwrap();
    assert_eq!(log[0]["estimatedMicroUsd"], 12.);
    assert_eq!(log[1]["calls"], 1);
    assert!(!serde_json::to_string(&*log).unwrap().contains("private"));
}

#[tokio::test]
async fn interrupted_sse_does_not_replay_or_invent_usage() {
    let f = Fixture::new("truncated").await;
    if let Ok(res) = f.chat("chat", json!({"stream":true})).send().await {
        assert!(res.bytes().await.is_err());
    }
    assert_eq!(*f.calls.lock().unwrap(), ["a"]);
    let log = f.attempts.lock().unwrap();
    assert_eq!(log[0]["result"], "interrupted");
    assert!(log[0]["estimatedMicroUsd"].is_null());
}

#[tokio::test]
async fn health_and_warm_policy() {
    let f = Fixture::new("down").await;
    assert_eq!(
        f.chat("chat", json!({})).send().await.unwrap().status(),
        200
    );
    assert_eq!(*f.calls.lock().unwrap(), ["b:latest"]);
    let metrics = f.get("/metrics").await;
    assert_eq!(metrics["models"][0]["ready"], false);
    assert_eq!(metrics["models"][1]["vramBytes"], 4096);
    for mode in ["unknown", "cold"] {
        let f = Fixture::new(mode).await;
        let metrics = f.get("/metrics").await;
        assert_eq!(
            metrics["models"][1]["loaded"],
            if mode == "cold" {
                json!(false)
            } else {
                Value::Null
            }
        );
        assert_eq!(
            f.chat("o", json!({"stream":mode=="unknown"}))
                .send()
                .await
                .unwrap()
                .status(),
            if mode == "cold" { 503 } else { 400 }
        );
        assert!(f.calls.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn check_cli_exercises_real_http_and_returns_status_without_payloads() {
    let f = Fixture::new("ok").await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let key = dir.path().join("key");
    let token = dir.path().join("token");
    fs::write(&key, "worker-secret").unwrap();
    fs::write(&token, &f.token).unwrap();
    for (wire, expected) in [("a", 0), ("missing", 1)] {
        fs::write(
            &path,
            json!({"tokenFile":token,"models":[{"id":"local","upstreamModel":wire,
            "runtime":"vllm","baseUrl":f.upstream,"keyFile":key,"tools":true}]})
            .to_string(),
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_remora"))
            .env_clear()
            .arg("check")
            .arg(&path)
            .output()
            .await
            .unwrap();
        assert_eq!(output.status.code(), Some(expected));
        let ok = expected == 0;
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            json!({"model":"local","runtime":"vllm","ok":ok,
            "checks":{"json":ok,"sse":ok,"sse-tools":ok}})
        );
        assert!(output.stderr.is_empty());
    }
}

#[test]
fn config_rejects_invalid_endpoints_and_cross_layer_settings() {
    let base = json!({"id":"a","baseUrl":"https://example.invalid/v1"});
    let validate = |item: Value, serving: bool, allocations: Value| {
        let mut config: Config = serde_json::from_value(
            json!({"tokenFile":"","models":[item],"allocations":allocations}),
        )?;
        config.token = Uuid::new_v4().to_string();
        config.validate(serving)
    };
    assert!(validate(base.clone(), false, Value::Null).is_ok());
    for override_fields in [
        json!({"runtime":"unknown"}),
        json!({"dataScope":"guess"}),
        json!({"runtime":"ollama","contextWindow":1024}),
        json!({"runtime":"vllm","contextWindow":0}),
        json!({"runtime":"vllm","warmOnly":true}),
        json!({"baseUrl":"http://external.invalid/v1"}),
        json!({"runtime":"ollama","baseUrl":"https://worker.invalid"}),
        json!({"baseUrl":"https://user:pass@worker.invalid/v1"}),
        json!({"baseUrl":"https://worker.invalid/v1?key=secret"}),
        json!({"gguf":"/missing"}),
        json!({"allocation":"missing"}),
        json!({"inputMicroUsd":-1}),
        json!({"queueMs":0}),
        json!({"parallel":0}),
    ] {
        let mut model = base.clone();
        model
            .as_object_mut()
            .unwrap()
            .extend(override_fields.as_object().unwrap().clone());
        assert!(validate(model, false, Value::Null).is_err());
    }
    let mut allocated = base;
    allocated["allocation"] = json!("gpu");
    assert!(validate(allocated.clone(), false, json!({"gpu":1})).is_err());
    assert!(validate(allocated.clone(), true, json!({"gpu":0})).is_err());
    assert!(validate(allocated.clone(), true, json!({"other":1})).is_err());
    assert!(validate(allocated, true, json!({"gpu":1})).is_ok());
}

#[test]
fn bad_config_never_prints_raw_input() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("broken");
    fs::write(&path, "private invalid configuration").unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_remora"))
        .env_clear()
        .arg("route")
        .arg(path)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("private"));
}

#[tokio::test]
async fn request_policy_narrows_alias_and_is_stripped_from_upstream_requests() {
    let f = Fixture::new("503").await;
    for policy in [
        json!({"only":["worker-b"]}),
        json!({"order":["worker-b","worker-a"]}),
    ] {
        let res = f
            .chat("chat", json!({"provider":policy}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.json::<Value>().await.unwrap()["model"], "b:latest");
    }
    let response = f
        .chat("chat", json!({"provider":{"allow_fallbacks":false}}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
    let response = f
        .chat(
            "reverse",
            json!({"provider":{"order":["worker-a"],"allow_fallbacks":false}}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
    assert_eq!(*f.calls.lock().unwrap(), ["b:latest", "b:latest", "a", "a"]);
    assert!(
        f.generations
            .lock()
            .unwrap()
            .iter()
            .all(|b| b.get("provider").is_none())
    );
    for invalid in [
        json!({"only":[]}),
        json!({"only":["unknown"]}),
        json!({"only":null}),
        json!({"order":"worker-b"}),
        json!({"allow_fallbacks":"false"}),
        json!({"unsupported":true}),
        json!({"order":["unknown"],"allow_fallbacks":false}),
    ] {
        let response = f
            .chat("chat", json!({"provider":invalid}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
    }
    assert_eq!(
        f.chat("v", json!({"provider":{"only":["worker-b"]}}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(f.calls.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn local_policy_applies_to_fixed_routes_fallback_listing_and_tokenization() {
    for (mode, value) in [("503", "true"), ("local", "false")] {
        let f = Fixture::new(mode).await;
        for (id, status) in [("chat", 503), ("o", 403)] {
            let res = f
                .chat(id, json!({}))
                .header("x-remora-local-only", value)
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), status);
        }
        assert_eq!(*f.calls.lock().unwrap(), ["a"]);
        let res = client()
            .unwrap()
            .get(format!("{}/metrics", f.url))
            .bearer_auth(&f.token)
            .header("x-remora-local-only", value)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(res["models"].as_array().unwrap().len(), 1);
        assert_eq!(res["models"][0]["dataScope"], "local");
    }
    let f = Fixture::new("context-blocked").await;
    for (value, status) in [("true", 403), ("invalid", 400)] {
        let res = f
            .chat("chat", json!({}))
            .header("x-remora-local-only", value)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), status);
    }
    assert!(f.tokenized.lock().unwrap().is_empty());
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn context_counts_tools_and_enforces_both_worker_and_config_limits() {
    for (mode, room) in [("context", 40), ("context-small", 20)] {
        let f = Fixture::new(mode).await;
        let body = json!({"provider":{"only":["worker-a"]},"max_completion_tokens":room,
            "tools":[{"type":"function","function":{"name":"private_tool"}}],"user":"private user"});
        assert_eq!(f.chat("chat", body).send().await.unwrap().status(), 200);
        {
            let calls = f.tokenized.lock().unwrap();
            assert_eq!(calls[0]["model"], "a");
            assert_eq!(calls[0]["tools"][0]["function"]["name"], "private_tool");
            assert!(calls[0].get("user").is_none() && calls[0].get("provider").is_none());
        }
        let res = f
            .chat("v", json!({"max_tokens":room+1}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 400);
        assert_eq!(
            res.json::<Value>().await.unwrap()["error"]["code"],
            "context_length_exceeded"
        );
        let res = f
            .chat("chat", json!({"max_tokens":room+1}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.json::<Value>().await.unwrap()["model"], "b:latest");
        assert_eq!(*f.calls.lock().unwrap(), ["a", "b:latest"]);
        assert!(
            !serde_json::to_string(&*f.attempts.lock().unwrap())
                .unwrap()
                .contains("private")
        );
        assert_eq!(f.get("/metrics").await["models"][0]["active"], 0);
    }
}

#[tokio::test]
async fn token_limit_is_scoped_to_one_attempt_and_missing_counts_fail_closed() {
    let f = Fixture::new("context-busy").await;
    assert_eq!(
        f.chat("chat", json!({})).send().await.unwrap().status(),
        200
    );
    {
        let sent = f.generations.lock().unwrap();
        assert_eq!(sent[0]["max_tokens"], 40);
        assert!(sent[1].get("max_tokens").is_none());
    }
    let f = Fixture::new("context-error").await;
    let res = f.chat("v", json!({})).send().await.unwrap();
    assert_eq!(res.status(), 503);
    assert!(!res.text().await.unwrap().contains("private"));
    for body in [
        json!({"max_tokens":0}),
        json!({"max_tokens":3,"max_completion_tokens":4}),
        json!({"max_tokens":-1}),
    ] {
        assert_eq!(f.chat("v", body).send().await.unwrap().status(), 400);
    }
    assert_eq!(f.tokenized.lock().unwrap().len(), 1);
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn metrics_count_reported_cost_separately_from_missing_usage() {
    let f = Fixture::new("503").await;
    for body in [
        json!({"stream":true}),
        json!({}),
        json!({"stream":true,"stream_options":{"include_usage":true}}),
    ] {
        let res = f.chat("chat", body).send().await.unwrap();
        assert_eq!(res.status(), 200);
        res.bytes().await.unwrap();
    }
    let metrics = f.get("/metrics").await;
    let primary = &metrics["models"][0];
    assert_eq!(primary["failed"], 3);
    assert_eq!(primary["usageMissing"], 0);
    assert!(primary["estimatedMicroUsd"].is_null());
    let backup = &metrics["models"][1];
    assert_eq!(backup["fallbackAttempts"], 3);
    assert_eq!(backup["usageReported"], 2);
    assert_eq!(backup["usageMissing"], 1);
    assert_eq!(backup["inputTokens"], 16);
    assert_eq!(backup["outputTokens"], 4);
    assert_eq!(backup["estimatedMicroUsd"], 44.);
    assert_eq!(backup["pricedRequests"], 2);
    assert_eq!(backup["firstTokenSamples"], 3);
    assert!(backup["attemptMs"].is_u64());
    assert!(backup["firstTokenMs"].is_u64());
    for secret in ["private", "worker-secret", &f.token] {
        assert!(!metrics.to_string().contains(secret));
    }
}

#[tokio::test]
async fn console_login_is_scoped_and_one_failover_is_one_request() {
    let f = Fixture::new("503").await;
    let client = client().unwrap();
    let page = format!("{}/console", f.url);
    let history = format!("{page}?page=requests");
    let login = || {
        client
            .post(format!("{page}/login"))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(format!("token={}", f.token))
    };
    let public = client.get(&page).send().await.unwrap();
    assert_eq!(public.headers()["cache-control"], "no-store");
    let unauth = public.text().await.unwrap();
    assert!(unauth.contains("Remora 로그인"));
    assert!(!unauth.contains("worker-secret") && !unauth.contains("worker-a"));
    assert_eq!(login().send().await.unwrap().status(), 403);
    assert_eq!(
        login()
            .header("origin", "https://example.invalid")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let result = login().header("origin", &f.url).send().await.unwrap();
    assert_eq!(result.status(), 303);
    let set = result.headers()["set-cookie"].to_str().unwrap();
    assert!(
        set.contains("HttpOnly")
            && set.contains("SameSite=Strict")
            && set.contains("Path=/console")
    );
    assert!(!set.contains(&f.token));
    let cookie = set.split(';').next().unwrap();
    let get = |url: &str| client.get(url).header("cookie", cookie);
    assert_eq!(
        get(&format!("{}/metrics", f.url))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let initial = get(&page).send().await.unwrap().text().await.unwrap();
    assert!(initial.contains("실시간 데이터") && initial.contains("worker-a"));
    assert!(initial.contains("모델 또는 공급자 검색"));
    let overview = get(&format!("{page}?page=overview"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(overview.contains("선택한 기간에 완료된 요청이 없습니다"));
    let trace = Uuid::new_v4().to_string();
    let result = f
        .chat("chat", json!({}))
        .header("x-trace-id", &trace)
        .send()
        .await
        .unwrap();
    assert_eq!(result.status(), 200);
    let logged = get(&history).send().await.unwrap().text().await.unwrap();
    assert_eq!(logged.matches(&trace).count(), 1);
    assert!(logged.contains("성공 · 전환"));
    for secret in ["private", "worker-secret", &f.token] {
        assert!(!logged.contains(secret));
    }
    let response = client
        .post(format!("{page}/logout"))
        .header("origin", &f.url)
        .header("cookie", cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 303);
    let stale = get(&history).send().await.unwrap().text().await.unwrap();
    assert!(stale.contains("Remora 로그인") && !stale.contains(&trace));
}

#[tokio::test]
async fn console_catalog_search_filters_sort_and_compare() {
    let f = Fixture::new("ok").await;
    let catalog = async |query: &str| {
        let url = format!("{}/console?demo=true&{query}", f.url);
        client()
            .unwrap()
            .get(url)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    };
    let results = catalog("scope=local&tools=true&window=128000").await;
    assert!(results.contains("meta-llama/llama-3.1-70b"));
    assert!(!results.contains("qwen/qwen2.5-32b"));
    let comparison = catalog("order=window&layout=table").await;
    let rows = comparison.split_once("<tbody>").unwrap().1;
    assert!(rows.find("Gemini").unwrap() < rows.find("Sonnet").unwrap());
    assert!(rows.contains("128K") && rows.contains("$2.5"));
    let result = catalog("q=ANTHROPIC&layout=table").await;
    assert_eq!(result.matches("<td><a class=\"model\"").count(), 1);
    let escaped = catalog("q=%22%3E%3Cscript%3E").await;
    assert!(escaped.contains("조건에 맞는 모델이 없습니다"));
    assert!(!escaped.contains("<script>"));
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn indexed_aliases_keep_catalog_order_and_recheck_request_filters() {
    let f = Fixture::configured("ok", |c| {
        c.models[0].region = Some("kr".into());
        c.models[1].region = Some("jp".into());
        c.models.reverse();
    })
    .await;
    for (alias, region, expected) in [
        ("chat", None, "a"),
        ("reverse", None, "b:latest"),
        ("reverse", Some("kr"), "a"),
        ("chat", Some("jp"), "b:latest"),
        ("v", None, "a"),
    ] {
        let mut req = f.chat(alias, json!({}));
        if let Some(region) = region {
            req = req.header("x-remora-region", region);
        }
        assert_eq!(req.send().await.unwrap().status(), 200);
        assert_eq!(std::mem::take(&mut *f.calls.lock().unwrap()), [expected]);
    }
    assert_eq!(
        f.chat("missing", json!({})).send().await.unwrap().status(),
        404
    );
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn console_supports_english_auto_detection_toggle_and_copy_script() {
    let f = Fixture::new("ok").await;
    let http = client().unwrap();

    // English browser Accept-Language automatically serves English UI.
    let en_auto = http
        .get(format!("{}/console?page=connect", f.url))
        .header("accept-language", "en-US,en;q=0.9")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(en_auto.contains("<html lang=\"en\">"));
    assert!(en_auto.contains("Connect AI Providers"));
    assert!(en_auto.contains("Sign in to Remora"));
    assert!(en_auto.contains("한국어"));

    // Explicit ?lang=en sets persistent remora_lang cookie.
    let toggle = http
        .get(format!("{}/console?page=overview&lang=en&demo=true", f.url))
        .send()
        .await
        .unwrap();
    let cookie = toggle.headers()["set-cookie"].to_str().unwrap().to_owned();
    assert!(cookie.contains("remora_lang=en"));
    let body = toggle.text().await.unwrap();
    assert!(body.contains("Usage & Cost Overview"));
    assert!(body.contains("Total Requests"));

    // Static copy helper script is served with 200 OK under strict CSP.
    let js = http
        .get(format!("{}/console/app.js", f.url))
        .send()
        .await
        .unwrap();
    assert_eq!(js.status(), 200);
    assert!(js.text().await.unwrap().contains("copy-btn"));
}
