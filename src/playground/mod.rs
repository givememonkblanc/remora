use anyhow::{Context, Result, ensure};
use axum::{Router, response::Html, routing::get};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::{net::TcpListener, task::JoinSet};
use uuid::Uuid;

pub async fn run(export: bool) -> Result<()> {
    let mut cards = String::new();
    for region in ["any", "kr", "jp"] {
        for margin in [15, 50] {
            for down in [false, true] {
                cards.push_str(&scenario(region, margin, down).await?);
            }
        }
    }
    let page = include_str!("index.html").replace("<!-- results -->", &cards);
    if export {
        print!("{page}");
        return Ok(());
    }
    // All mock servers have stopped. The browser can only retrieve the finished report.
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    println!("Remora Playground  http://{}/", listener.local_addr()?);
    let app = Router::new().route("/", get(move || async move { Html(page) }));
    axum::serve(listener, app)
        .with_graceful_shutdown(remora::shutdown())
        .await?;
    Ok(())
}

async fn scenario(region: &str, margin: u16, down: bool) -> Result<String> {
    // Isolate recent failures and quota counters so the order of scenarios never matters.
    let mut workers = JoinSet::new();
    let operator = Uuid::new_v4().to_string();
    let buyer = Uuid::new_v4().to_string();
    let mut config = crate::sandbox::fixture(
        &mut workers,
        down,
        operator.clone(),
        Some(buyer.clone()),
        margin * 100,
    )
    .await?;
    config.validate(false)?;
    let mut providers = Vec::new();
    for model in &config.models {
        providers.push((
            model.id.clone(),
            model.wire().to_owned(),
            model
                .region
                .as_ref()
                .context("region")?
                .to_ascii_uppercase(),
            model.input_micro_usd.context("input rate")?,
            model.output_micro_usd.context("output rate")?,
        ));
    }
    let (listener, router) = remora::bind(config, None, Arc::new(|_| {})).await?;
    let url = format!("http://{}", listener.local_addr()?);
    workers.spawn(axum::serve(listener, router).into_future());
    let client = remora::client()?;
    let mut forecast =
        json!({"customer":"sample","request":{"model":"chat"},"inputTokens":8,"outputTokens":2});
    let mut request = client
        .post(format!("{url}/v1/chat/completions"))
        .bearer_auth(buyer)
        .json(&json!({"model":"chat","messages":[{"role":"user","content":"OK"}]}));
    if region != "any" {
        forecast["region"] = json!(region);
        request = request.header("x-remora-region", region);
    }
    let simulation: Value = client
        .post(format!("{url}/admin/simulate"))
        .bearer_auth(&operator)
        .json(&forecast)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let response = request.send().await?;
    let http = response.status().as_u16();
    let answer: Value = response.json().await?;
    let ledger: Value = client
        .get(format!("{url}/admin/ledger"))
        .bearer_auth(operator)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    workers.shutdown().await;
    let rows = ledger["recent"].as_array().context("ledger")?;
    let total = &ledger["customers"][0];
    let plan = &simulation["plan"];
    let attempts = rows.len();
    let charged = if attempts == 0 {
        ensure!(ledger["customers"] == json!([]) && simulation["denied"].is_string());
        0
    } else {
        ensure!(total["requests"] == 1 && total["pending"] == 0);
        total["charged"].as_u64().context("charges")?
    };
    ensure!(charged == u64::from(http == 200));
    for (i, row) in rows.iter().enumerate() {
        ensure!(row["route"] == plan["candidates"][i]["id"]);
    }
    let (tone, title, ko) = match (http, attempts) {
        (200, 2) => ("ok", "Failover succeeded", "장애 전환 성공"),
        (200, 1) => ("ok", "Request served", "요청 성공"),
        (503, 1) => ("bad", "No permitted fallback", "허용된 대체 경로 없음"),
        (403, 0) => ("warn", "Blocked before dispatch", "호출 전 차단"),
        _ => anyhow::bail!("unexpected routing outcome"),
    };
    let mut routes = String::new();
    for (id, wire, location, input, output) in providers {
        let attempt = rows.iter().find(|r| r["route"] == id);
        let excluded = plan["excluded"]
            .as_array()
            .context("exclusions")?
            .iter()
            .find(|r| r["id"] == id);
        let (color, label, kr) = match (
            attempt.map(|r| &r["http"]).and_then(Value::as_u64),
            excluded.map(|r| &r["reason"]).and_then(Value::as_str),
        ) {
            (Some(200), None) => {
                ensure!(answer["model"] == wire);
                ("ok", "200 · Served", "200 · 응답")
            }
            (Some(503), None) => ("bad", "503 · Unavailable", "503 · 장애"),
            (None, Some("region_not_allowed")) => ("muted", "Region excluded", "지역 제한"),
            (None, Some("margin_too_low")) => ("muted", "Margin too low", "마진 미달"),
            (None, None) if http == 200 => ("muted", "Standby", "대기"),
            _ => anyhow::bail!("unexpected route"),
        };
        routes.push_str(&format!(r#"<div class="route {color}"><b>{location}</b><div><strong>{id}</strong><small>${input} / ${output}</small></div><em><span>{label}</span><span lang="ko">{kr}</span></em></div>"#));
    }
    let revenue = total["revenueNanoUsd"].as_u64().unwrap_or(0) / 1000;
    let reported = total["reportedCostNanoUsd"].as_u64().unwrap_or(0) / 1000;
    let profit = total["profitNanoUsd"]
        .as_i64()
        .map(|v| format!("{} µUSD", v / 1000))
        .unwrap_or_else(|| "—".into());
    let (note, note_ko) = if total["unknownCosts"].as_u64().unwrap_or(0) > 0 {
        (
            "The failed provider returned no usage. Its cost and total profit are unknown.",
            "장애가 난 공급처에서 사용량을 보내지 않아 전체 원가와 이익은 미확정입니다.",
        )
    } else if attempts == 0 {
        (
            "Neither provider qualifies. No request left the gateway.",
            "두 공급처 모두 조건을 충족하지 않아 요청을 보내지 않았습니다.",
        )
    } else {
        (
            "The lowest-cost eligible route served 8 input and 2 output tokens.",
            "조건을 충족하는 최저가 경로에서 입력 8개와 출력 2개 토큰을 처리했습니다.",
        )
    };
    let state = if down { "down" } else { "up" };
    Ok(format!(
        r#"<article class="{region} m{margin} {state}">
<div class="outcome {tone}"><h2><span>{title}</span><span lang="ko">{ko}</span></h2><em>HTTP {http}</em></div>
<div class="paths"><div class="alias"><small>POST /v1/chat/completions</small><strong>chat</strong></div><div class="routes">{routes}</div></div>
<div class="ledger">
<div><small><span>Attempts</span><span lang="ko">공급처 시도</span></small>{attempts}</div>
<div><small><span>Charges</span><span lang="ko">과금 건수</span></small>{charged}</div>
<div><small><span>Revenue</span><span lang="ko">매출</span></small>{revenue} µUSD</div>
<div><small><span>Reported cost</span><span lang="ko">보고 원가</span></small>{reported} µUSD</div>
<div><small><span>Gross profit</span><span lang="ko">매출총이익</span></small>{profit}</div>
</div>
<p><span>{note}</span><span lang="ko">{note_ko}</span></p></article>"#
    ))
}
