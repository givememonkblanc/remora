use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use remora::config::Config;
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::{net::TcpListener, task::JoinSet};
use uuid::Uuid;

fn completion(body: Value, model: &str) -> Response {
    if body["model"] != model {
        return StatusCode::NOT_FOUND.into_response();
    }
    let usage = json!({"prompt_tokens":8,"completion_tokens":2,"total_tokens":10});
    // An agent advertises its real tools on every turn. Only invoke the synthetic probe.
    let tool = body["tools"][0]["function"]["name"]
        .as_str()
        .filter(|name| {
            *name == "remora_ping"
                && body["tool_choice"] != "none"
                && body["messages"]
                    .as_array()
                    .is_some_and(|m| m.last().is_some_and(|v| v["role"] == "user"))
        });
    let message = match tool {
        Some(name) => {
            json!({"role":"assistant","content":null,"tool_calls":[{"type":"function","id":"call_mock",
            "function":{"name":name,"arguments":"{}"}}]})
        }
        None => json!({"role":"assistant","content":"모의 응답"}),
    };
    let finish = if tool.is_some() { "tool_calls" } else { "stop" };
    let mut data = json!({"id":format!("chatcmpl-{}",Uuid::new_v4()),"model":model,
        "created":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()});
    if body["stream"] != true {
        data["object"] = json!("chat.completion");
        data["choices"] = json!([{"index":0,"message":message,"finish_reason":finish}]);
        data["usage"] = usage;
        return Json(data).into_response();
    }
    data["object"] = json!("chat.completion.chunk");
    data["choices"] = json!([{"index":0,"delta":message,"finish_reason":null}]);
    if tool.is_some() {
        data["choices"][0]["delta"]["tool_calls"][0]["index"] = json!(0);
    }
    let mut text = format!("data: {data}\n\n");
    data["choices"] = json!([{"index":0,"delta":{},"finish_reason":finish}]);
    text.push_str(&format!("data: {data}\n\n"));
    if body["stream_options"]["include_usage"] == true {
        data["choices"] = json!([]);
        data["usage"] = usage;
        text.push_str(&format!("data: {data}\n\n"));
    }
    text.push_str("data: [DONE]\n\n");
    ([("content-type", "text/event-stream")], text).into_response()
}

pub async fn fixture(
    workers: &mut JoinSet<std::io::Result<()>>,
    fail: bool,
    token: String,
    customer: Option<String>,
    margin_bps: u16,
) -> Result<Config> {
    let mut models = vec![];
    let mut keys = vec![];
    for (id, price, region) in [("mock-a", 1, "kr"), ("mock-b", 2, "jp")] {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let wire = format!("{id}-chat");
        let key = Uuid::new_v4().to_string();
        keys.push(key.clone());
        models.push(json!({"id":format!("{id}/chat"),"provider":id,"upstreamModel":wire,"dataScope":"local",
            "region":region,"baseUrl":format!("http://{}/v1",listener.local_addr()?),"parallel":2,"queue":2,"timeoutMs":10000,
            "queueMs":1000,"inputMicroUsd":price,"outputMicroUsd":price+1}));
        let list = json!({"data":[{"id":wire}]});
        let loaded = json!({"models":[{"name":wire,"size_vram":4096}]});
        let app = Router::new()
            .route("/health", get(|| async { StatusCode::OK }))
            .route(
                "/tokenize",
                post(|| async { Json(json!({"count":8,"max_model_len":131072})) }),
            )
            .route("/api/ps", get(move || async move { Json(loaded) }))
            .route("/v1/models", get(move || async move { Json(list) }))
            .route(
                "/v1/chat/completions",
                post(
                    move |headers: HeaderMap, Json(body): Json<Value>| async move {
                        if headers
                            .get("authorization")
                            .is_none_or(|v| v.as_bytes() != format!("Bearer {key}").as_bytes())
                        {
                            return StatusCode::UNAUTHORIZED.into_response();
                        }
                        if fail && id == "mock-a" {
                            return StatusCode::SERVICE_UNAVAILABLE.into_response();
                        }
                        completion(body, &wire)
                    },
                ),
            );
        workers.spawn(axum::serve(listener, app).into_future());
    }
    let mut config: Config = serde_json::from_value(
        json!({"tokenFile":"","models":models,"aliases":{"chat":["mock-a/chat","mock-b/chat"]}}),
    )?;
    config.token = token;
    if let Some(key) = customer {
        config.customer_tokens.insert("sample".into(), key);
        config.rules =
            serde_json::from_value(json!({"sample":{"requestLimit":1000,"models":{"chat":{
                "inputNanoUsd":3000,"outputNanoUsd":4500,"minMarginBps":margin_bps,"strategy":"cost"
            }}}}))?;
    }
    for (model, key) in config.models.iter_mut().zip(keys) {
        model.key = key;
    }
    Ok(config)
}

