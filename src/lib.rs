pub mod adaptive;
mod admin;
mod anthropic;
pub mod bench;
pub mod config;
mod console;
mod guard;
mod meter;
mod platform;
mod policy;
mod proxy;
mod quality;
pub mod rules;
mod runtime;
mod slots;
mod store;

use anyhow::Result;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    response::{IntoResponse, Response},
};
use config::{Config, Model};
use futures_util::future::join_all;
use reqwest::Client;
use serde_json::{Value, json};
use slots::Pool;
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use uuid::Uuid;

pub type Sink = Arc<dyn Fn(Value) + Send + Sync>;
pub type Engines = HashMap<String, Arc<AtomicBool>>;

#[derive(Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Counters {
    received: u64,
    adaptive_simple: u64,
    adaptive_quality: u64,
    semantic_reviews: u64,
    semantic_local: u64,
    semantic_reused: u64,
    semantic_disagreements: u64,
    semantic_unresolved: u64,
    quality_checked: u64,
    quality_rejected: u64,
    quality_retries: u64,
    quality_recovered: u64,
    quality_retry_ms: u64,
    completed: u64,
    failed: u64,
    rejected: u64,
    cancelled: u64,
    timed_out: u64,
    wait_ms: u64,
    fallback_attempts: u64,
    attempt_ms: u64,
    first_token_ms: u64,
    first_token_samples: u64,
    input_tokens: u64,
    output_tokens: u64,
    usage_reported: u64,
    usage_missing: u64,
    priced_requests: u64,
    estimated_micro_usd: Option<f64>,
}

struct Route {
    index: usize,
    console: Arc<console::Console>,
    model: Model,
    upstream: reqwest::RequestBuilder,
    pool: Arc<Pool>,
    probe: runtime::Probe,
    running: Option<Arc<AtomicBool>>,
    counters: Mutex<Counters>,
    health: Mutex<rules::Health>,
}
impl Route {
    fn running(&self) -> bool {
        self.running
            .as_ref()
            .is_none_or(|v| v.load(Ordering::Acquire))
    }
    async fn status(&self, client: &Client) -> Value {
        let m = &self.model;
        let mut data = self.probe.inspect(client, m).await;
        let cooldown = self.health.lock().unwrap().retry_after();
        data["retryAfterSeconds"] = json!(cooldown);
        data["ready"] = json!(
            cooldown.is_none() && data["ready"] == true && self.running() && self.pool.available()
        );
        let mut fields = vec![
            self.pool.metrics(m),
            json!({"id":m.id,"engine":m.engine(),"provider":m.provider_id(),"region":m.region,"tools":m.supports_tools(),
            "dataScope": if m.local() {"local"} else {"external"}, "contextWindow":m.context_window,
            "streaming":m.streaming.unwrap_or(true),"warmOnly":m.warm_only.unwrap_or(false)}),
            json!(*self.counters.lock().unwrap()),
        ];
        for item in &mut fields {
            data.as_object_mut()
                .unwrap()
                .append(item.as_object_mut().unwrap());
        }
        data
    }
}
pub(crate) struct Catalog {
    pub(crate) routes: Vec<Arc<Route>>,
    pub(crate) route_by_id: HashMap<String, usize>,
    pub(crate) aliases: BTreeMap<String, Vec<usize>>,
}

struct App {
    reviews: quality::Reviews,
    guard: guard::Guard,
    console: Arc<console::Console>,
    catalog: RwLock<Arc<Catalog>>,
    catalog_lock: Mutex<()>,
    config_path: Option<PathBuf>,
    auth: String,
    metrics_auth: Option<String>,
    customers: BTreeMap<String, String>,
    store: Arc<store::Store>,
    benchmark: tokio::sync::Mutex<Option<bench::Report>>,
    serving: bool,
    local_only: bool,
    allowed_regions: Option<Vec<String>>,
    allowed_hosts: Vec<String>,
    billing_webhook_secret: Option<String>,
    client: Client,
    sink: Sink,
}

