//! Self-contained loopback benchmark. No operator configuration or real credentials.
mod isolated;
use crate::{bind, client, config::Config};
use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use futures_util::{StreamExt, future::BoxFuture, stream};
pub use isolated::{run as run_isolated, worker};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{net::TcpListener, task::JoinSet, time::Instant};
use uuid::Uuid;

#[derive(Clone, Copy, Serialize, serde::Deserialize)]
pub struct Options {
    pub requests: usize,
    pub rps: usize,
    pub concurrency: usize,
}
impl Options {
    pub fn parse(args: &[String]) -> Result<Self> {
        let mut o = Self {
            requests: 1000,
            rps: 1000,
            concurrency: 32,
        };
        for pair in args.chunks(2) {
            ensure!(pair.len() == 2, "benchmark options");
            let v = pair[1].parse()?;
            match pair[0].as_str() {
                "--requests" => o.requests = v,
                "--rps" => o.rps = v,
                "--concurrency" => o.concurrency = v,
                _ => anyhow::bail!("benchmark options"),
            }
        }
        Ok(o)
    }
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Sample {
    pub succeeded: usize,
    pub successful_rps: f64,
    pub p95_start_lag_us: Option<u64>,
    pub p95_scheduled_us: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cpu_ticks: Option<isolated::CpuTicks>,
    pub p50_us: Option<u64>,
    pub p95_us: Option<u64>,
    pub p99_us: Option<u64>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub at: u64,
    pub profile: &'static str,
    pub storage: &'static str,
    pub writer: Value,
    pub sample_writer: Value,
    pub options: Options,
    pub direct: Sample,
    pub routed: Sample,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operator: Option<Sample>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_order: Option<[&'static str; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operator_p95_delta_us: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operator_matched_load: Option<bool>,
    pub p95_delta_us: Option<i64>,
    pub matched_load: bool,
    pub savings_pct: Option<f64>,
    pub margin_pct: Option<f64>,
    pub failover_ok: bool,
    pub region_blocked: bool,
    pub duplicate_blocked: bool,
}

impl Report {
    pub fn checks_passed(&self) -> bool {
        self.direct.succeeded == self.options.requests
            && self.routed.succeeded == self.options.requests
            && self
                .operator
                .as_ref()
                .is_none_or(|s| s.succeeded == self.options.requests)
            && self.duplicate_blocked
            && self.failover_ok
            && self.region_blocked
    }

    fn meets_target(&self) -> bool {
        self.profile == "release"
            && self.checks_passed()
            && self.matched_load
            && self.direct.successful_rps >= 10_000.
            && self.operator.as_ref().is_none_or(|s| {
                s.successful_rps >= 10_000.
                    && self.operator_matched_load == Some(true)
                    && self.operator_p95_delta_us.is_some_and(|us| us <= 1_000)
            })
            && self.routed.successful_rps >= 10_000.
            && self.p95_delta_us.is_some_and(|us| us <= 1_000)
    }
}

// The extra 1% offered load allows for completion of the last in-flight requests.
pub async fn verify() -> Result<(bool, Vec<Report>)> {
    verify_mode(false).await
}
pub async fn verify_mode(isolated: bool) -> Result<(bool, Vec<Report>)> {
    let mut runs = Vec::with_capacity(3);
    for i in 0..3 {
        let o = Options {
            requests: 30_300,
            rps: 10_100,
            concurrency: 32,
        };
        runs.push(if isolated {
            run_isolated(o, i == 1).await?
        } else {
            run(o).await?
        });
    }
    Ok((runs.iter().all(Report::meets_target), runs))
}

fn percentile(sorted: &[u64], p: usize) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    Some(sorted[(sorted.len() * p).div_ceil(100) - 1])
}

struct Endpoint {
    client: reqwest::Client,
    url: String,
    key: String,
}

impl Endpoint {
    fn request(&self, model: &str) -> reqwest::RequestBuilder {
        self.client
            .post(&self.url)
            .bearer_auth(&self.key)
            .timeout(Duration::from_secs(5))
            .json(&json!({"model":model,"messages":[{"role":"user","content":"ping"}]}))
    }
    async fn call(&self) -> Result<()> {
        let data = self
            .request("chat")
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        ensure!(
            data["choices"][0]["message"]["content"] == "OK"
                && data["usage"]["prompt_tokens"] == 8
                && data["usage"]["completion_tokens"] == 2,
            "mock response"
        );
        Ok(())
    }
    async fn sample(&self, o: Options, pids: Option<[u32; 3]>) -> Sample {
        let before = pids.and_then(isolated::cpu);
        let start = Instant::now();
        let samples = stream::iter(0..o.requests)
            .map(|i| async move {
                let due = start + Duration::from_secs_f64(i as f64 / o.rps as f64);
                if Instant::now() < due {
                    tokio::time::sleep_until(due).await;
                }
                let sent = Instant::now();
                let lag = sent.saturating_duration_since(due).as_micros() as u64;
                let latency = self
                    .call()
                    .await
                    .ok()
                    .map(|_| sent.elapsed().as_micros() as u64);
                (lag, latency)
            })
            .buffer_unordered(o.concurrency)
            .collect::<Vec<_>>()
            .await;
        let elapsed = start
            .elapsed()
            .as_secs_f64()
            .max(o.requests as f64 / o.rps as f64);
        let cpu_ticks = before
            .zip(pids.and_then(isolated::cpu))
            .map(|(a, b)| b.since(a));
        let mut scheduled: Vec<_> = samples
            .iter()
            .filter_map(|(lag, t)| t.map(|us| lag + us))
            .collect();
        scheduled.sort_unstable();
        let mut lag: Vec<_> = samples.iter().map(|&(lag, _)| lag).collect();
        let mut times: Vec<_> = samples.into_iter().filter_map(|(_, time)| time).collect();
        lag.sort_unstable();
        times.sort_unstable();
        Sample {
            cpu_ticks,
            p95_scheduled_us: percentile(&scheduled, 95),
            succeeded: times.len(),
            successful_rps: times.len() as f64 / elapsed,
            p95_start_lag_us: percentile(&lag, 95),
            p50_us: percentile(&times, 50),
            p95_us: percentile(&times, 95),
            p99_us: percentile(&times, 99),
        }
    }
}

impl Options {
    fn validate(self) -> Result<()> {
        ensure!(
            (1..=100_000).contains(&self.requests)
                && (1..=20_000).contains(&self.rps)
                && (1..=256).contains(&self.concurrency)
                && self.requests <= self.rps * 120,
            "benchmark bounds"
        );

        Ok(())
    }
}
#[derive(Clone, Serialize, serde::Deserialize)]
struct Keys {
    provider: String,
    customer: String,
    admin: String,
}
impl Keys {
    fn new() -> Self {
        let key = || Uuid::new_v4().to_string();
        Self {
            provider: key(),
            customer: key(),
            admin: key(),
        }
    }
}

async fn mock(key: &str) -> Result<(TcpListener, Router)> {
    let socket = TcpListener::bind(("127.0.0.1", 0)).await?;
    let auth = format!("Bearer {key}");
    let mock=Router::new().route("/v1/chat/completions",post(move|headers:HeaderMap,Json(body):Json<Value>|{
            let ok=headers.get("authorization").is_some_and(|h|h.as_bytes()==auth.as_bytes());
            async move{
                if !ok{return Err(StatusCode::UNAUTHORIZED)}
                if body["model"]=="down"{return Err(StatusCode::SERVICE_UNAVAILABLE)}
                if body["model"]!="chat"{return Err(StatusCode::NOT_FOUND)}
                Ok(Json(json!({"model":"chat","choices":[{"message":{"role":"assistant","content":"OK"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":8,"completion_tokens":2}})))
            }
        }));

    Ok((socket, mock))
}

async fn gateway(
    o: Options,
    keys: &Keys,
    port: u16,
    dir: Option<&tempfile::TempDir>,
) -> Result<(TcpListener, Router)> {
    let base = format!("http://127.0.0.1:{port}/v1");
    let models:Vec<_>=[("base",2),("value",1),("down",1)].into_iter().map(|(id,price)|
            json!({"id":id,"region":"kr","upstreamModel":if id=="down"{"down"}else{"chat"},
                "baseUrl":base,"inputMicroUsd":price,"outputMicroUsd":price+1,"parallel":o.concurrency})
        ).collect();
    let mut config: Config = serde_json::from_value(json!({"tokenFile":"","models":models,
    "aliases":{"chat":["base","value"],"fallback":["down","value"]},
    "rules":{"bench":{"requestLimit":o.requests+100,"models":{
        "chat":{"strategy":"cost","inputNanoUsd":3000,"outputNanoUsd":4500,"minMarginBps":1500},
        "fallback":{"strategy":"priority","inputNanoUsd":3000,"outputNanoUsd":4500,"minMarginBps":1500}
    }}}}))?;

    config.token = keys.admin.clone();
    config
        .customer_tokens
        .insert("bench".into(), keys.customer.clone());
    for m in &mut config.models {
        m.key = keys.provider.clone();
    }
    config.state_file = dir.map(|dir| dir.path().join("bench.sqlite"));
    config.validate(false)?;
    bind(config, None, Arc::new(|_| {})).await
}

// Boxing keeps the embedded gateway's handler independent of the benchmark future's size.
pub fn run(o: Options) -> BoxFuture<'static, Result<Report>> {
    run_with_storage(o, false)
}
pub fn run_with_storage(o: Options, wal: bool) -> BoxFuture<'static, Result<Report>> {
    Box::pin(async move {
        o.validate()?;
        let keys = Keys::new();
        let mut tasks = JoinSet::new();
        let (socket, mock) = mock(&keys.provider).await?;
        let port = socket.local_addr()?.port();
        tasks.spawn(axum::serve(socket, mock).into_future());
        let dir = wal.then(tempfile::tempdir).transpose()?;
        let (listener, router) = gateway(o, &keys, port, dir.as_ref()).await?;
        let router_port = listener.local_addr()?.port();
        tasks.spawn(axum::serve(listener, router).into_future());
        let result = measure(o, keys, port, router_port, wal, None, false).await;
        tasks.shutdown().await;
        result
    })
}

async fn measure(
    o: Options,
    keys: Keys,
    port: u16,
    router_port: u16,
    wal: bool,
    pids: Option<[u32; 3]>,
    reverse: bool,
) -> Result<Report> {
    let base = format!("http://127.0.0.1:{port}/v1");
    let gateway = format!("http://127.0.0.1:{router_port}");
    let direct = Endpoint {
        client: client()?,
        url: format!("{base}/chat/completions"),
        key: keys.provider,
    };
    let routed = Endpoint {
        client: client()?,
        url: format!("{gateway}/v1/chat/completions"),
        key: keys.customer,
    };
    let operator = Endpoint {
        client: client()?,
        url: routed.url.clone(),
        key: keys.admin,
    };
    for _ in 0..12 {
        direct.call().await?;
        operator
            .request("value")
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?;
    }
    let (native, proxy, control, sample_order) = if pids.is_none() {
        (
            direct.sample(o, pids).await,
            routed.sample(o, pids).await,
            None,
            None,
        )
    } else if reverse {
        let proxy = routed.sample(o, pids).await;
        let control = operator.sample(o, pids).await;
        (
            direct.sample(o, pids).await,
            proxy,
            Some(control),
            Some(["routed", "operator", "direct"]),
        )
    } else {
        let native = direct.sample(o, pids).await;
        let control = operator.sample(o, pids).await;
        (
            native,
            routed.sample(o, pids).await,
            Some(control),
            Some(["direct", "operator", "routed"]),
        )
    };
    let matched = |path: &Sample| {
        [&native, path]
            .iter()
            .all(|s| s.succeeded == o.requests && s.successful_rps >= o.rps as f64 * 0.95)
    };
    let delta = |path: &Sample| {
        path.p95_us
            .zip(native.p95_us)
            .map(|(a, b)| a as i64 - b as i64)
    };
    let matched_load = matched(&proxy);
    let p95_delta_us = delta(&proxy);
    let operator_matched_load = control.as_ref().map(matched);
    let operator_p95_delta_us = control.as_ref().and_then(delta);
    let get = |path: &str| {
        operator
            .client
            .get(format!("{gateway}/admin/{path}"))
            .bearer_auth(&operator.key)
    };
    let kpi = get("kpi")
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let id = Uuid::new_v4().to_string();
    let failover = routed
        .request("fallback")
        .header("idempotency-key", &id)
        .send()
        .await?
        .status()
        == 200;
    let duplicate = routed
        .request("fallback")
        .header("idempotency-key", &id)
        .send()
        .await?
        .status()
        == 409;
    let blocked = routed
        .request("chat")
        .header("x-remora-region", "jp")
        .send()
        .await?
        .status()
        == 403;
    let ledger = get("ledger")
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let rows = &ledger["recent"];
    let failover_ok = failover
        && rows[0]["http"] == 503
        && rows[1]["http"] == 200
        && rows[0]["request"] == id
        && rows[1]["request"] == id;
    let duplicate_blocked = duplicate && ledger["customers"][0]["charged"] == proxy.succeeded + 1;

    Ok(Report {
        storage: if wal { "wal-full" } else { "memory" },
        writer: ledger["writer"].clone(),
        sample_writer: kpi["writer"].clone(),
        at: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        profile: if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        options: o,
        sample_order,
        operator: control,
        operator_matched_load,
        operator_p95_delta_us,
        direct: native,
        routed: proxy,
        p95_delta_us,
        matched_load,
        failover_ok,
        duplicate_blocked,
        region_blocked: blocked,
        savings_pct: kpi["observed"]["savingsPct"].as_f64(),
        margin_pct: kpi["observed"]["marginPct"].as_f64(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn verification_requires_both_paths_and_all_checks() {
        let mut r = run(Options {
            requests: 1,
            rps: 1000,
            concurrency: 1,
        })
        .await
        .unwrap();
        r.profile = "release";
        r.matched_load = true;
        r.direct.successful_rps = 10_000.;
        r.routed.successful_rps = 10_000.;
        r.p95_delta_us = Some(1_000);
        assert!(r.meets_target());
        r.direct.successful_rps = 9_999.;
        assert!(!r.meets_target());
        r.direct.successful_rps = 10_000.;
        r.routed.successful_rps = 9_999.;
        assert!(!r.meets_target());
        r.routed.successful_rps = 10_000.;
        r.p95_delta_us = Some(1_001);
        assert!(!r.meets_target());
        r.p95_delta_us = None;
        assert!(!r.meets_target());
        r.p95_delta_us = Some(500);
        r.duplicate_blocked = false;
        assert!(!r.meets_target());
        r.duplicate_blocked = true;
        let mut other = run(r.options).await.unwrap().direct;
        other.successful_rps = 10_000.;
        r.operator = Some(other);
        r.operator_matched_load = Some(true);
        r.operator_p95_delta_us = Some(1001);
        assert!(!r.meets_target());
        r.operator_p95_delta_us = Some(1000);
        assert!(r.meets_target());
        r.operator.as_mut().unwrap().successful_rps = 9999.;
        assert!(!r.meets_target());
    }

    #[test]
    fn nearest_rank() {
        assert_eq!(percentile(&[], 95), None);
        assert_eq!(percentile(&(1..=20).collect::<Vec<_>>(), 95), Some(19));
    }
}
