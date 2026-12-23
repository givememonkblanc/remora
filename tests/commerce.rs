use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::post,
};
use remora::{client, config::Config};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::{net::TcpListener, sync::Notify, task::JoinHandle};
use uuid::Uuid;

struct Test {
    config: Value,
    dir: tempfile::TempDir,
    operator: String,
    customer: String,
    url: String,
    server: Option<JoinHandle<std::io::Result<()>>>,
    mock: JoinHandle<std::io::Result<()>>,
    calls: Arc<Mutex<Vec<String>>>,
    logs: Arc<Mutex<Vec<Value>>>,
    start: Arc<Notify>,
    release: Arc<Notify>,
}
impl Drop for Test {
    fn drop(&mut self) {
        self.server.take().unwrap().abort();
        self.mock.abort();
    }
}
impl Test {
    async fn new(mode: &'static str) -> Self {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let logs = Arc::new(Mutex::new(Vec::new()));
        let start = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let state = (calls.clone(), start.clone(), release.clone());
        let upstream=Router::new().route("/v1/chat/completions",post(move|headers:HeaderMap,Json(body):Json<Value>|{
            let (calls,start,release)=state.clone();
            async move {
                assert!(!headers.contains_key("authorization")&&!headers.contains_key("idempotency-key"));
                let id=body["model"].as_str().unwrap();
                calls.lock().unwrap().push(id.to_owned());
                if mode=="tool-scope" {
                    assert_eq!(body["tools"],json!([{"type":"function","function":{"name":"read","parameters":{"type":"object"}}}]));
                    assert_eq!(body["tool_choice"]["function"]["name"],"read");
                    assert_eq!(body["messages"][0]["content"],"inspect");
                }
                if mode=="compact-tools" {
                    assert_eq!(body["messages"][0]["content"],"create an item");
                    let func = &body["tools"][0]["function"];
                    assert_eq!(func["description"], "Create a new item.");
                    let params = &func["parameters"];
                    assert!(params.get("title").is_none());
                    assert!(params.get("description").is_none());
                    assert_eq!(params["required"], json!(["title", "slot"]));
                    let props = &params["properties"];
                    assert_eq!(props["title"], json!({"type": "string"}));
                    assert_eq!(props["description"], json!({"type": "string"}));
                    assert_eq!(props["slot"], json!({"type": "string", "pattern": "^\\d{4}-\\d{2}-\\d{2}$", "description": "YYYY-MM-DD"}));
                    assert_eq!(props["items"]["items"]["properties"]["op"], json!({"type": "string", "enum": ["add", "del"]}));
                }
                if mode=="pause" && matches!(id,"cheap"|"backup") {
                    let (status,seconds) = if id=="cheap" {(StatusCode::TOO_MANY_REQUESTS,"120")}else{(StatusCode::SERVICE_UNAVAILABLE,"60")};
                    return (status,[("retry-after",seconds)]).into_response()
                }
                if id=="cheap" {
                    if mode=="hold"{start.notify_one();release.notified().await;}
                    if mode=="hold"||mode=="busy"{return StatusCode::SERVICE_UNAVAILABLE.into_response()}
                }
                let mut data=json!({"model":id,"choices":[{"message":{"content":"private-output"},"finish_reason":"stop"}]});
                assert!(body.get("remora_verify").is_none());
                if mode.starts_with("judge-") {
                    if id=="pricey" {
                        assert!(body.get("tools").is_none() && body["stream"]==false);
                        assert_eq!(body["messages"].as_array().unwrap().len(),2);
                        assert!(!body.to_string().contains("private-system"));
                        let candidate:Value=serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
                        let verdict=match mode {
                            "judge-invalid"=>"PASS plus commentary",
                            "judge-unknown"=>"UNKNOWN",
                            _ if candidate["answer"]=="wrong"=>"FAIL",
                            _=>"PASS"
                        };
                        data["choices"][0]["message"]["content"]=if mode=="judge-structured" {
                            assert_eq!(body["response_format"]["type"],"json_schema");
                            assert_eq!(body["max_tokens"],64);
                            json!(json!({"fact":"right","verdict":verdict}).to_string())
                        } else { json!(verdict) };
                    } else {
                        data["choices"][0]["message"]["content"]=json!(if id=="cheap" {"wrong"} else {"right"});
                    }
                }
                if mode=="verify" && id=="cheap" {
                    data["choices"][0]["message"]["content"]=json!("rejected-partial");
                    data["choices"][0]["finish_reason"]=json!("length");
                }
                if mode=="empty" { data["choices"][0]["message"]["content"]=json!("  "); }
                if mode=="filtered" { data["choices"][0]["finish_reason"]=json!("content_filter"); }
                if mode=="verify" && id=="backup" { assert!(!body.to_string().contains("rejected-partial")); }
                if mode!="missing"{data["usage"]=json!({"prompt_tokens":8,"completion_tokens":2});}
                if mode=="overrun"{data["usage"]["prompt_tokens"]=json!(50000);}
                if body["stream"]==true {
                    assert_eq!(body["stream_options"]["include_usage"],true);
                    let end=if mode=="cut"{""}else{"data: [DONE]\n\n"};
                    return ([("content-type","text/event-stream")],format!("data: {data}\n\n{end}")).into_response()
                }
                Json(data).into_response()
            }
        }));
        let socket = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://{}/v1", socket.local_addr().unwrap());
        let mock = tokio::spawn(axum::serve(socket, upstream).into_future());
        let dir = tempfile::tempdir().unwrap();
        let operator = Uuid::new_v4().to_string();
        let customer = Uuid::new_v4().to_string();
        for (name, key) in [("admin", &operator), ("buyer", &customer)] {
            std::fs::write(dir.path().join(name), key).unwrap();
        }
        let config = json!({"tokenFile":dir.path().join("admin"),"stateFile":dir.path().join("state.sqlite"),
            "customerKeyFiles":{"buyer":dir.path().join("buyer")},
            "models":[
             {"id":"foreign","baseUrl":base,"region":"jp","inputMicroUsd":0.1,"outputMicroUsd":0.2},
             {"id":"pricey","baseUrl":base,"region":"kr","inputMicroUsd":1,"outputMicroUsd":5},
             {"id":"backup","baseUrl":base,"region":"kr","inputMicroUsd":2,"outputMicroUsd":3},
             {"id":"cheap","baseUrl":base,"region":"kr","inputMicroUsd":1,"outputMicroUsd":2},
             {"id":"unpriced","baseUrl":base,"region":"kr"}],
            "aliases":{"chat":["foreign","pricey","backup","cheap","unpriced"]},
            "rules":{"buyer":{"requestLimit":2,"models":{"chat":{"strategy":"cost","regions":["kr"],"inputNanoUsd":3000,"outputNanoUsd":5000,"minMarginBps":1500}}}}});
        let mut f = Self {
            config,
            dir,
            operator,
            customer,
            url: String::new(),
            server: None,
            mock,
            calls,
            logs,
            start,
            release,
        };
        f.restart().await;
        f
    }
    async fn restart(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
            let _ = server.await;
        }
        let path = self.dir.path().join("config.json");
        std::fs::write(&path, self.config.to_string()).unwrap();
        let config = Config::read(&path, false).unwrap();
        let logs = self.logs.clone();
        let (socket, router) = remora::bind(
            config,
            None,
            Arc::new(move |v| logs.lock().unwrap().push(v)),
        )
        .await
        .unwrap();
        self.url = format!("http://{}", socket.local_addr().unwrap());
        self.server = Some(tokio::spawn(axum::serve(socket, router).into_future()));
    }
    fn chat(&self, model: &str, stream: bool) -> reqwest::RequestBuilder {
        client().unwrap().post(format!("{}/v1/chat/completions",self.url)).bearer_auth(&self.customer)
            .json(&json!({"model":model,"messages":[{"role":"user","content":"private-input"}],"stream":stream}))
    }
    async fn get(&self, path: &str) -> Value {
        client()
            .unwrap()
            .get(format!("{}/admin/{path}", self.url))
            .bearer_auth(&self.operator)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }
    async fn post(&self, path: &str, data: Value, status: u16) -> Value {
        let r = client()
            .unwrap()
            .post(format!("{}/admin/{path}", self.url))
            .bearer_auth(&self.operator)
            .json(&data)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), status);
        r.json().await.unwrap()
    }
}

#[tokio::test]
async fn simulator_and_live_share_filters_and_never_expose_secrets() {
    let f = Test::new("ok").await;
    let sim = f
        .post(
            "simulate",
            json!({"customer":"buyer","request":{"model":"chat"},"inputTokens":8,"outputTokens":2}),
            200,
        )
        .await;
    let first = &sim["plan"]["candidates"][0];
    assert_eq!(first["id"], "cheap");
    assert_eq!(first["profitNanoUsd"], 22000);
    assert_eq!(sim["plan"]["candidates"][1]["id"], "backup");
    let reasons: Vec<_> = sim["plan"]["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["reason"].as_str().unwrap())
        .collect();
    assert_eq!(
        reasons,
        ["region_not_allowed", "margin_too_low", "price_missing"]
    );
    for path in ["metrics", "admin/ledger", "admin/rules"] {
        let r = client()
            .unwrap()
            .get(format!("{}/{path}", f.url))
            .bearer_auth(&f.customer)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 403);
    }
    let models: Value = client()
        .unwrap()
        .get(format!("{}/v1/models", f.url))
        .bearer_auth(&f.customer)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(models["data"].as_array().unwrap().len(), 1);
    assert_eq!(models["data"][0]["id"], "chat");
    for req in [
        f.chat("cheap", false),
        f.chat("chat", false).header("x-remora-region", "jp"),
    ] {
        assert_eq!(req.send().await.unwrap().status(), 403)
    }
    assert!(f.calls.lock().unwrap().is_empty());
    assert_eq!(f.get("ledger").await["customers"], json!([]));
    let r = f.chat("chat", false).send().await.unwrap();
    assert_eq!(r.json::<Value>().await.unwrap()["model"], first["id"]);
    let ledger = f.get("ledger").await;
    let total = &ledger["customers"][0];
    assert_eq!(total["profitNanoUsd"], 22000);
    assert_eq!(total["revenueNanoUsd"], 34000);
    let rules = f.get("rules").await;
    let text = format!("{ledger} {:?} {rules}", f.logs.lock().unwrap());
    for secret in [
        &f.customer[..],
        &f.operator[..],
        "private-input",
        "private-output",
    ] {
        assert!(!text.contains(secret));
    }
}