impl App {
    pub(crate) fn catalog(&self) -> Arc<Catalog> {
        self.catalog.read().unwrap().clone()
    }
    fn make_route(
        client: &Client,
        console: &Arc<console::Console>,
        index: usize,
        model: Model,
        pool: Arc<Pool>,
        running: Option<Arc<AtomicBool>>,
    ) -> Arc<Route> {
        let endpoint = if model.is_anthropic_api() {
            format!("{}/messages", model.base_url)
        } else {
            format!("{}/chat/completions", model.base_url)
        };
        // Only route constants belong in the template. Never reuse request bodies or traces.
        let upstream = runtime::authorize(
            client
                .post(endpoint)
                .timeout(std::time::Duration::from_millis(model.timeout_ms)),
            &model,
        );
        Arc::new(Route {
            upstream,
            index,
            console: console.clone(),
            model,
            pool,
            running,
            probe: Default::default(),
            counters: Default::default(),
            health: Default::default(),
        })
    }
    pub(crate) fn upsert_catalog(
        &self,
        models: Vec<Model>,
        aliases: BTreeMap<String, Vec<String>>,
    ) -> Result<()> {
        let mut cur = self.catalog.write().unwrap();
        let mut routes = cur.routes.clone();
        let mut route_by_id = cur.route_by_id.clone();
        for model in models {
            if let Some(&idx) = route_by_id.get(&model.id) {
                let pool = Pool::new(model.parallel);
                let running = routes[idx].running.clone();
                routes[idx] =
                    Self::make_route(&self.client, &self.console, idx, model, pool, running);
            } else {
                let idx = routes.len();
                let id = model.id.clone();
                let pool = Pool::new(model.parallel);
                routes.push(Self::make_route(
                    &self.client,
                    &self.console,
                    idx,
                    model,
                    pool,
                    None,
                ));
                route_by_id.insert(id, idx);
            }
        }
        let mut next_aliases = cur.aliases.clone();
        for (alias, ids) in aliases {
            let indexes = ids
                .iter()
                .map(|id| route_by_id.get(id).copied())
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| anyhow::anyhow!("unknown alias target"))?;
            next_aliases.insert(alias, indexes);
        }
        *cur = Arc::new(Catalog {
            routes,
            route_by_id,
            aliases: next_aliases,
        });
        Ok(())
    }
    pub(crate) fn reload_from_disk(&self) -> rules::Check<Value> {
        let Some(path) = self.config_path.as_deref() else {
            return Err((400, "no_config_path"));
        };
        let _guard = self.catalog_lock.lock().unwrap();
        let fresh = Config::read(path, self.serving).map_err(|_| (400, "invalid_config"))?;
        let count = fresh.models.len();
        self.upsert_catalog(fresh.models, fresh.aliases)
            .map_err(|_| (400, "invalid_config"))?;
        Ok(json!({"reloaded": true, "models": count}))
    }
    fn region_allowed(&self, model: &Model, requested: Option<&str>) -> bool {
        let configured = self
            .allowed_regions
            .as_ref()
            .is_none_or(|regions| model.region.as_ref().is_some_and(|r| regions.contains(r)));
        configured && requested.is_none_or(|r| model.region.as_deref() == Some(r))
    }
}

pub fn client() -> Result<Client> {
    Ok(Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()?)
}

pub async fn bind(
    config: Config,
    engines: Option<Engines>,
    sink: Sink,
) -> Result<(TcpListener, Router)> {
    let bind_ip = config.bind_address.as_deref().unwrap_or("127.0.0.1");
    let listener = TcpListener::bind((bind_ip, config.port)).await?;
    let app = Arc::new(build(config, engines, sink, listener.local_addr()?.port())?);
    platform::resume_pending_batches(&app);
    Ok((listener, Router::new().fallback(handle).with_state(app)))
}

