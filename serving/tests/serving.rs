use axum::{
    Json, Router,
    body::Body,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::{StreamExt, stream};
use remora::{client, config::Config};
use serde_json::{Value, json};
use std::{
    fs,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpListener,
    process::{Child, Command},
    sync::Notify,
    task::JoinSet,
    time::{sleep, timeout},
};
use uuid::Uuid;

struct Fixture {
    _process: Child,
    tasks: JoinSet<std::io::Result<()>>,
    url: String,
    token: String,
    calls: Arc<Mutex<Vec<String>>>,
    release: Arc<Notify>,
}

impl Fixture {
    async fn new(mode: &'static str) -> Self {
        let mut tasks = JoinSet::new();
        let calls = Arc::new(Mutex::new(vec![]));
        let record = calls.clone();
        let release = Arc::new(Notify::new());
        let gate = release.clone();
        let app=Router::new().route("/v1/models",get(||async{Json(json!({"data":[{"id":"a"},{"id":"b"},{"id":"c"}]}))}))
            .route("/health",get(||async{StatusCode::OK}))
            .route("/tokenize",post(||async{Json(json!({"count":120,"max_model_len":128}))}))
            .route("/v1/chat/completions",post(move|Json(body):Json<Value>|{
                let record=record.clone();
                let gate=gate.clone();
                async move {
                    let id=body["model"].as_str().unwrap();
                    record.lock().unwrap().push(id.to_owned());
                    if body["stream"]==true {
                        let frame="data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n";
                        let stream=stream::iter([Ok::<_,std::io::Error>(frame)]).chain(stream::pending());
                        return Response::builder().header("content-type","text/event-stream").body(Body::from_stream(stream)).unwrap();
                    }
                    if id=="a" {
                        match mode {
                            "lost"=>{
                                gate.notified().await;
                                return (StatusCode::SERVICE_UNAVAILABLE,[("x-remora-allocation-state","unavailable")]).into_response()
                            }
                            "busy"=>return StatusCode::SERVICE_UNAVAILABLE.into_response(),
                            "pause"=>return (StatusCode::TOO_MANY_REQUESTS,[("retry-after","90")]).into_response(),
                            "slow"=>sleep(Duration::from_secs(1)).await,
                            _=>{}
                        }
                    }
                    Json(json!({"model":id,"choices":[{"message":{"content":"OK"},"finish_reason":"stop"}]})).into_response()
                }
            }));
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let upstream = format!("http://{}/v1", listener.local_addr().unwrap());
        tasks.spawn(axum::serve(listener, app).into_future());
        let dir = tempfile::tempdir().unwrap();
        let token = Uuid::new_v4().to_string();
        let token_file = dir.path().join("token");
        fs::write(&token_file, &token).unwrap();
        let models:Vec<_>=["a","b","c"].iter().map(|id|json!({"id":id,"baseUrl":upstream,
            "runtime":(mode=="context" && *id=="a").then_some("vllm"),
            "contextWindow":(mode=="context" && *id=="a").then_some(128),
            "allocation":if *id=="c"{"independent"}else{"shared"},"parallel":2,
            "timeoutMs":if mode=="slow"{100}else{6000},"queueMs":if mode=="expire"{100}else{3000},"queue":1})).collect();
        let path = dir.path().join("config.json");
        fs::write(&path,json!({"models":models,"tokenFile":token_file,"allocations":{"shared":1,"independent":1},
            "aliases":{"same":["a","b"],"other":["b","c"]}}).to_string()).unwrap();
        let mut process = Command::new(env!("CARGO_BIN_EXE_remora-serving"))
            .env_clear()
            .arg(path)
            .kill_on_drop(true)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
        let first = timeout(Duration::from_secs(4), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let url = first.strip_prefix("Remora Serving ").unwrap().to_owned();
        tasks.spawn(async move {
            while lines.next_line().await?.is_some() {}
            Ok(())
        });
        Self {
            _process: process,
            tasks,
            url,
            token,
            calls,
            release,
        }
    }
    fn chat(&self, id: &str, stream: bool) -> reqwest::RequestBuilder {
        client().unwrap().post(format!("{}/v1/chat/completions",self.url)).bearer_auth(&self.token)
            .json(&json!({"model":id,"messages":[{"role":"user","content":"private prompt"}],"stream":stream}))
    }
    async fn metrics(&self) -> Value {
        let data = client()
            .unwrap()
            .get(format!("{}/metrics", self.url))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        data["models"].clone()
    }
    async fn wait_for(&self, index: usize, field: &str, value: u64) {
        timeout(Duration::from_secs(2), async {
            while self.metrics().await[index][field] != value {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }
    async fn router(&mut self, primary: &str) -> String {
        let mut config:Config=serde_json::from_value(json!({"tokenFile":"","models":[
            {"id":"first","upstreamModel":primary,"region":(primary=="b").then_some("kr"),"dataScope":"local","runtime":"manta-serve","baseUrl":format!("{}/v1",self.url)},
            {"id":"backup","upstreamModel":"c","runtime":"manta-serve","baseUrl":format!("{}/v1",self.url)}
        ],"aliases":{"chat":["first","backup"]}})).unwrap();
        config.token = self.token.clone();
        for m in &mut config.models {
            m.key = self.token.clone();
        }
        config.validate(false).unwrap();
        let (listener, app) = remora::bind(config, None, Arc::new(|_| {})).await.unwrap();
        let url = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        self.tasks.spawn(axum::serve(listener, app).into_future());
        url
    }
}

#[tokio::test]
async fn group_holds_until_disconnect_and_cancellation_frees_queue() {
    let f = Fixture::new("ok").await;
    let mut stream = f.chat("a", true).send().await.unwrap();
    assert!(stream.chunk().await.unwrap().is_some());
    let queued = tokio::spawn(f.chat("b", false).send());
    f.wait_for(1, "waiting", 1).await;
    assert_eq!(f.chat("b", false).send().await.unwrap().status(), 429);
    queued.abort();
    let _ = queued.await;
    f.wait_for(1, "waiting", 0).await;
    let next = tokio::spawn(f.chat("b", false).send());
    f.wait_for(1, "waiting", 1).await;
    assert_eq!(f.metrics().await[1]["allocationActive"], 1);
    assert_eq!(f.chat("c", false).send().await.unwrap().status(), 200);
    assert_eq!(*f.calls.lock().unwrap(), ["a", "c"]);
    drop(stream);
    assert_eq!(next.await.unwrap().unwrap().status(), 200);
    assert_eq!(*f.calls.lock().unwrap(), ["a", "c", "b"]);
    f.wait_for(1, "allocationActive", 0).await;
}

#[tokio::test]
async fn allocation_loss_wakes_waiters_and_excludes_siblings() {
    let f = Fixture::new("lost").await;
    let first = tokio::spawn(f.chat("same", false).send());
    f.wait_for(0, "active", 1).await;
    let waiting = tokio::spawn(f.chat("b", false).send());
    f.wait_for(1, "waiting", 1).await;
    f.release.notify_one();
    assert_eq!(first.await.unwrap().unwrap().status(), 503);
    assert_eq!(waiting.await.unwrap().unwrap().status(), 503);
    assert_eq!(f.chat("other", false).send().await.unwrap().status(), 200);
    assert_eq!(*f.calls.lock().unwrap(), ["a", "c"]);
    let s = f.metrics().await;
    assert_eq!(s[1]["allocationAvailable"], false);
    assert_eq!(s[1]["allocationActive"], 0);
    assert_eq!(s[2]["allocationAvailable"], true);
}

#[tokio::test]
async fn regular_503_preserves_group() {
    let f = Fixture::new("busy").await;
    assert_eq!(f.chat("same", false).send().await.unwrap().status(), 200);
    assert_eq!(*f.calls.lock().unwrap(), ["a", "b"]);
    assert_eq!(f.metrics().await[1]["allocationAvailable"], true);
}

#[tokio::test]
async fn expired_waiter_releases_its_place() {
    let f = Fixture::new("expire").await;
    let mut stream = f.chat("a", true).send().await.unwrap();
    stream.chunk().await.unwrap();
    let res = f.chat("b", false).send().await.unwrap();
    assert_eq!(res.status(), 429);
    assert_eq!(
        res.json::<Value>().await.unwrap()["error"]["code"],
        "queue_expired"
    );
    assert_eq!(f.metrics().await[1]["waiting"], 0);
}

#[tokio::test]
async fn router_respects_serving_timeout_and_allocation_loss() {
    for mode in ["slow", "lost"] {
        let mut f = Fixture::new(mode).await;
        let url = f.router("a").await;
        f.release.notify_one();
        let res = client()
            .unwrap()
            .post(url)
            .bearer_auth(&f.token)
            .json(&json!({"model":"chat","messages":[{"role":"user","content":"test"}]}))
            .send()
            .await
            .unwrap();
        if mode == "slow" {
            assert_eq!(res.status(), 504);
            assert_eq!(res.headers()["x-remora-fallback"], "stop");
            assert_eq!(*f.calls.lock().unwrap(), ["a"]);
        } else {
            assert_eq!(res.json::<Value>().await.unwrap()["model"], "c");
            assert_eq!(*f.calls.lock().unwrap(), ["a", "c"]);
        }
        assert_eq!(f.metrics().await[0]["allocationActive"], 0);
    }
}

#[tokio::test]
async fn serving_rechecks_region_and_local_scope_and_rejects_nested_aliases() {
    let mut f = Fixture::new("ok").await;
    for (primary, local, expected) in [
        ("a", "true", 403),
        ("b", "false", 403),
        ("same", "false", 400),
    ] {
        let url = f.router(primary).await;
        let response = client()
            .unwrap()
            .post(url)
            .bearer_auth(&f.token)
            .header("x-remora-local-only", local)
            .json(&json!({"model":"chat","messages":[{"role":"user","content":"private"}]}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn router_can_switch_after_verified_serving_context_rejection() {
    let mut f = Fixture::new("context").await;
    let url = f.router("a").await;
    let response = client().unwrap().post(url).bearer_auth(&f.token)
        .json(&json!({"model":"chat","messages":[{"role":"user","content":"private"}],"max_tokens":9}))
        .send().await.unwrap();
    assert_eq!(response.json::<Value>().await.unwrap()["model"], "c");
    assert_eq!(*f.calls.lock().unwrap(), ["c"]);
    assert_eq!(f.metrics().await[0]["rejected"], 1);
}

#[tokio::test]
async fn serving_propagates_cooldown_so_the_router_skips_the_paused_path() {
    let mut f = Fixture::new("pause").await;
    let url = f.router("a").await;
    let post = |model: &str| {
        client()
            .unwrap()
            .post(&url)
            .bearer_auth(&f.token)
            .json(&json!({"model":model,"messages":[{"role":"user","content":"probe"}]}))
    };
    let response = post("first").send().await.unwrap();
    assert_eq!(response.status(), 429);
    assert_eq!(response.headers()["retry-after"], "90");
    let second = post("chat").send().await.unwrap();
    assert_eq!(second.json::<Value>().await.unwrap()["model"], "c");
    assert_eq!(post("first").send().await.unwrap().status(), 429);
    let data = f.metrics().await;
    assert_eq!(data[0]["ready"], false);
    assert!(data[0]["retryAfterSeconds"].as_u64().unwrap() > 0);
    assert_eq!(data[1]["ready"], true);
    assert_eq!(*f.calls.lock().unwrap(), ["a", "c"]);
}