#[tokio::test]
async fn fallback_pins_version_and_accounts_once_across_restart() {
    let mut f = Test::new("hold").await;
    let key = Uuid::new_v4().to_string();
    let request = tokio::spawn(f.chat("chat", false).header("idempotency-key", &key).send());
    tokio::time::timeout(std::time::Duration::from_secs(4), f.start.notified())
        .await
        .unwrap();
    let mut rules = f.config["rules"].clone();
    rules["buyer"]["models"]["chat"]["inputNanoUsd"] = json!(6000);
    rules["buyer"]["models"]["chat"]["providers"] = json!(["foreign"]);
    rules["buyer"]["models"]["chat"]["regions"] = json!(["jp"]);
    let change = json!({"expectedVersion":1,"rules":rules});
    assert_eq!(f.post("rules", change.clone(), 200).await["version"], 2);
    f.post("rules", change, 409).await;
    assert_eq!(
        f.chat("chat", false)
            .header("x-remora-region", "kr")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    f.release.notify_one();
    let r = request.await.unwrap().unwrap();
    assert_eq!(r.headers()["x-remora-rule-version"], "1");
    assert_eq!(r.json::<Value>().await.unwrap()["model"], "backup");
    let l = f.get("ledger").await;
    assert_eq!(l["recent"].as_array().unwrap().len(), 2);
    assert_eq!(l["customers"][0]["charged"], 1);
    assert_eq!(l["customers"][0]["revenueNanoUsd"], 34000);
    assert_eq!(l["customers"][0]["reportedCostNanoUsd"], 22000);
    assert_eq!(l["customers"][0]["requests"], 1);
    assert_eq!(l["customers"][0]["reportedInputTokens"], 8);
    assert_eq!(l["customers"][0]["reportedOutputTokens"], 2);
    assert_eq!(
        f.post(
            "rollback",
            json!({"expectedVersion":2,"targetVersion":1}),
            200
        )
        .await["version"],
        3
    );
    f.restart().await;
    assert_eq!(f.get("rules").await["version"], 3);
    assert_eq!(
        f.chat("chat", false)
            .header("idempotency-key", &key)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    assert_eq!(*f.calls.lock().unwrap(), ["cheap", "backup"]);
}

#[tokio::test]
async fn concurrent_reservations_and_stream_settlement() {
    let f = Test::new("ok").await;
    let mut draft = f.config["rules"].clone();
    draft["buyer"]["requestLimit"] = json!(1);
    draft["buyer"]["models"]["chat"]["strategy"] = json!("priority");
    let s=f.post("simulate",json!({"customer":"buyer","request":{"model":"chat"},"rules":draft,"inputTokens":10,"outputTokens":3}),200).await;
    assert_eq!(s["plan"]["candidates"][0]["id"], "backup");
    assert_eq!(f.get("rules").await["version"], 1);
    f.post("rules", json!({"expectedVersion":1,"rules":draft}), 200)
        .await;
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..6 {
        let req = f.chat("chat", true);
        jobs.spawn(async move {
            let r = req.send().await.unwrap();
            let s = r.status().as_u16();
            r.bytes().await.unwrap();
            s
        });
    }
    let mut codes = Vec::new();
    while let Some(code) = jobs.join_next().await {
        codes.push(code.unwrap());
    }
    codes.sort();
    assert_eq!(codes, [200, 429, 429, 429, 429, 429]);
    assert_eq!(*f.calls.lock().unwrap(), ["backup"]);
    assert_eq!(f.get("ledger").await["customers"][0]["charged"], 1);
}

#[tokio::test]
async fn failed_and_unmetered_streams_do_not_bill() {
    for (mode, state) in [("cut", "failed"), ("missing", "unmetered")] {
        let f = Test::new(mode).await;
        let delivered = async { f.chat("chat", true).send().await?.bytes().await }.await;
        assert_eq!(delivered.is_err(), mode == "cut");
        let l = f.get("ledger").await;
        assert_eq!(l["recent"][0]["state"], state);
        assert_eq!(l["customers"][0]["revenueNanoUsd"], 0);
    }
}

#[tokio::test]
async fn reject_malformed_publish_and_demote_recent_failures() {
    let f = Test::new("busy").await;
    for bad in [
        json!({"minMarginBps":10001}),
        json!({"regions":[]}),
        json!({"providers":[]}),
        json!({"regions":["unknown"]}),
        json!({"strategy":"fastest"}),
        json!({"region":["kr"]}),
    ] {
        let mut rules = f.config["rules"].clone();
        rules["buyer"]["models"]["chat"]
            .as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        f.post("rules", json!({"rules":rules,"expectedVersion":1}), 400)
            .await;
    }
    assert_eq!(f.get("rules").await["version"], 1);
    assert_eq!(f.chat("chat", false).send().await.unwrap().status(), 200);
    let s=f.post("simulate",json!({"customer":"buyer","request":{"model":"chat"},"inputTokens":100,"outputTokens":10}),200).await;
    assert_eq!(s["plan"]["candidates"][0]["id"], "backup");
    assert_eq!(s["plan"]["candidates"][1]["recentFailure"], true);
}

#[tokio::test]
async fn latency_uses_recent_success_and_denials_explain_all_candidates() {
    let f = Test::new("ok").await;
    let mut draft = f.config["rules"].clone();
    draft["buyer"]["models"]["chat"]["strategy"] = json!("latency");
    draft["buyer"]["models"]["chat"]["noFallback"] = json!(true);
    f.post("rules", json!({"expectedVersion":1,"rules":draft}), 200)
        .await;
    let simulate =
        json!({"customer":"buyer","request":{"model":"chat"},"inputTokens":8,"outputTokens":2});
    let initial = f.post("simulate", simulate.clone(), 200).await;
    assert_eq!(initial["plan"]["candidates"][0]["id"], "backup");
    assert_eq!(initial["plan"]["candidates"][1]["role"], "unused");
    let denied=f.post("simulate",json!({"customer":"buyer","request":{"model":"chat"},"inputTokens":8,"outputTokens":2,"region":"us"}),200).await;
    assert_eq!(denied["denied"], "region_not_allowed");
    assert_eq!(denied["plan"]["excluded"].as_array().unwrap().len(), 5);
    let req = f
        .chat("chat", false)
        .json(&json!({"model":"chat","messages":[{}],"provider":{"only":["cheap"]}}));
    assert_eq!(req.send().await.unwrap().status(), 200);
    let ranked = f.post("simulate", simulate, 200).await;
    assert_eq!(ranked["plan"]["candidates"][0]["id"], "cheap");
    assert!(ranked["plan"]["candidates"][0]["recentLatencyMs"].is_number());
    assert_eq!(f.chat("chat", false).send().await.unwrap().status(), 200);
    assert_eq!(*f.calls.lock().unwrap(), ["cheap", "cheap"]);
}

#[tokio::test]
async fn invalid_seed_does_not_poison_a_new_database() {
    let f = Test::new("ok").await;
    let mut config = f.config.clone();
    config["stateFile"] = json!(f.dir.path().join("new.db"));
    config["rules"]["buyer"]["models"]["chat"]["minMarginBps"] = json!(10001);
    let path = f.dir.path().join("new.json");
    std::fs::write(&path, config.to_string()).unwrap();
    let c = Config::read(&path, false).unwrap();
    assert!(remora::bind(c, None, Arc::new(|_| {})).await.is_err());
    config["rules"] = f.config["rules"].clone();
    std::fs::write(&path, config.to_string()).unwrap();
    let c = Config::read(&path, false).unwrap();
    assert!(remora::bind(c, None, Arc::new(|_| {})).await.is_ok());
}

#[test]
fn keygen_does_not_print_or_replace_existing_keys() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("key");
    let run = || {
        std::process::Command::new(env!("CARGO_BIN_EXE_remora"))
            .env_clear()
            .arg("keygen")
            .arg(&file)
            .output()
            .unwrap()
    };
    let output = run();
    assert!(output.status.success() && output.stdout.is_empty() && output.stderr.is_empty());
    let key = std::fs::read(&file).unwrap();
    assert!(key.len() >= 24);
    assert!(!run().status.success());
    assert!(key == std::fs::read(&file).unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[tokio::test]
async fn weighted_cost_compare_publish_and_live_match() {
    let mut f = Test::new("ok").await;
    // At 50:50 cheap wins (1+2 vs 0.25+3). At 90:10 backup wins.
    f.config["models"][2]["inputMicroUsd"] = json!(0.25);
    f.restart().await;
    let mut rules = f.config["rules"].clone();
    rules["buyer"]["models"]["chat"]["inputSharePct"] = json!(90);
    let result=f.post("simulate",json!({"customer":"buyer","request":{"model":"chat"},"inputTokens":900,"outputTokens":100,"rules":rules}),200).await;
    assert_eq!(result["blockedOffers"], json!([]));
    assert_eq!(result["current"]["plan"]["candidates"][0]["id"], "cheap");
    assert_eq!(
        result["current"]["plan"]["candidates"][0]["costNanoUsd"],
        1100000
    );
    assert_eq!(result["plan"]["candidates"][0]["id"], "backup");
    assert_eq!(result["plan"]["candidates"][0]["costNanoUsd"], 525000);
    assert!(f.calls.lock().unwrap().is_empty());
    assert_eq!(f.get("ledger").await["customers"], json!([]));
    f.post("rules", json!({"expectedVersion":1,"rules":rules}), 200)
        .await;
    let r = f.chat("chat", false).send().await.unwrap();
    assert_eq!(r.json::<Value>().await.unwrap()["model"], "backup");
}

#[tokio::test]
async fn preview_unroutable_drafts_but_never_install_them() {
    let f = Test::new("ok").await;
    let mut rules = f.config["rules"].clone();
    rules["buyer"]["models"]["chat"]["providers"] = json!(["foreign"]);
    let preview=f.post("simulate",json!({"customer":"buyer","request":{"model":"chat"},"inputTokens":0,"outputTokens":10,"rules":rules}),200).await;
    assert_eq!(
        preview["blockedOffers"],
        json!([{"customer":"buyer","model":"chat"}])
    );
    assert_eq!(preview["denied"], "no_eligible_offer");
    assert_eq!(preview["current"]["plan"]["candidates"][0]["id"], "cheap");
    f.post("rules", json!({"expectedVersion":1,"rules":rules}), 422)
        .await;
    rules["buyer"]["models"]["chat"]["inputSharePct"] = json!(101);
    f.post("rules", json!({"expectedVersion":1,"rules":rules}), 400)
        .await;
    assert_eq!(f.get("rules").await["version"], 1);
    assert!(f.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn visual_editor_preserves_other_models_and_checks_session_and_version() {
    let f = Test::new("ok").await;
    let mut rules = f.config["rules"].clone();
    rules["buyer"]["models"]["cheap"] = rules["buyer"]["models"]["chat"].clone();
    f.post("rules", json!({"expectedVersion":1,"rules":rules}), 200)
        .await;
    let http = client().unwrap();
    let login = http
        .post(format!("{}/console/login", f.url))
        .header("origin", &f.url)
        .form(&[("token", &f.operator)])
        .send()
        .await
        .unwrap();
    let cookie = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let send = || {
        http.post(format!("{}/console?page=routes", f.url))
            .header("origin", &f.url)
            .form(&[
                ("customer", "buyer"),
                ("model", "chat"),
                ("version", "2"),
                ("action", "publish"),
                ("limit", "17"),
                ("input_price", "3.125"),
                ("output_price", "4.5"),
                ("margin", "15.01"),
                ("regions", "KR"),
                ("providers", "cheap, backup"),
                ("strategy", "cost"),
                ("share", "80"),
                ("single", "on"),
            ])
    };
    assert_eq!(send().send().await.unwrap().status(), 403);
    let ok = send()
        .header("cookie", cookie)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(ok.contains("v3 적용 완료"));
    let stale = send()
        .header("cookie", cookie)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(stale.contains("최신 규칙"));
    let book = f.get("rules").await;
    assert_eq!(book["version"], 3);
    let buyer = &book["rules"]["buyer"];
    assert_eq!(buyer["requestLimit"], 17);
    assert_eq!(buyer["models"]["cheap"]["inputNanoUsd"], 3000);
    let changed = &buyer["models"]["chat"];
    assert_eq!(changed["inputNanoUsd"], 3125);
    assert_eq!(changed["outputNanoUsd"], 4500);
    assert_eq!(changed["minMarginBps"], 1501);
    assert_eq!(changed["regions"], json!(["kr"]));
    assert_eq!(changed["providers"], json!(["cheap", "backup"]));
    assert_eq!(changed["noFallback"], true);
    assert_eq!(changed["inputSharePct"], 80);
}

#[tokio::test]
async fn kpis_capture_same_model_priority_cost_and_ignore_operator_traffic() {
    let mut f = Test::new("ok").await;
    f.config["models"][2]["upstreamModel"] = json!("cheap");
    f.restart().await;
    let get = || {
        client()
            .unwrap()
            .get(format!("{}/admin/kpi?hours=1", f.url))
    };
    assert_eq!(
        get()
            .bearer_auth(&f.customer)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let initial = f.get("kpi?hours=1").await;
    assert_eq!(initial["observed"]["requests"], 0);
    assert_eq!(initial["writer"]["operations"], 0);
    assert_eq!(initial["writable"], true);
    assert!(initial["observed"]["savingsPct"].is_null());
    assert!(initial["benchmark"].is_null());
    assert!(f.calls.lock().unwrap().is_empty());
    assert_eq!(
        client()
            .unwrap()
            .post(format!("{}/v1/chat/completions", f.url))
            .bearer_auth(&f.operator)
            .json(&json!({"model":"chat","messages":[{"role":"user","content":"test"}]}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(f.get("kpi").await["observed"]["requests"], 0);
    assert_eq!(f.chat("chat", false).send().await.unwrap().status(), 200);
    let actual = f.get("kpi?hours=1").await;
    assert_eq!(actual["writer"]["operations"], 2);
    assert_eq!(actual["writer"]["transactions"], 2);
    assert!(actual["writer"]["sqlUs"].is_u64());
    assert!(actual["writer"]["queueUs"].is_u64());
    let k = &actual["observed"];
    assert_eq!(k["baselineNanoUsd"], 22000);
    assert_eq!(k["actualNanoUsd"], 12000);
    assert_eq!(k["cheapestNanoUsd"], 12000);
    assert_eq!(k["compared"], 1);
    assert_eq!(k["audited"], 1);
    assert_eq!(k["breaches"], 0);
    assert_eq!(k["capturePct"], 100.0);
    assert_eq!(k["cheapestPct"], 100.0);
    assert!((k["savingsPct"].as_f64().unwrap() - 45.454545).abs() < 0.00001);
    assert!((k["marginPct"].as_f64().unwrap() - 64.70588).abs() < 0.00001);
    assert!(k["recoveryPct"].is_null());
    f.restart().await;
    assert_eq!(f.get("kpi?hours=6").await["observed"]["compared"], 1);
}

#[tokio::test]
async fn kpi_comparisons_require_matched_candidates_and_complete_costs() {
    for mode in ["busy", "ok", "missing"] {
        let f = Test::new(mode).await;
        assert_eq!(f.chat("chat", false).send().await.unwrap().status(), 200);
        let report = f.get("kpi").await;
        let k = &report["observed"];
        assert_eq!(k["completed"], 1);
        assert_eq!(k["successPct"], 100.0);
        assert_eq!(k["compared"], 0);
        assert!(k["savingsPct"].is_null());
        assert_eq!(k["marginPct"].is_null(), mode != "ok");
        if mode == "busy" {
            assert_eq!(k["fallbacks"], 1);
            assert_eq!(k["recovered"], 1);
            assert_eq!(k["recoveryPct"], 100.0);
            assert_eq!(k["missingCosts"], 1);
        }
    }
}

#[test]
fn benchmark_command_only_emits_a_mock_report() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_remora"))
        .env_clear()
        .args([
            "bench",
            "--requests",
            "12",
            "--concurrency",
            "2",
            "--rps",
            "120",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let data: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(data["direct"]["succeeded"], 12);
    assert_eq!(data["routed"]["succeeded"], 12);
    assert_eq!(data["storage"], "memory");
    assert_eq!(data["writer"]["operations"], 28);
    assert_eq!(data["sampleWriter"]["operations"], 24);
    for key in [
        "queueUs",
        "sqlUs",
        "commitUs",
        "lockUs",
        "gatherUs",
        "maxCommitUs",
    ] {
        assert!(data["sampleWriter"][key].is_u64());
    }
    assert!(
        data["sampleWriter"]["commitUs"].as_u64() >= data["sampleWriter"]["maxCommitUs"].as_u64()
    );
    assert!((1..=32).contains(&data["writer"]["maxBatch"].as_u64().unwrap()));
    for key in ["failoverOk", "regionBlocked", "duplicateBlocked"] {
        assert_eq!(data[key], true);
    }
    assert!((data["savingsPct"].as_f64().unwrap() - 45.454545).abs() < 0.00001);
    assert!(data["p95DeltaUs"].is_number());
    for path in ["direct", "routed"] {
        assert!(data[path]["p95StartLagUs"].is_u64());
    }
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("Bearer") && !text.contains("ping") && !text.contains("messages"));
}

#[tokio::test]
async fn quota_cache_tracks_insertions_not_retries_and_survives_restart() {
    let mut f = Test::new("ok").await;
    let id = Uuid::new_v4().to_string();
    for code in [200, 409] {
        assert_eq!(
            f.chat("chat", false)
                .header("idempotency-key", &id)
                .send()
                .await
                .unwrap()
                .status(),
            code
        );
    }
    f.restart().await;
    let query =
        json!({"customer":"buyer","request":{"model":"chat"},"inputTokens":10,"outputTokens":2});
    assert_eq!(f.post("simulate", query.clone(), 200).await["used"], 1);
    assert_eq!(f.chat("chat", false).send().await.unwrap().status(), 200);
    assert_eq!(f.post("simulate", query, 200).await["used"], 2);
    assert_eq!(f.chat("chat", false).send().await.unwrap().status(), 429);
    assert_eq!(f.get("kpi").await["observed"]["charged"], 2);
    assert_eq!(f.calls.lock().unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn simultaneous_reservations_respect_quota_and_duplicate_precedence() {
    let f = Test::new("ok").await;
    let key = Uuid::new_v4().to_string();
    let run = |reuse: bool| {
        futures_util::future::join_all((0..12).map(|_| {
            let id = if reuse {
                key.clone()
            } else {
                Uuid::new_v4().to_string()
            };
            f.chat("chat", false).header("idempotency-key", id).send()
        }))
    };
    for (reuse, rejected) in [(true, 409), (false, 429)] {
        let mut statuses: Vec<_> = run(reuse)
            .await
            .into_iter()
            .map(|r| r.unwrap().status().as_u16())
            .collect();
        statuses.sort_unstable();
        assert_eq!(statuses[0], 200);
        assert_eq!(&statuses[1..], &[rejected; 11]);
    }
    let duplicate = f
        .chat("chat", false)
        .header("idempotency-key", key)
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate.status(), 409);
    assert_eq!(f.get("kpi").await["observed"]["charged"], 2);
    assert_eq!(f.calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn rejected_sqlite_reservation_never_calls_a_provider() {
    let f = Test::new("ok").await;
    let db = rusqlite::Connection::open(f.dir.path().join("state.sqlite")).unwrap();
    let mode: String = db
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    db.execute_batch("CREATE TRIGGER deny_reservation BEFORE INSERT ON requests BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
    for _ in 0..2 {
        let res = f.chat("chat", false).send().await.unwrap();
        assert_eq!(res.status(), 503);
        assert_eq!(
            res.json::<Value>().await.unwrap()["error"]["code"],
            "state_unavailable"
        );
    }
    assert!(f.calls.lock().unwrap().is_empty());
    let ledger = f.get("ledger").await;
    assert_eq!(ledger["writable"], false);
    assert_eq!(ledger["customers"], json!([]));
}

#[tokio::test]
async fn failed_settlement_hides_json_and_done_and_stops_fallback() {
    for (mode, stream) in [("ok", false), ("ok", true), ("busy", false)] {
        let f = Test::new(mode).await;
        let db = rusqlite::Connection::open(f.dir.path().join("state.sqlite")).unwrap();
        db.execute_batch("CREATE TRIGGER deny_settlement BEFORE INSERT ON attempts BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
        let res = f.chat("chat", stream).send().await;
        if stream {
            if let Ok(mut body) = res {
                let mut chunks = Vec::new();
                while let Ok(next) = body.chunk().await {
                    let chunk = next.expect("failed settlement must interrupt the stream");
                    chunks.extend_from_slice(&chunk);
                }
                assert!(!chunks.windows(6).any(|c| c == b"[DONE]"));
            }
        } else {
            let res = res.unwrap();
            assert_eq!(res.status(), 503);
            assert_eq!(
                res.json::<Value>().await.unwrap()["error"]["code"],
                "state_unavailable"
            );
        }
        assert_eq!(f.chat("chat", false).send().await.unwrap().status(), 503);
        assert_eq!(*f.calls.lock().unwrap(), ["cheap"]);
        let ledger = f.get("ledger").await;
        assert_eq!(ledger["writable"], false);
        assert_eq!(ledger["customers"][0]["charged"], 0);
        assert_eq!(ledger["customers"][0]["pending"], 1);
        let kpi = f.get("kpi").await;
        assert_eq!(kpi["writable"], false);
        assert_eq!(kpi["writer"]["transactions"], 1);
        let logs = f.logs.lock().unwrap();
        let event = logs.iter().find(|v| v["phase"] == "model").unwrap();
        assert_eq!(event["result"], "state_unavailable");
        assert_eq!(event["http"], 503);
    }
}

impl Test {
    async fn prepaid(mode: &'static str) -> Self {
        let mut f = Self::new(mode).await;
        f.config["mockPrepaid"] = json!(true);
        f.config["stateFile"] = json!(f.dir.path().join("prepaid.sqlite"));
        f.restart().await;
        f
    }
    async fn wallet(&self) -> Value {
        client()
            .unwrap()
            .get(format!("{}/v1/wallet", self.url))
            .bearer_auth(&self.customer)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }
    async fn order(&self, krw: i64) -> Value {
        let mut order = json!({"orderId":Uuid::new_v4().to_string(),"amountKrw":krw});
        for applied in [true, false] {
            let res: Value = client()
                .unwrap()
                .post(format!("{}/v1/wallet/orders", self.url))
                .bearer_auth(&self.customer)
                .json(&order)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(res["applied"], applied);
        }
        order["customer"] = json!("buyer");
        order
    }
    async fn fund(&self, krw: i64) -> Value {
        let order = self.order(krw).await;
        for applied in [true, false] {
            assert_eq!(
                self.post("wallet/confirm", order.clone(), 200).await["applied"],
                applied
            );
        }
        order
    }
}

#[tokio::test]
async fn prepaid_confirmation_charge_and_refund_are_idempotent_across_restart() {
    let mut f = Test::prepaid("ok").await;
    let mut order = f.order(100_000).await;
    assert_eq!(f.wallet().await["availableNanoUsd"], 0);
    assert_eq!(f.chat("chat", false).send().await.unwrap().status(), 402);
    assert!(f.calls.lock().unwrap().is_empty());
    assert!(
        f.get("ledger").await["customers"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let response = client()
        .unwrap()
        .post(format!("{}/admin/wallet/confirm", f.url))
        .bearer_auth(&f.customer)
        .json(&order)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    order["amountKrw"] = json!(99999);
    f.post("wallet/confirm", order.clone(), 409).await;
    order["amountKrw"] = json!(100000);
    let (a, b) = tokio::join!(
        f.post("wallet/confirm", order.clone(), 200),
        f.post("wallet/confirm", order.clone(), 200)
    );
    assert_ne!(a["applied"], b["applied"]);
    assert_eq!(f.wallet().await["availableNanoUsd"], 80_000_000_000_i64);
    let key = Uuid::new_v4().to_string();
    for status in [200, 409] {
        assert_eq!(
            f.chat("chat", false)
                .header("idempotency-key", &key)
                .send()
                .await
                .unwrap()
                .status(),
            status
        );
    }
    let w = f.wallet().await;
    assert_eq!(w["availableNanoUsd"], 79_999_966_000_i64);
    assert_eq!(w["chargedNanoUsd"], 34000);
    assert_eq!(w["heldNanoUsd"], 0);
    assert_eq!(w["orders"][0]["refundableKrw"], 99999);
    let mut refund = order.clone();
    refund["refundId"] = json!(Uuid::new_v4().to_string());
    f.post("wallet/refund", refund.clone(), 402).await;
    refund["amountKrw"] = json!(99999);
    assert_eq!(
        f.post("wallet/refund", refund.clone(), 200).await["applied"],
        true
    );
    f.restart().await;
    assert_eq!(f.post("wallet/confirm", order, 200).await["applied"], false);
    assert_eq!(
        f.post("wallet/refund", refund.clone(), 200).await["applied"],
        false
    );
    refund["amountKrw"] = json!(1);
    f.post("wallet/refund", refund.clone(), 409).await;
    refund["refundId"] = json!(Uuid::new_v4().to_string());
    refund["amountKrw"] = json!(2);
    f.post("wallet/refund", refund, 409).await;
    let w = f.wallet().await;
    assert_eq!(w["availableNanoUsd"], 766000);
    assert_eq!(w["refundedKrw"], 99999);
    assert_eq!(f.get("wallets").await["wallets"][0], w);
    assert_eq!(
        f.get("ledger").await["customers"][0]["profitNanoUsd"],
        22000
    );
    assert_eq!(f.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn prepaid_holds_protect_against_concurrent_spending_and_refunds_through_failover() {
    let f = Test::prepaid("hold").await;
    let mut order = f.fund(38).await;
    let request = f.chat("chat", true);
    let handle = tokio::spawn(async move { request.send().await.unwrap().text().await.unwrap() });
    tokio::time::timeout(std::time::Duration::from_secs(5), f.start.notified())
        .await
        .unwrap();
    let w = f.wallet().await;
    assert_eq!(w["heldNanoUsd"], 29_696_000);
    assert_eq!(w["availableNanoUsd"], 704000);
    assert_eq!(f.chat("chat", false).send().await.unwrap().status(), 402);
    order["refundId"] = json!(Uuid::new_v4().to_string());
    order["amountKrw"] = json!(1);
    f.post("wallet/refund", order, 402).await;
    f.release.notify_one();
    assert!(handle.await.unwrap().contains("[DONE]"));
    let w = f.wallet().await;
    assert_eq!(w["availableNanoUsd"], 30_366_000);
    assert_eq!(w["heldNanoUsd"], 0);
    assert_eq!(w["chargedNanoUsd"], 34000);
    assert_eq!(f.calls.lock().unwrap().len(), 2);
}
#[tokio::test]
async fn prepaid_missing_usage_and_truncated_streams_release_the_hold() {
    for mode in ["missing", "cut"] {
        let f = Test::prepaid(mode).await;
        f.fund(100).await;
        // A truncated stream can fail before the client receives its headers.
        let delivered = async { f.chat("chat", true).send().await?.bytes().await }.await;
        assert_eq!(delivered.is_err(), mode == "cut");
        assert_eq!(f.calls.lock().unwrap().len(), 1);
        let w = f.wallet().await;
        assert_eq!(w["availableNanoUsd"], 80_000_000);
        assert_eq!(w["heldNanoUsd"], 0);
        assert_eq!(w["chargedNanoUsd"], 0);
    }
}

#[tokio::test]
async fn prepaid_provider_purchases_and_actual_costs_are_separate_from_customer_credit() {
    let f = Test::prepaid("ok").await;
    let mut deposit =
        json!({"provider":"cheap","amountKrw":10000,"purchaseId":Uuid::new_v4().to_string()});
    for applied in [true, false] {
        assert_eq!(
            f.post("wallet/purchase", deposit.clone(), 200).await["applied"],
            applied
        );
    }
    deposit["amountKrw"] = json!(123);
    f.post("wallet/purchase", deposit.clone(), 409).await;
    deposit["provider"] = json!("unknown");
    f.post("wallet/purchase", deposit, 404).await;
    assert_eq!(f.wallet().await["availableNanoUsd"], 0);
    f.fund(100).await;
    assert_eq!(f.chat("chat", false).send().await.unwrap().status(), 200);
    let report = f.get("wallets").await;
    assert_eq!(report["providers"][0]["provider"], "cheap");
    assert_eq!(report["providers"][0]["reportedCostNanoUsd"], 12000);
    assert_eq!(report["providers"][0]["balanceNanoUsd"], 7_999_988_000_i64);
    assert_eq!(report["wallets"][0]["chargedNanoUsd"], 34000);
}

#[tokio::test]
async fn prepaid_never_confirms_uncommitted_debits_or_releases_uncertain_holds() {
    let mut f = Test::prepaid("ok").await;
    f.fund(38).await;
    let db = rusqlite::Connection::open(f.dir.path().join("prepaid.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER deny_charge BEFORE INSERT ON mock_suppliers BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
    assert_eq!(f.chat("chat", false).send().await.unwrap().status(), 503);
    for restart in [false, true] {
        if restart {
            f.restart().await;
        }
        let w = f.wallet().await;
        assert_eq!(w["heldNanoUsd"], 29_696_000);
        assert_eq!(w["chargedNanoUsd"], 0);
        assert_eq!(w["availableNanoUsd"], 704000);
        assert_eq!(f.get("wallets").await["providers"], json!([]));
    }
}

#[tokio::test]
async fn prepaid_charges_are_capped_and_unsafe_token_limits_are_rejected() {
    let f = Test::prepaid("overrun").await;
    f.fund(100).await;
    for opts in [
        json!({"max_tokens":0}),
        json!({"max_completion_tokens":4097}),
        json!({"max_tokens":1,"max_completion_tokens":2}),
        json!({"n":2}),
    ] {
        let mut data = opts;
        data["model"] = json!("chat");
        data["messages"] = json!([{"role":"user","content":"private-input"}]);
        let res = client()
            .unwrap()
            .post(format!("{}/v1/chat/completions", f.url))
            .bearer_auth(&f.customer)
            .json(&data)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 400);
    }
    assert!(f.calls.lock().unwrap().is_empty());
    assert_eq!(f.chat("chat", false).send().await.unwrap().status(), 200);
    let w = f.wallet().await;
    assert_eq!(w["cappedRequests"], 1);
    assert_eq!(w["chargedNanoUsd"], 29696000);
    assert_eq!(
        f.get("ledger").await["customers"][0]["revenueNanoUsd"],
        29696000
    );
    assert_eq!(f.get("kpi").await["observed"]["breaches"], 1);
}

#[tokio::test]
async fn prepaid_customers_cannot_credit_themselves_or_read_another_wallet() {
    let mut f = Test::prepaid("ok").await;
    let other = Uuid::new_v4().to_string();
    std::fs::write(f.dir.path().join("other"), &other).unwrap();
    f.config["customerKeyFiles"]["other"] = json!(f.dir.path().join("other"));
    f.restart().await;
    let order = f.fund(100).await;
    let c = client().unwrap();
    let res = c
        .post(format!("{}/v1/wallet/orders", f.url))
        .bearer_auth(&other)
        .json(&order)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let w = c
        .get(format!("{}/v1/wallet?customer=buyer", f.url))
        .bearer_auth(&other)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(w["customer"], "other");
    assert_eq!(w["availableNanoUsd"], 0);
    assert_eq!(w["orders"], json!([]));
    let res = c
        .post(format!("{}/console/wallet", f.url))
        .header("Origin", &f.url)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
}

#[tokio::test]
async fn cooldown_is_shared_by_aliases_and_fixed_routes_before_reservation() {
    let f = Test::new("pause").await;
    let first = f.chat("chat", false).send().await.unwrap();
    assert_eq!(first.status(), 503);
    assert_eq!(first.headers()["retry-after"], "60");
    let response = f.chat("chat", false).send().await.unwrap();
    assert_eq!(response.status(), 429);
    let seconds = response.headers()["retry-after"]
        .to_str()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!((1..=60).contains(&seconds));
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"]["code"],
        "provider_cooldown"
    );
    let report = f
        .post(
            "simulate",
            json!({"customer":"buyer","request":{"model":"chat"},"inputTokens":8,"outputTokens":2}),
            200,
        )
        .await;
    assert_eq!(report["denied"], "provider_cooldown");
    assert_eq!(report["used"], 1);
    assert_eq!(
        report["plan"]["excluded"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["reason"] == "provider_cooldown")
            .count(),
        2
    );
    let fixed = client()
        .unwrap()
        .post(format!("{}/v1/chat/completions", f.url))
        .bearer_auth(&f.operator)
        .json(&json!({"model":"cheap","messages":[{}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(fixed.status(), 429);
    assert!(
        fixed.headers()["retry-after"]
            .to_str()
            .unwrap()
            .parse::<u64>()
            .unwrap()
            > 60
    );
    assert_eq!(*f.calls.lock().unwrap(), ["cheap", "backup"]);
    let ledger = f.get("ledger").await;
    assert_eq!(ledger["customers"][0]["charged"], 0);
    assert_eq!(ledger["customers"][0]["requests"], 1);
    assert_eq!(ledger["recent"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn reef_key_is_file_loaded_read_only_and_cannot_overlap_other_roles() {
    let mut f = Test::new("ok").await;
    let key = Uuid::new_v4().to_string();
    let file = f.dir.path().join("monitor");
    std::fs::write(&file, &key).unwrap();
    f.config["metricsTokenFile"] = json!(file);
    f.restart().await;
    let http = client().unwrap();
    let get = |path: &str| http.get(format!("{}{path}", f.url)).bearer_auth(&key);
    let metrics = get("/metrics")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let row = metrics["models"][0].as_object().unwrap();
    assert_eq!(row.len(), 23);
    for key in [
        "semanticReviews",
        "semanticReused",
        "semanticLocal",
        "semanticDisagreements",
        "semanticUnresolved",
        "qualityChecked",
        "qualityRejected",
        "qualityRetries",
        "qualityRecovered",
        "qualityRetryMs",
    ] {
        assert_eq!(row[key], 0);
    }
    assert_eq!(row["adaptiveSimple"], 0);
    assert_eq!(row["adaptiveQuality"], 0);
    assert!(!row.contains_key("provider") && !row.contains_key("region"));
    for path in ["/admin/ledger", "/admin/rules", "/v1/models", "/v1/wallet"] {
        assert_eq!(get(path).send().await.unwrap().status(), 403);
    }
    for path in ["/metrics", "/v1/chat/completions", "/admin/rollback"] {
        assert_eq!(
            http.post(format!("{}{path}", f.url))
                .bearer_auth(&key)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
    assert_eq!(
        get("/metrics")
            .header("authorization", "Bearer invalid")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert!(f.calls.lock().unwrap().is_empty());
    for forbidden in [&f.operator, &f.customer, "too-short"] {
        std::fs::write(&file, forbidden).unwrap();
        assert!(Config::read(&f.dir.path().join("config.json"), false).is_err());
    }
}

#[tokio::test]
async fn shared_trace_does_not_merge_distinct_requests_or_bypass_dedup() {
    let f = Test::new("ok").await;
    let trace = Uuid::new_v4().to_string();
    let keys = [Uuid::new_v4().to_string(), Uuid::new_v4().to_string()];
    for (index, expected) in [(0, 200), (1, 200), (0, 409)] {
        let res = f
            .chat("chat", false)
            .header("x-trace-id", &trace)
            .header("idempotency-key", &keys[index])
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), expected);
        assert_eq!(res.headers()["x-trace-id"], trace);
    }
    let ledger = f.get("ledger").await;
    assert_eq!(ledger["customers"][0]["requests"], 2);
    for (i, key) in keys.iter().rev().enumerate() {
        assert_eq!(ledger["recent"][i]["trace"], trace);
        assert_eq!(&ledger["recent"][i]["request"], key);
    }
    assert_eq!(f.calls.lock().unwrap().len(), 2);
}

fn adaptive_rules(f: &Test) -> Value {
    let mut rules = f.config["rules"].clone();
    let offer = &mut rules["buyer"]["models"]["chat"];
    offer["strategy"] = json!("adaptive");
    offer["arena"] = json!({"runId":Uuid::new_v4().to_string(),"role":"manta","total":8,
        "passed":{"cheap":6,"backup":8,"foreign":8,"pricey":8}});
    rules
}

#[tokio::test]
async fn adaptive_plan_live_and_reef_agree_without_relaxing_policy() {
    let mut f = Test::new("ok").await;
    let monitor = Uuid::new_v4().to_string();
    let key = f.dir.path().join("monitor");
    std::fs::write(&key, &monitor).unwrap();
    f.config["metricsTokenFile"] = json!(key);
    f.restart().await;
    let mut rules = adaptive_rules(&f);
    let simulate = |text: &str| json!({"customer":"buyer","request":{"model":"chat","messages":[{"role":"user","content":text}]},"inputTokens":20,"outputTokens":10});
    let mut req = simulate("hello");
    req["rules"] = rules.clone();
    let preview = f.post("simulate", req, 200).await;
    assert_eq!(preview["plan"]["candidates"][0]["id"], "cheap");
    assert_eq!(preview["plan"]["intent"], "simple");
    assert_eq!(preview["plan"]["candidates"].as_array().unwrap().len(), 2);
    assert!(f.calls.lock().unwrap().is_empty());
    f.post("rules", json!({"expectedVersion":1,"rules":rules}), 200)
        .await;
    let code = simulate("이 함수 오류를 고쳐줘");
    let report = f.post("simulate", code.clone(), 200).await;
    let plan = &report["plan"];
    assert_eq!(plan["intent"], "code");
    assert_eq!(plan["candidates"][0]["id"], "backup");
    assert_eq!(plan["candidates"][0]["arenaPassed"], 8);
    assert_eq!(plan["candidates"][1]["role"], "fallback");
    assert!(!plan.to_string().contains("고쳐줘"));
    let mut tools = simulate("hello");
    tools["request"]["tools"] = json!([{"type":"function"}]);
    assert_eq!(
        f.post("simulate", tools, 200).await["plan"]["intent"],
        "tools"
    );
    let long = f.post("simulate", simulate(&"a".repeat(241)), 200).await;
    assert_eq!(long["plan"]["intent"], "complex");
    assert_eq!(long["plan"]["candidates"][0]["id"], "backup");
    let mut blocked = simulate("hello");
    rules["buyer"]["models"]["chat"]["arena"]["passed"] = json!({"foreign":8});
    blocked["rules"] = rules;
    assert_eq!(
        f.post("simulate", blocked, 200).await["denied"],
        "no_eligible_offer"
    );
    for input in [simulate("hello"), code] {
        client()
            .unwrap()
            .post(format!("{}/v1/chat/completions", f.url))
            .bearer_auth(&f.customer)
            .json(&input["request"])
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }
    assert_eq!(*f.calls.lock().unwrap(), ["cheap", "backup"]);
    let metrics: Value = client()
        .unwrap()
        .get(format!("{}/metrics", f.url))
        .bearer_auth(monitor)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(metrics["models"][2]["adaptiveQuality"], 1);
    assert_eq!(metrics["models"][3]["adaptiveSimple"], 1);
    assert!(!metrics.to_string().contains("arena"));
}

#[tokio::test]
async fn adaptive_does_not_fall_back_to_unscored_routes() {
    let f = Test::new("busy").await;
    let mut rules = adaptive_rules(&f);
    let offer = &mut rules["buyer"]["models"]["chat"];
    offer["arena"]["passed"] = json!({"cheap":9});
    f.post("rules", json!({"expectedVersion":1,"rules":rules}), 400)
        .await;
    rules["buyer"]["models"]["chat"]["arena"]["passed"] = json!({"cheap":6});
    f.post("rules", json!({"expectedVersion":1,"rules":rules}), 200)
        .await;
    assert_eq!(f.chat("chat", false).send().await.unwrap().status(), 503);
    assert_eq!(*f.calls.lock().unwrap(), ["cheap"]);
}

#[tokio::test]
async fn adaptive_avoids_a_busy_primary_and_remembers_a_failed_attempt() {
    let f = Test::new("hold").await;
    let rules = adaptive_rules(&f);
    f.post("rules", json!({"expectedVersion":1,"rules":rules}), 200)
        .await;
    let call = tokio::spawn(f.chat("chat", false).send());
    tokio::time::timeout(std::time::Duration::from_secs(15), f.start.notified())
        .await
        .unwrap();
    let request = json!({"customer":"buyer","request":{"model":"chat","messages":[{"role":"user","content":"hi"}]},"inputTokens":5,"outputTokens":10});
    let busy = f.post("simulate", request.clone(), 200).await;
    let candidates = &busy["plan"]["candidates"];
    assert_eq!(candidates[0]["id"], "backup");
    assert_eq!(candidates[1]["busy"], true);
    f.release.notify_one();
    assert_eq!(call.await.unwrap().unwrap().status(), 200);
    let after = f.post("simulate", request, 200).await;
    let candidates = &after["plan"]["candidates"];
    assert_eq!(candidates[0]["id"], "backup");
    assert_eq!(candidates[1]["busy"], false);
    assert_eq!(candidates[1]["recentFailure"], true);
    assert_eq!(*f.calls.lock().unwrap(), ["cheap", "backup"]);
}

async fn guarded_test(mode: &'static str, reference: &str) -> Test {
    let f = Test::new(mode).await;
    let mut rules = adaptive_rules(&f);
    rules["buyer"]["models"]["chat"]["arena"]["qualityReference"] = json!(reference);
    f.post("rules", json!({"expectedVersion":1,"rules":rules}), 200)
        .await;
    f
}

#[tokio::test]
async fn quality_checks_buffer_before_delivery_and_charge_only_once() {
    for stream in [false, true] {
        let f = guarded_test("verify", "backup").await;
        let r = f.chat("chat", stream).send().await.unwrap();
        assert_eq!(r.status(), 200);
        let text = r.text().await.unwrap();
        assert!(text.contains("private-output"));
        assert!(!text.contains("rejected-partial"));
        assert_eq!(text.contains("[DONE]"), stream);
        assert_eq!(*f.calls.lock().unwrap(), ["cheap", "backup"]);
        let ledger = f.get("ledger").await;
        let customer = &ledger["customers"][0];
        assert_eq!(customer["requests"], 1);
        assert_eq!(customer["charged"], 1);
        assert_eq!(customer["revenueNanoUsd"], 34000);
        assert_eq!(customer["reportedCostNanoUsd"], 34000);
        assert_eq!(ledger["recent"][0]["result"], "quality_truncated");
        assert!(ledger["recent"][0]["revenueNanoUsd"].is_null());
        assert_eq!(ledger["recent"][1]["result"], "ok");
        let metrics: Value = client()
            .unwrap()
            .get(format!("{}/metrics", f.url))
            .bearer_auth(&f.operator)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(metrics["models"][3]["qualityRejected"], 1);
        assert_eq!(metrics["models"][3]["qualityRetries"], 1);
        assert_eq!(metrics["models"][2]["qualityRecovered"], 1);
        let logs = serde_json::to_string(&*f.logs.lock().unwrap()).unwrap();
        assert!(!logs.contains("rejected-partial") && !logs.contains("private-"));
    }
}

#[tokio::test]
async fn quality_does_not_retry_a_filter_or_escape_the_approved_pool() {
    for (mode, reference, status) in [
        ("filtered", "backup", 200),
        ("verify", "foreign", 502),
        ("verify", "cheap", 502),
        ("empty", "backup", 502),
    ] {
        let f = guarded_test(mode, reference).await;
        let r = f.chat("chat", false).send().await.unwrap();
        assert_eq!(r.status(), status);
        let calls = f.calls.lock().unwrap().clone();
        if mode == "empty" {
            assert_eq!(calls, ["cheap", "backup"])
        } else {
            assert_eq!(calls, ["cheap"])
        }
        if status == 502 {
            assert_eq!(f.get("ledger").await["customers"][0]["charged"], 0)
        }
    }
    let f = guarded_test("verify", "backup").await;
    let r=client().unwrap().post(format!("{}/v1/chat/completions",f.url)).bearer_auth(&f.customer)
        .json(&json!({"model":"chat","messages":[{"role":"user","content":"Hello"}],"provider":{"allow_fallbacks":false}}))
        .send().await.unwrap();
    assert_eq!(r.status(), 502);
    assert_eq!(*f.calls.lock().unwrap(), ["cheap"]);
    let mut rules = adaptive_rules(&f);
    rules["buyer"]["models"]["chat"]["arena"]["qualityReference"] = json!("unpriced");
    f.post("rules", json!({"expectedVersion":2,"rules":rules}), 400)
        .await;
}

async fn judge_test(mode: &'static str) -> Test {
    judge_options(mode, false, false).await
}

async fn judge_options(mode: &'static str, reuse: bool, trust: bool) -> Test {
    let f = Test::new(mode).await;
    let mut rules = adaptive_rules(&f);
    let offer = &mut rules["buyer"]["models"]["chat"];
    offer["outputNanoUsd"] = json!(7000);
    offer["arena"]["qualityReference"] = json!("backup");
    offer["arena"]["semanticJudge"] = json!("pricey");
    offer["arena"]["structuredJudge"] = json!(mode == "judge-structured");
    offer["arena"]["selectiveReview"] = json!(reuse);
    offer["arena"]["trustExpectedAnswers"] = json!(trust);
    f.post("rules", json!({"expectedVersion":1,"rules":rules}), 200)
        .await;
    f
}

#[tokio::test]
async fn exact_repeats_reuse_only_decisions_and_charge_only_real_calls() {
    let f = judge_options("judge-structured", true, false).await;
    for _ in 0..2 {
        let res = f.chat("chat", false).send().await.unwrap();
        assert_eq!(res.status(), 200);
        assert_eq!(
            res.json::<Value>().await.unwrap()["choices"][0]["message"]["content"],
            "right"
        );
    }
    assert_eq!(
        *f.calls.lock().unwrap(),
        ["cheap", "pricey", "backup", "pricey", "cheap", "backup"]
    );
    let ledger = f.get("ledger").await;
    assert_eq!(ledger["customers"][0]["charged"], 2);
    assert_eq!(ledger["customers"][0]["reportedCostNanoUsd"], 104000);
    assert_eq!(ledger["recent"].as_array().unwrap().len(), 6);
}

#[tokio::test]
async fn only_trusted_single_turn_contracts_skip_review_and_still_reject_mismatches() {
    for (trust, system) in [(false, false), (true, false), (true, true)] {
        let f = judge_options("judge-correct", false, trust).await;
        let mut messages = vec![json!({"role":"user","content":"private-input"})];
        if system {
            messages.insert(0, json!({"role":"system","content":"private-system"}));
        }
        let res = client()
            .unwrap()
            .post(format!("{}/v1/chat/completions", f.url))
            .bearer_auth(&f.customer)
            .json(&json!({"model":"chat","messages":messages,"remora_verify":{"answer":"right"}}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        assert_eq!(
            res.json::<Value>().await.unwrap()["choices"][0]["message"]["content"],
            "right"
        );
        let mut expected = vec!["cheap", "backup"];
        if !trust || system {
            expected.push("pricey");
        }
        assert_eq!(*f.calls.lock().unwrap(), expected);
    }
}

#[tokio::test]
async fn uncertain_and_invalid_reviews_are_never_reused() {
    for (mode, count) in [("judge-unknown", 8), ("judge-invalid", 4)] {
        let f = judge_options(mode, true, false).await;
        for _ in 0..2 {
            assert_eq!(f.chat("chat", false).send().await.unwrap().status(), 502);
        }
        assert_eq!(f.calls.lock().unwrap().len(), count);
    }
}

#[tokio::test]
async fn independent_judge_is_review_only_rechecks_and_accounts_for_all_costs() {
    let f = judge_test("judge-correct").await;
    let req = json!({"model":"chat","messages":[{"role":"system","content":"private-system"},{"role":"user","content":"answer the question"}]});
    let plan = f
        .post(
            "simulate",
            json!({"customer":"buyer","request":req,"inputTokens":8,"outputTokens":2}),
            200,
        )
        .await;
    assert_eq!(plan["plan"]["semanticJudge"], "pricey");
    assert_eq!(plan["plan"]["candidates"].as_array().unwrap().len(), 2);
    let response = client()
        .unwrap()
        .post(format!("{}/v1/chat/completions", f.url))
        .bearer_auth(&f.customer)
        .json(&req)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<Value>().await.unwrap()["choices"][0]["message"]["content"],
        "right"
    );
    assert_eq!(
        *f.calls.lock().unwrap(),
        ["cheap", "pricey", "backup", "pricey"]
    );
    let ledger = f.get("ledger").await;
    let totals = &ledger["customers"][0];
    assert_eq!(totals["requests"], 1);
    assert_eq!(totals["charged"], 1);
    assert_eq!(totals["revenueNanoUsd"], 38000);
    assert_eq!(totals["reportedCostNanoUsd"], 70000);
    let kpi = &f.get("kpi").await["observed"];
    for field in [
        "reportedInputTokens",
        "reportedOutputTokens",
        "reportedCostNanoUsd",
        "revenueNanoUsd",
    ] {
        assert_eq!(kpi[field], totals[field], "{field}");
    }
    assert_eq!(kpi["attempts"], 4);
    assert_eq!(kpi["reviews"], 2);
    assert_eq!(kpi["fallbacks"], 1);
    assert_eq!(kpi["charged"], 1);
    assert!(kpi["marginPct"].as_f64().unwrap() < 0.0);
    assert!(kpi["savingsPct"].is_null());
    assert_eq!(ledger["recent"][0]["result"], "review_fail");
    assert_eq!(ledger["recent"][1]["result"], "quality_semantic");
    assert_eq!(ledger["recent"][2]["result"], "review_pass");
    assert_eq!(ledger["recent"][3]["revenueNanoUsd"], 38000);
    assert!(
        !serde_json::to_string(&*f.logs.lock().unwrap())
            .unwrap()
            .contains("private-system")
    );
    let denied=client().unwrap().post(format!("{}/v1/chat/completions",f.url)).bearer_auth(&f.customer)
        .json(&json!({"model":"chat","messages":req["messages"],"provider":{"only":["cheap","backup"]}}))
        .send().await.unwrap();
    assert_eq!(denied.status(), 403);
    assert_eq!(f.calls.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn judge_must_return_an_exact_verdict_and_cannot_release_an_unverified_answer() {
    for (mode, calls) in [("judge-invalid", 2), ("judge-unknown", 4)] {
        let f = judge_test(mode).await;
        let res = f.chat("chat", true).send().await.unwrap();
        assert_eq!(res.status(), 502);
        assert!(!res.text().await.unwrap().contains("wrong"));
        assert_eq!(f.calls.lock().unwrap().len(), calls);
        let report = f.get("kpi").await;
        assert_eq!(
            report["observed"]["fallbacks"],
            if calls == 2 { 0 } else { 1 }
        );
        assert_eq!(report["observed"]["reviews"], calls / 2);
        let ledger = f.get("ledger").await;
        assert_eq!(ledger["customers"][0]["charged"], 0);
        assert_eq!(ledger["customers"][0]["pending"], 0);
    }
}

#[tokio::test]
async fn advertised_catalog_scopes_the_plan_and_wire_request_and_respects_forced_tools() {
    let f = Test::new("tool-scope").await;
    let mut rules = f.config["rules"].clone();
    for bad in [json!([]), json!(["read", "read"]), json!(["bad name"])] {
        rules["buyer"]["models"]["chat"]["advertisedTools"] = bad;
        f.post("rules", json!({"expectedVersion":1,"rules":rules}), 400)
            .await;
    }
    rules["buyer"]["models"]["chat"]["advertisedTools"] = json!(["read"]);
    f.post("rules", json!({"expectedVersion":1,"rules":rules}), 200)
        .await;
    let req = json!({"model":"chat","messages":[{"role":"user","content":"inspect"}],
        "tools":[{"type":"function","function":{"name":"read","parameters":{"type":"object"}}},
                 {"type":"function","function":{"name":"write"}}]});
    let plan = f
        .post(
            "simulate",
            json!({"customer":"buyer","request":req,"inputTokens":10,"outputTokens":2}),
            200,
        )
        .await;
    assert_eq!(plan["plan"]["removedTools"], 1);
    let send = |body: Value| {
        client()
            .unwrap()
            .post(format!("{}/v1/chat/completions", f.url))
            .bearer_auth(&f.customer)
            .json(&body)
            .send()
    };
    let mut forced = req.clone();
    forced["tool_choice"] = json!({"type":"function","function":{"name":"write"}});
    assert_eq!(send(forced).await.unwrap().status(), 400);
    let mut none = req.clone();
    none["tools"] = json!([req["tools"][1]]);
    assert_eq!(send(none).await.unwrap().status(), 400);
    assert!(f.calls.lock().unwrap().is_empty());
    let mut good = req.clone();
    good["tool_choice"] = json!({"type":"function","function":{"name":"read"}});
    assert_eq!(send(good).await.unwrap().status(), 200);
    assert_eq!(f.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn compact_tools_trims_parameter_prose_without_dropping_constraints_or_property_names() {
    let f = Test::new("compact-tools").await;
    let mut rules = f.config["rules"].clone();
    rules["buyer"]["models"]["chat"]["compactTools"] = json!(true);
    f.post("rules", json!({"expectedVersion":1,"rules":rules}), 200)
        .await;
    let req = json!({
        "model": "chat",
        "messages": [{"role": "user", "content": "create an item"}],
        "tools": [{
            "type": "function",
            "function": {
                "name": "create_item",
                "description": "Create   a new\nitem.",
                "parameters": {
                    "type": "object",
                    "title": "CreateItemArgs",
                    "description": "Root prose to drop",
                    "required": ["title", "slot"],
                    "properties": {
                        "title": {"type": "string", "description": "Verbose title prose", "examples": ["x"]},
                        "description": {"type": "string", "description": "Verbose desc prose", "default": ""},
                        "slot": {"type": "string", "pattern": "^\\d{4}-\\d{2}-\\d{2}$", "description": "YYYY-MM-DD"},
                        "items": {
                            "type": "array",
                            "description": "Drop array prose",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "op": {"type": "string", "enum": ["add", "del"], "description": "Drop enum prose"}
                                },
                                "required": ["op"]
                            }
                        }
                    }
                }
            }
        }]
    });
    let plan = f
        .post(
            "simulate",
            json!({"customer":"buyer","request":req,"inputTokens":10,"outputTokens":2}),
            200,
        )
        .await;
    assert!(plan["plan"]["compactedToolBytes"].as_u64().unwrap() > 100);
    let res = client()
        .unwrap()
        .post(format!("{}/v1/chat/completions", f.url))
        .bearer_auth(&f.customer)
        .json(&req)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(f.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn login_ticket_is_single_use_and_zero_model_onboarding_updates_live_gate() {
    let dir = std::env::temp_dir().join(format!("remora-onboard-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let op_key = format!("op_{}", uuid::Uuid::new_v4().simple());
    let manta_key = format!("mt_{}", uuid::Uuid::new_v4().simple());
    let op_path = dir.join("operator.key");
    let manta_path = dir.join("manta.key");
    let state_path = dir.join("ledger.sqlite");
    let cfg_path = dir.join("router.json");
    std::fs::write(&op_path, format!("{op_key}\n")).unwrap();
    std::fs::write(&manta_path, format!("{manta_key}\n")).unwrap();
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "port": 0,
            "tokenFile": op_path,
            "stateFile": state_path,
            "customerKeyFiles": {"manta": manta_path},
            "models": [],
            "aliases": {},
            "rules": {}
        }))
        .unwrap(),
    )
    .unwrap();

    let cfg = Config::read(&cfg_path, false).unwrap();
    let (listener, router) = remora::bind(cfg, None, Arc::new(|_| {})).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(axum::serve(listener, router).into_future());
    let http = client().unwrap();

    // 1. Login link requires operator auth.
    assert_eq!(
        http.post(format!("{url}/admin/login-link"))
            .bearer_auth(&manta_key)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let link_res: Value = http
        .post(format!("{url}/admin/login-link"))
        .bearer_auth(&op_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ticket_url = link_res["url"].as_str().unwrap().to_owned();
    assert_eq!(link_res["expiresInSeconds"], 60);
    assert!(ticket_url.starts_with(&format!("{url}/console/t/")));
    assert!(ticket_url.len() <= 56);
    assert!(!ticket_url.contains(&op_key));

    // 2. First redemption succeeds and sets session cookie; replay is rejected.
    let redeem = http.get(&ticket_url).send().await.unwrap();
    assert_eq!(redeem.status(), 303);
    assert_eq!(redeem.headers()["location"], "/console?page=connect");
    let cookie = redeem.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let replay = http.get(&ticket_url).send().await.unwrap();
    assert_eq!(replay.status(), 303);
    assert_eq!(
        replay.headers()["location"],
        "/console?page=connect&denied=true"
    );
    assert!(!replay.headers().contains_key("set-cookie"));

    // 3. Unauthenticated provider POST is blocked; authenticated POST saves key & activates remora-gate.
    let secret = "sk-test-never-echo-9876543210";
    assert_eq!(
        http.post(format!("{url}/console/providers"))
            .header("origin", &url)
            .form(&[("provider", "openai"), ("api_key", secret)])
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let save_openai = http
        .post(format!("{url}/console/providers"))
        .header("origin", &url)
        .header("cookie", &cookie)
        .form(&[("provider", "openai"), ("api_key", secret)])
        .send()
        .await
        .unwrap();
    assert_eq!(save_openai.status(), 303);
    assert_eq!(
        save_openai.headers()["location"],
        "/console?page=connect&saved=openai"
    );

    // Key file written with 0600 permissions and HTML never echoes secret.
    let key_file = dir.join("openai.key");
    assert_eq!(std::fs::read_to_string(&key_file).unwrap().trim(), secret);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&key_file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let page = http
        .get(format!("{url}/console?page=connect&saved=openai"))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page.contains("API 키 빠른 연결"));
    assert!(page.contains("gpt-5.4"));
    assert!(!page.contains(secret));

    // Customer /v1/models immediately exposes remora-gate without restart.
    let models: Value = http
        .get(format!("{url}/v1/models"))
        .bearer_auth(&manta_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert_eq!(ids, vec!["remora-gate"]);

    // 4. Adding Gemini upgrades remora-gate to adaptive multi-tier and persists valid router.json.
    let save_gemini = http
        .post(format!("{url}/console/providers"))
        .header("origin", &url)
        .header("cookie", &cookie)
        .form(&[
            ("provider", "gemini"),
            ("api_key", "AIza-test-secret-012345"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(save_gemini.status(), 303);
    let rules: Value = http
        .get(format!("{url}/admin/rules"))
        .bearer_auth(&op_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        rules["rules"]["manta"]["models"]["remora-gate"]["strategy"],
        "adaptive"
    );
    assert_eq!(
        rules["rules"]["manta"]["models"]["remora-gate"]["compactTools"],
        true
    );
    // Persisted router.json passes full Config::read validation cleanly.
    let reloaded = Config::read(&cfg_path, false).unwrap();
    assert!(reloaded.aliases.contains_key("remora-gate"));
    assert!(reloaded.models.iter().any(|m| m.id == "gpt-5.4"));
    assert!(reloaded.models.iter().any(|m| m.id == "gemini-4-neon"));

    server.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn anthropic_messages_endpoint_routes_claude_code_and_upstream_anthropic() {
    use axum::{
        Router, extract::Request as AxumRequest, response::Response as AxumResponse, routing::post,
    };

    // Mock upstream supporting BOTH OpenAI /v1/chat/completions and Anthropic /v1/messages.
    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let seen_oai = seen.clone();
    let seen_ant = seen.clone();
    let upstream = Router::new()
        .route(
            "/v1/chat/completions",
            post(move |req: AxumRequest| {
                let seen = seen_oai.clone();
                async move {
                    let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024)
                        .await
                        .unwrap();
                    let body: Value = serde_json::from_slice(&bytes).unwrap();
                    seen.lock()
                        .unwrap()
                        .push(("openai".into(), body["model"].as_str().unwrap().into()));
                    if body["stream"] == true {
                        let sse = concat!(
                            "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello \"}}]}\n\n",
                            "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Claude\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":4}}\n\n",
                            "data: [DONE]\n\n"
                        );
                        AxumResponse::builder()
                            .status(200)
                            .header("content-type", "text/event-stream")
                            .body(axum::body::Body::from(sse))
                            .unwrap()
                    } else {
                        let resp = json!({
                            "id": "chatcmpl-2",
                            "object": "chat.completion",
                            "model": body["model"],
                            "choices": [{
                                "index": 0,
                                "message": {
                                    "role": "assistant",
                                    "content": null,
                                    "tool_calls": [{
                                        "id": "call_read_1",
                                        "type": "function",
                                        "function": {"name": "read_file", "arguments": "{\"path\":\"src/lib.rs\"}"}
                                    }]
                                },
                                "finish_reason": "tool_calls"
                            }],
                            "usage": {"prompt_tokens": 20, "completion_tokens": 8, "total_tokens": 28}
                        });
                        AxumResponse::builder()
                            .status(200)
                            .header("content-type", "application/json")
                            .body(axum::body::Body::from(resp.to_string()))
                            .unwrap()
                    }
                }
            }),
        )
        .route(
            "/v1/messages",
            post(move |req: AxumRequest| {
                let seen = seen_ant.clone();
                async move {
                    assert_eq!(req.headers()["anthropic-version"], "2023-06-01");
                    assert_eq!(req.headers()["x-api-key"], "sk-ant-mock-upstream-key");
                    let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024)
                        .await
                        .unwrap();
                    let body: Value = serde_json::from_slice(&bytes).unwrap();
                    seen.lock()
                        .unwrap()
                        .push(("anthropic".into(), body["model"].as_str().unwrap().into()));
                    let resp = json!({
                        "id": "msg_upstream_1",
                        "type": "message",
                        "role": "assistant",
                        "model": body["model"],
                        "content": [{"type": "text", "text": "From native Anthropic upstream"}],
                        "stop_reason": "end_turn",
                        "usage": {"input_tokens": 15, "output_tokens": 6}
                    });
                    AxumResponse::builder()
                        .status(200)
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(resp.to_string()))
                        .unwrap()
                }
            }),
        );
    let up_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_url = format!("http://{}/v1", up_listener.local_addr().unwrap());
    let up_task = tokio::spawn(axum::serve(up_listener, upstream).into_future());

    let dir = std::env::temp_dir().join(format!("remora-anthropic-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let op_key = format!("op_{}", uuid::Uuid::new_v4().simple());
    let manta_key = format!("mt_{}", uuid::Uuid::new_v4().simple());
    let op_path = dir.join("operator.key");
    let manta_path = dir.join("manta.key");
    let ant_path = dir.join("anthropic.key");
    let state_path = dir.join("ledger.sqlite");
    let cfg_path = dir.join("router.json");
    std::fs::write(&op_path, format!("{op_key}\n")).unwrap();
    std::fs::write(&manta_path, format!("{manta_key}\n")).unwrap();
    std::fs::write(&ant_path, "sk-ant-mock-upstream-key\n").unwrap();
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "port": 0,
            "tokenFile": op_path,
            "stateFile": state_path,
            "customerKeyFiles": {"manta": manta_path},
            "models": [
                {
                    "id": "fast-oai",
                    "provider": "openai",
                    "region": "us",
                    "baseUrl": up_url,
                    "inputMicroUsd": 0.25,
                    "outputMicroUsd": 1.5,
                    "tools": true,
                    "streaming": true
                },
                {
                    "id": "claude-native",
                    "provider": "anthropic",
                    "runtime": "anthropic",
                    "region": "us",
                    "baseUrl": up_url,
                    "keyFile": ant_path,
                    "inputMicroUsd": 3.0,
                    "outputMicroUsd": 15.0,
                    "tools": true,
                    "streaming": true
                }
            ],
            "aliases": {
                "remora-gate": ["fast-oai"]
            },
            "rules": {
                "manta": {
                    "requestLimit": 100,
                    "models": {
                        "remora-gate": {
                            "strategy": "priority",
                            "inputNanoUsd": 15000,
                            "outputNanoUsd": 60000,
                            "minMarginBps": 0,
                            "compactTools": true
                        },
                        "claude-native": {
                            "strategy": "priority",
                            "inputNanoUsd": 15000,
                            "outputNanoUsd": 60000,
                            "minMarginBps": 0
                        }
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let cfg = Config::read(&cfg_path, false).unwrap();
    let (listener, router) = remora::bind(cfg, None, Arc::new(|_| {})).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(axum::serve(listener, router).into_future());
    let http = client().unwrap();

    // 1. Claude Code style POST /v1/messages with x-api-key and claude-* model auto-maps to remora-gate (non-streaming tool_use).
    let res: Value = http
        .post(format!("{url}/v1/messages"))
        .header("x-api-key", &manta_key)
        .header("anthropic-version", "2023-06-01")
        .json(&json!({
            "model": "claude-sonnet-4-6",
            "max_tokens": 128,
            "system": "Be brief.",
            "messages": [{"role": "user", "content": "Read src/lib.rs"}],
            "tools": [{
                "name": "read_file",
                "description": "Read a workspace file",
                "input_schema": {"type": "object", "properties": {"path": {"type": "string", "description": "Verbose path description"}}, "required": ["path"]}
            }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(res["type"], "message");
    assert_eq!(res["model"], "claude-sonnet-4-6");
    assert_eq!(res["stop_reason"], "tool_use");
    assert_eq!(res["content"][0]["type"], "tool_use");
    assert_eq!(res["content"][0]["name"], "read_file");
    assert_eq!(res["content"][0]["input"]["path"], "src/lib.rs");
    assert_eq!(res["usage"]["input_tokens"], 20);

    // 2. Claude Code streaming SSE via POST /v1/messages -> OpenAI upstream -> Anthropic SSE.
    let sse_text = http
        .post(format!("{url}/v1/messages"))
        .header("x-api-key", &manta_key)
        .header("anthropic-version", "2023-06-01")
        .json(&json!({
            "model": "claude-sonnet-4-6",
            "max_tokens": 64,
            "stream": true,
            "messages": [{"role": "user", "content": "Hi"}]
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(sse_text.contains("event: message_start"));
    assert!(sse_text.contains("Hello "));
    assert!(sse_text.contains("Claude"));
    assert!(sse_text.contains("event: message_stop"));

    // 3. OpenAI caller -> Remora -> native Anthropic /v1/messages upstream!
    let oai_res: Value = http
        .post(format!("{url}/v1/chat/completions"))
        .bearer_auth(&manta_key)
        .json(&json!({
            "model": "claude-native",
            "messages": [{"role": "user", "content": "Ping"}]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        oai_res["choices"][0]["message"]["content"],
        "From native Anthropic upstream"
    );
    assert_eq!(oai_res["usage"]["prompt_tokens"], 15);
    assert_eq!(oai_res["usage"]["completion_tokens"], 6);

    // 4. Verify all 3 calls were metered in the SQLite ledger.
    let ledger: Value = http
        .get(format!("{url}/admin/ledger"))
        .bearer_auth(&op_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ledger["customers"][0]["requests"], 3);
    assert_eq!(ledger["customers"][0]["charged"], 3);
    assert_eq!(ledger["recent"].as_array().unwrap().len(), 3);
    assert_eq!(seen.lock().unwrap().len(), 3);

    server.abort();
    up_task.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