fn build(config: Config, engines: Option<Engines>, sink: Sink, port: u16) -> Result<App> {
    let console = Arc::new(console::Console::new(port));
    let pools: HashMap<_, _> = config
        .allocations
        .unwrap_or_default()
        .into_iter()
        .map(|(id, n)| (id, Pool::new(n)))
        .collect();
    let client = client()?;
    let mut routes = vec![];
    for model in config.models {
        let pool = match &model.allocation {
            Some(id) => pools
                .get(id)
                .ok_or_else(|| anyhow::anyhow!("allocation"))?
                .clone(),
            None => Pool::new(model.parallel),
        };
        let running = engines.as_ref().and_then(|e| e.get(&model.id)).cloned();
        routes.push(App::make_route(
            &client,
            &console,
            routes.len(),
            model,
            pool,
            running,
        ));
    }
    // Only catalog membership is static at startup; console onboarding updates it under RwLock.
    let route_by_id: HashMap<_, _> = routes
        .iter()
        .map(|r| (r.model.id.clone(), r.index))
        .collect();
    let mut aliases = BTreeMap::new();
    for (alias, ids) in config.aliases {
        let indexes = ids
            .iter()
            .map(|id| route_by_id.get(id).copied())
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| anyhow::anyhow!("unknown alias target"))?;
        aliases.insert(alias, indexes);
    }
    let catalog = Arc::new(Catalog {
        routes,
        route_by_id,
        aliases,
    });
    let guard = guard::Guard::new(guard::GuardPolicy {
        rpm_limit: config.rpm_limit,
        tpm_limit: config.tpm_limit,
        block_prompt_secrets: config.block_prompt_secrets,
        blocked_patterns: config.blocked_patterns,
        cloud_forbidden_patterns: config.cloud_forbidden_patterns,
    });
    let app = App {
        reviews: Default::default(),
        guard,
        benchmark: Default::default(),
        console,
        catalog: RwLock::new(catalog),
        catalog_lock: Mutex::default(),
        config_path: config.config_path,
        store: Arc::new(store::Store::open(
            config.state_file.as_deref(),
            config.rules,
            config.mock_prepaid,
        )?),
        customers: config
            .customer_tokens
            .into_iter()
            .map(|(id, key)| (id, format!("Bearer {key}")))
            .collect(),
        auth: format!("Bearer {}", config.token),
        metrics_auth: config.metrics_token.map(|key| format!("Bearer {key}")),
        serving: engines.is_some(),
        local_only: config.local_only,
        allowed_regions: config.allowed_regions,
        allowed_hosts: config.allowed_hosts,
        billing_webhook_secret: config.billing_webhook_secret,
        client,
        sink,
    };
    app.store.initialize(&app)?;
    Ok(app)
}

pub use admin::plan_offline;

pub async fn shutdown() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM");
        tokio::select! {_=term.recv()=>{},_=tokio::signal::ctrl_c()=>{}}
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

pub async fn serve(config: Config, engines: Option<Engines>) -> Result<()> {
    let name = if engines.is_some() {
        "Remora Serving"
    } else {
        "Remora"
    };
    let (listener, app) = bind(config, engines, Arc::new(|v| println!("{v}"))).await?;
    println!("{name} http://{}", listener.local_addr()?);
    tokio::select! {res=axum::serve(listener,app).into_future()=>res?,_=shutdown()=>{}}
    Ok(())
}

pub async fn serve_quickstart(config: Config) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", config.port)).await?;
    let addr = listener.local_addr()?;
    let app = Arc::new(build(
        config,
        None,
        Arc::new(|v| println!("{v}")),
        addr.port(),
    )?);
    let (ticket, expires) = app.console.issue_ticket();
    let router = Router::new().fallback(handle).with_state(app);
    println!("Remora http://{addr}");
    println!("  Setup / Console (1-time link, {expires}s): http://{addr}/console/t/{ticket}");
    println!();
    println!("  Claude Code:");
    println!("    export ANTHROPIC_BASE_URL=\"http://{addr}\"");
    println!("    export ANTHROPIC_API_KEY=\"$(cat ~/.config/remora/manta.key)\"");
    println!();
    println!("  OpenCode / Aider / Cline / OpenAI SDK:");
    println!("    export OPENAI_BASE_URL=\"http://{addr}/v1\"");
    println!("    export OPENAI_API_KEY=\"$(cat ~/.config/remora/manta.key)\"");
    println!();
    tokio::select! {res=axum::serve(listener,router).into_future()=>res?,_=shutdown()=>{}}
    Ok(())
}

fn response(status: u16, body: Body, kind: &str, trace: Option<Uuid>) -> Response {
    let mut builder = Response::builder()
        .status(status)
        .header("content-type", kind)
        .header("cache-control", "no-store");
    if let Some(id) = trace {
        builder = builder.header("x-trace-id", id.to_string());
    }
    builder.body(body).unwrap()
}