async fn attach_serving(
    workers: &mut JoinSet<std::io::Result<()>>,
    router: &mut Config,
) -> Result<String> {
    let mut serving: Config = serde_json::from_value(json!({
        "tokenFile":"","localOnly":true,"models":[],
        "allocations":{"kr-gpu":1,"jp-gpu":1}
    }))?;
    serving.token = Uuid::new_v4().to_string();
    serving.metrics_token = router.metrics_token.clone();
    serving.models = std::mem::take(&mut router.models);
    for worker in &mut serving.models {
        worker.tools = Some(true);
        if worker.provider_id() == "mock-a" {
            worker.runtime = Some("vllm".into());
            worker.context_window = Some(131072);
            worker.allocation = Some("kr-gpu".into());
        } else {
            worker.runtime = Some("ollama".into());
            worker.warm_only = Some(true);
            worker.allocation = Some("jp-gpu".into());
        }
    }
    serving.validate(true)?;
    let key = serving.token.clone();
    let mut models = Vec::new();
    for worker in &serving.models {
        let mut route: remora::config::Model = serde_json::from_value(json!({
            "id":worker.id,"provider":worker.provider,"runtime":"manta-serve",
            "region":worker.region,"tools":true,"dataScope":"local",
            "inputMicroUsd":worker.input_micro_usd,"outputMicroUsd":worker.output_micro_usd
        }))?;
        route.key = key.clone();
        models.push(route);
    }
    let (listener, server) =
        remora::bind(serving, Some(Default::default()), Arc::new(|_| {})).await?;
    let url = format!("http://{}", listener.local_addr()?);
    for route in &mut models {
        route.base_url = format!("{url}/v1");
    }
    router.models = models;
    workers.spawn(axum::serve(listener, server).into_future());
    Ok(url)
}

pub async fn run(demo: bool, fail: bool, prepaid: bool, serving: bool) -> Result<()> {
    let token = if demo {
        Uuid::new_v4().to_string()
    } else {
        std::env::var("REMORA_TOKEN").or_else(|_| std::env::var("GATEWAY_DEMO_TOKEN"))?
    };
    let mut workers = JoinSet::new();
    let customer = (!demo).then(|| {
        std::env::var("REMORA_CUSTOMER_TOKEN").unwrap_or_else(|_| Uuid::new_v4().to_string())
    });
    let mut config = fixture(&mut workers, fail, token.clone(), customer, 1500).await?;
    if !demo {
        config.metrics_token = std::env::var("REMORA_METRICS_TOKEN").ok();
    }
    let serving_url = if serving {
        Some(attach_serving(&mut workers, &mut config).await?)
    } else {
        None
    };
    config.mock_prepaid = prepaid;
    config.validate(false)?;
    let (listener, app) = remora::bind(
        config,
        None,
        Arc::new(|event| {
            if event.get("attempt").is_some() {
                println!("{event}")
            }
        }),
    )
    .await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    workers.spawn(axum::serve(listener, app).into_future());
    if demo {
        let data = remora::client()?
            .post(format!("{url}/chat/completions"))
            .bearer_auth(token)
            .json(&json!({"model":"chat","messages":[{"role":"user","content":"OK"}]}))
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        ensure!(data["model"].is_string(), "mock response");
        println!("응답 모델 · {}", data["model"].as_str().unwrap());
    } else {
        println!("{url}");
        println!(
            "Remora Console · {url_path}/console",
            url_path = url.trim_end_matches("/v1")
        );
        if let Some(url) = serving_url {
            println!("Remora Serving · {url}/metrics");
        }
        remora::shutdown().await;
    }
    workers.shutdown().await;
    Ok(())
}