fn error(status: u16, code: &str, trace: Option<Uuid>, retry: bool) -> Response {
    let body = json!({"error":{"type":"serving_error","code":code,"message":code}});
    let mut res = response(
        status,
        Body::from(body.to_string()),
        "application/json",
        trace,
    );
    if retry && code == "context_length_exceeded" {
        res.headers_mut()
            .insert("x-remora-fallback", "context".parse().unwrap());
    } else if !retry {
        res.headers_mut()
            .insert("x-remora-fallback", "stop".parse().unwrap());
    }
    if status == 429 {
        res.headers_mut()
            .insert("retry-after", "1".parse().unwrap());
    }
    res
}

async fn handle(State(app): State<Arc<App>>, req: Request) -> Response {
    let headers = req.headers();
    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let parsed_host = host
        .parse::<axum::http::uri::Authority>()
        .ok()
        .map(|a| a.host().to_ascii_lowercase());
    let host_ok = parsed_host.as_deref().is_some_and(|h| {
        matches!(h, "127.0.0.1" | "localhost") || app.allowed_hosts.iter().any(|a| a == h)
    });
    let origin_ok = headers.get("origin").is_none_or(|origin| {
        origin.as_bytes() == format!("http://{host}").as_bytes()
            || origin.as_bytes() == format!("https://{host}").as_bytes()
    });
    if !host_ok || !origin_ok {
        return error(403, "forbidden", None, false);
    }
    let path = req.uri().path();
    let get = req.method() == "GET";
    if path == "/" || path == "/console" || path.starts_with("/console/") {
        return console::handle(&app, req).await;
    }
    if get && path == "/healthz" {
        let service = if app.serving { "manta-serve" } else { "remora" };
        return Json(json!({"status":"ok", "service":service})).into_response();
    }
    if path == "/v1/billing/webhook" {
        return platform::handle_billing_webhook(&app, req).await;
    }
    let auth_header_count = headers.get_all("authorization").iter().count();
    let x_api_key_count = headers.get_all("x-api-key").iter().count();
    let x_api_bearer = if auth_header_count == 0 && x_api_key_count == 1 && path == "/v1/messages" {
        headers
            .get("x-api-key")
            .and_then(|v| v.to_str().ok())
            .map(|k| format!("Bearer {k}"))
    } else {
        None
    };
    let auth: &[u8] = if let Some(ref b) = x_api_bearer {
        b.as_bytes()
    } else {
        headers
            .get("authorization")
            .map(|v| v.as_bytes())
            .unwrap_or_default()
    };
    let admin = bool::from(auth.ct_eq(app.auth.as_bytes()));
    let static_customer = app
        .customers
        .iter()
        .find(|(_, key)| bool::from(auth.ct_eq(key.as_bytes())))
        .map(|(name, _)| name.as_str());
    let dynamic_key = if !admin && static_customer.is_none() {
        app.store.authenticate_api_key(auth)
    } else {
        None
    };
    let customer: Option<&str> =
        static_customer.or_else(|| dynamic_key.as_ref().map(|k| k.customer.as_str()));
    let monitor = app
        .metrics_auth
        .as_ref()
        .is_some_and(|key| bool::from(auth.ct_eq(key.as_bytes())));
    let valid_auth_count = auth_header_count == 1 || x_api_bearer.is_some();
    if (!admin && !monitor && customer.is_none()) || !valid_auth_count {
        return if path == "/v1/messages" {
            anthropic::error_response(401, "unauthorized", None)
        } else {
            error(401, "unauthorized", None, false)
        };
    }
    if monitor && !(get && path == "/metrics") {
        return error(403, "metrics_only", None, false);
    }
    if path.starts_with("/admin/") {
        if !admin || (app.serving && path != "/admin/reload") {
            return error(403, "operator_only", None, false);
        }
        return admin::handle(&app, req).await;
    }
    if path == "/v1/wallet" || path == "/v1/wallet/orders" {
        let Some(customer) = customer else {
            return error(403, "customer_only", None, false);
        };
        return admin::customer_wallet(&app, customer, req).await;
    }
    if get && path == "/v1/usage" {
        let Some(customer) = customer else {
            return error(403, "customer_only", None, false);
        };
        #[derive(serde::Deserialize, Default)]
        struct UsageQuery {
            hours: Option<u64>,
        }
        let q: UsageQuery =
            serde_urlencoded::from_str(req.uri().query().unwrap_or("")).unwrap_or_default();
        return match app.store.customer_usage(customer, q.hours.unwrap_or(24)) {
            Ok(data) => response(200, Body::from(data.to_string()), "application/json", None),
            Err((s, c)) => error(s, c, None, false),
        };
    }
    if customer.is_some() && path == "/metrics" {
        return error(403, "operator_only", None, false);
    }
    let snapshot = app.store.snapshot();
    let account = customer.and_then(|id| snapshot.rules.get(id));
    if customer.is_some() && account.is_none() {
        return error(403, "customer_disabled", None, false);
    }
    let Ok(local_only) = policy::local_only(headers, app.local_only) else {
        return error(400, "invalid_local_policy", None, false);
    };
    let Ok(region) = policy::region(headers) else {
        return error(400, "invalid_region", None, false);
    };
    let catalog = app.catalog();
    let visible = |r: &Route| {
        (!local_only || r.model.local()) && app.region_allowed(&r.model, region.as_deref())
    };
    let visible_routes = || catalog.routes.iter().filter(|r| visible(r));
    if get && path == "/v1/models" {
        if let Some(account) = account {
            let data = app.customer_models(account, region.as_deref(), local_only);
            return response(
                200,
                Body::from(json!({"object":"list","data":data}).to_string()),
                "application/json",
                None,
            );
        }
        let owner = if app.serving { "manta-serve" } else { "remora" };
        let data: Vec<_> = catalog
            .aliases
            .iter()
            .filter(|(_, ids)| ids.iter().any(|&i| visible(&catalog.routes[i])))
            .map(|(alias, _)| alias)
            .chain(visible_routes().map(|r| &r.model.id))
            .map(|id| json!({"id":id,"object":"model","owned_by":owner}))
            .collect();
        return Json(json!({"object":"list","data":data})).into_response();
    }
    if get && path == "/metrics" {
        let mut models = join_all(visible_routes().map(|route| route.status(&app.client))).await;
        if monitor {
            // Reef needs readiness and capacity counters only.
            for model in &mut models {
                model.as_object_mut().unwrap().retain(|name, _| {
                    matches!(
                        name.as_str(),
                        "id" | "ready"
                            | "active"
                            | "parallel"
                            | "waiting"
                            | "queue"
                            | "completed"
                            | "failed"
                            | "timedOut"
                            | "cancelled"
                            | "rejected"
                            | "adaptiveSimple"
                            | "adaptiveQuality"
                            | "semanticReviews"
                            | "semanticLocal"
                            | "semanticReused"
                            | "semanticDisagreements"
                            | "semanticUnresolved"
                            | "qualityChecked"
                            | "qualityRejected"
                            | "qualityRetries"
                            | "qualityRecovered"
                            | "qualityRetryMs"
                    )
                });
            }
        }
        return response(
            200,
            Body::from(json!({"models":models}).to_string()),
            "application/json",
            None,
        );
    }
    let guard_subject = dynamic_key
        .as_ref()
        .map(|k| format!("key:{}:{}", k.org, k.id))
        .unwrap_or_else(|| customer.unwrap_or("__operator__").to_owned());
    let key_rpm = dynamic_key.as_ref().and_then(|k| k.rpm_limit);
    let key_tpm = dynamic_key.as_ref().and_then(|k| k.tpm_limit);

    if req.method() == "POST" && path == "/v1/embeddings" {
        return platform::handle_embeddings(
            &app,
            req,
            customer,
            account,
            region.as_deref(),
            local_only,
            &guard_subject,
            key_rpm,
            key_tpm,
        )
        .await;
    }
    if path == "/v1/files" || path.starts_with("/v1/files/") {
        return platform::handle_files(&app, req, customer).await;
    }
    if path == "/v1/teaching/jobs" || path.starts_with("/v1/teaching/jobs/") {
        return platform::handle_teaching(&app, req, customer, &guard_subject, key_rpm, key_tpm)
            .await;
    }
    if path == "/v1/batches" || path.starts_with("/v1/batches/") {
        return platform::handle_batches(
            &app,
            req,
            customer,
            account,
            region.as_deref(),
            local_only,
            &guard_subject,
            key_rpm,
            key_tpm,
        )
        .await;
    }

    let is_anthropic_in = req.method() == "POST" && path == "/v1/messages";
    if !is_anthropic_in && (req.method() != "POST" || path != "/v1/chat/completions") {
        return error(404, "unknown_route", None, false);
    }
    let fail = |status: u16, code: &str, trace: Option<Uuid>, retry: bool| {
        if is_anthropic_in {
            anthropic::error_response(status, code, trace)
        } else {
            error(status, code, trace, retry)
        }
    };
    let trace = match headers.get("x-trace-id") {
        Some(raw) => match Uuid::try_parse_ascii(raw.as_bytes()) {
            Ok(id) if raw.as_bytes().len() == 36 => id,
            _ => return fail(400, "invalid_trace", None, false),
        },
        None => Uuid::new_v4(),
    };
    let mut key = trace;
    if customer.is_some() {
        for name in ["idempotency-key", "x-trace-id"] {
            if headers.get_all(name).iter().count() > 1 {
                return fail(400, "duplicate_header", None, false);
            }
        }
        if let Some(value) = headers.get("idempotency-key") {
            let Ok(uuid) = Uuid::try_parse_ascii(value.as_bytes()) else {
                return fail(400, "invalid_idempotency_key", None, false);
            };
            key = uuid;
        }
    }
    let request_id = if app.serving {
        headers
            .get("x-remora-request-id")
            .and_then(|v| Uuid::try_parse_ascii(v.as_bytes()).ok())
            .unwrap_or(trace)
    } else {
        key
    };
    let fixed = headers
        .get("x-remora-fixed-model")
        .is_some_and(|v| v == "true");
    let Ok(bytes) = to_bytes(req.into_body(), 16 * 1024 * 1024).await else {
        return fail(413, "body_too_large", Some(trace), false);
    };
    let Ok(raw_body) = serde_json::from_slice::<Value>(&bytes) else {
        return fail(400, "invalid_request", Some(trace), false);
    };
    let requested_anthropic_model = if is_anthropic_in {
        raw_body["model"].as_str().map(str::to_owned)
    } else {
        None
    };
    let mut body = if is_anthropic_in {
        match anthropic::anthropic_to_openai_request(&raw_body) {
            Ok(mapped) => mapped,
            Err((status, code)) => return fail(status, code, Some(trace), false),
        }
    } else {
        raw_body
    };
    if body["messages"].as_array().is_none_or(Vec::is_empty)
        || body.get("stream").is_some_and(|v| !v.is_boolean())
        || !body["model"].is_string()
    {
        return fail(400, "invalid_request", Some(trace), false);
    }
    if let Err(rej) = app
        .guard
        .check_with_limits(&guard_subject, &body, key_rpm, key_tpm)
    {
        return match rej {
            guard::GuardRejection::RateLimited {
                code,
                retry_after_secs,
            } => {
                let mut res = fail(429, code, Some(trace), true);
                res.headers_mut()
                    .insert("retry-after", retry_after_secs.into());
                res
            }
            guard::GuardRejection::PolicyBlocked { code } => fail(400, code, Some(trace), false),
        };
    }
    if is_anthropic_in {
        let model_id = body["model"].as_str().unwrap();
        let has_exact = if let Some(acc) = account {
            acc.models.contains_key(model_id)
        } else {
            !app.candidates(model_id).is_empty()
        };
        let has_gate = if let Some(acc) = account {
            acc.models.contains_key("remora-gate")
        } else {
            catalog.aliases.contains_key("remora-gate")
        };
        if !has_exact && has_gate && model_id.starts_with("claude-") {
            body["model"] = json!("remora-gate");
        }
    }
    let id = body["model"].as_str().unwrap();
    if fixed && catalog.aliases.contains_key(id) {
        return fail(400, "fixed_model_required", Some(trace), false);
    }
    let sale = if let Some(customer) = customer {
        let Some((model, offer)) = account.and_then(|a| a.models.get_key_value(id)) else {
            return fail(403, "model_not_allowed", Some(trace), false);
        };
        Some((customer, model, offer))
    } else {
        None
    };
    let offer = sale.map(|(_, _, offer)| offer);
    let cloud_forbidden = app.guard.is_cloud_forbidden(&body);
    let effective_local_only = local_only || cloud_forbidden;
    let mut plan = match rules::plan(
        &app,
        &mut body,
        region.as_deref(),
        effective_local_only,
        offer,
        None,
    ) {
        Ok(plan) => plan,
        Err((status, code)) => {
            if cloud_forbidden && !local_only {
                let target_model = body["model"].as_str().unwrap_or("");
                app.store.record_audit(
                    customer.unwrap_or("operator"),
                    "data_sovereignty.cloud_blocked",
                    target_model,
                    "blocked external cloud dispatch for internal-only payload",
                );
                return fail(403, "cloud_data_forbidden", Some(trace), false);
            }
            return fail(status, code, Some(trace), false);
        }
    };
    if let Some(seconds) = plan.retry_after {
        let mut res = fail(429, "provider_cooldown", Some(trace), true);
        res.headers_mut().insert("retry-after", seconds.into());
        return res;
    }
    let charge = if let Some((customer, model, offer)) = sale {
        let hold = if app.store.prepaid {
            match store::wallet::quote(offer.sale(), &mut body) {
                Ok(amount) => Some(amount),
                Err((status, code)) => return fail(status, code, Some(trace), false),
            }
        } else {
            None
        };
        if body["stream"] == true {
            if body
                .get("stream_options")
                .is_some_and(|v| !v.is_object() && !v.is_null())
            {
                return fail(400, "invalid_stream_options", Some(trace), false);
            }
            body["stream_options"]["include_usage"] = json!(true);
        }
        match app
            .store
            .reserve(
                &snapshot,
                customer,
                model,
                key,
                trace,
                std::mem::take(&mut plan.reference),
                hold,
            )
            .await
        {
            Ok(charge) => Some(charge),
            Err((status, code)) => return fail(status, code, Some(trace), false),
        }
    } else {
        None
    };
    if let (Some(intent), Some(primary)) = (plan.intent, plan.targets.first()) {
        let mut counters = primary.counters.lock().unwrap();
        match intent {
            adaptive::Intent::Simple => counters.adaptive_simple += 1,
            _ => counters.adaptive_quality += 1,
        }
    }
    let mut res = proxy::dispatch(&app, plan, body, trace, request_id, charge).await;
    if is_anthropic_in {
        let req_model = requested_anthropic_model.unwrap_or_else(|| "remora-gate".into());
        if !res.status().is_success() {
            let status = res.status().as_u16();
            let raw = to_bytes(res.into_body(), 256 * 1024)
                .await
                .unwrap_or_default();
            let code = serde_json::from_slice::<Value>(&raw)
                .ok()
                .and_then(|v| v["error"]["code"].as_str().map(str::to_owned))
                .unwrap_or_else(|| "api_error".into());
            res = anthropic::error_response(status, &code, Some(trace));
        } else {
            let is_sse = res
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ct| ct.starts_with("text/event-stream"));
            if is_sse {
                let converted = anthropic::openai_sse_to_anthropic_sse(res.into_body(), req_model);
                res = response(200, converted, "text/event-stream", Some(trace));
            } else {
                let raw = to_bytes(res.into_body(), 16 * 1024 * 1024)
                    .await
                    .unwrap_or_default();
                if let Ok(val) = serde_json::from_slice::<Value>(&raw) {
                    let converted = anthropic::openai_json_to_anthropic(&val, &req_model);
                    res = response(
                        200,
                        Body::from(converted.to_string()),
                        "application/json",
                        Some(trace),
                    );
                } else {
                    res = anthropic::error_response(502, "invalid_response", Some(trace));
                }
            }
        }
    }
    if cloud_forbidden {
        res.headers_mut()
            .insert("x-remora-data-tier", "internal-only".parse().unwrap());
    }
    if customer.is_some() {
        res.headers_mut().insert(
            "x-remora-rule-version",
            snapshot.version.to_string().parse().unwrap(),
        );
    }
    res
}
