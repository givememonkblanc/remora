use crate::store::wallet::{Action, Order, Payment, Purchase};
use crate::{
    App,
    config::valid_region,
    error, response,
    rules::{self, Check, Rules},
};
use axum::{
    body::{Body, to_bytes},
    extract::Request,
    response::Response,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Simulation {
    pub customer: String,
    pub request: Value,
    pub region: Option<String>,
    #[serde(default)]
    pub local_only: bool,
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub rules: Option<Rules>,
}

pub(crate) fn simulate(app: &App, mut input: Simulation) -> Check<Value> {
    let snapshot = app.store.snapshot();
    let draft = input.rules.is_some();
    let rules = input.rules.as_ref().unwrap_or(&snapshot.rules);
    if draft {
        app.validate_rules(rules)?;
    }
    let model = input.request["model"]
        .as_str()
        .ok_or((400, "invalid_request"))?;
    if input.request.get("stream").is_some_and(|v| !v.is_boolean()) {
        return Err((400, "invalid_request"));
    }
    if let Some(region) = &mut input.region {
        if !valid_region(region) {
            return Err((400, "invalid_region"));
        }
        region.make_ascii_lowercase();
    }
    let used = app.store.used(&input.customer);
    // Compare the same request, quota count and health measurements on both sides.
    let mut estimate = rules::Estimate {
        input: input.input_tokens,
        output: input.output_tokens,
        excluded: Vec::new(),
        health: Default::default(),
        busy: Default::default(),
    };
    let mut evaluate = |book: &Rules| -> Check<Value> {
        let account = book
            .get(&input.customer)
            .ok_or((403, "customer_disabled"))?;
        let offer = account
            .models
            .get(model)
            .ok_or((403, "model_not_allowed"))?;
        let mut report = json!({"used":used,"limit":account.request_limit});
        match rules::plan(
            app,
            &mut input.request.clone(),
            input.region.as_deref(),
            app.local_only || input.local_only,
            Some(offer),
            Some(&mut estimate),
        ) {
            Ok(plan) => {
                report["plan"] = plan.report;
                if let Some(seconds) = plan.retry_after {
                    report["denied"] = json!("provider_cooldown");
                    report["retryAfterSeconds"] = json!(seconds);
                } else if used >= account.request_limit {
                    report["denied"] = json!("customer_limit");
                }
            }
            Err((_, reason)) => report["denied"] = json!(reason),
        }
        report["plan"]["excluded"] = Value::Array(std::mem::take(&mut estimate.excluded));
        Ok(report)
    };
    let mut result = evaluate(rules)?;
    result["version"] = json!(snapshot.version);
    result["draft"] = json!(draft);
    result["customer"] = json!(input.customer);
    result["model"] = json!(model);
    if draft {
        result["current"] =
            evaluate(&snapshot.rules).unwrap_or_else(|(_, reason)| json!({"denied":reason}));
        result["blockedOffers"] = json!(app.blocked_offers(rules));
    }
    Ok(result)
}

/// Evaluate only the proposed seed rules. Never open credential files, state files or sockets.
pub fn plan_offline(mut config: crate::config::Config, cases: Vec<Value>) -> anyhow::Result<Value> {
    anyhow::ensure!(!cases.is_empty(), "empty scenarios");
    config.token = uuid::Uuid::new_v4().to_string();
    config.customer_tokens = config
        .customer_key_files
        .keys()
        .map(|name| (name.clone(), uuid::Uuid::new_v4().to_string()))
        .collect();
    config.state_file = None;
    config.validate(false)?;
    let app = crate::build(config, None, std::sync::Arc::new(|_| {}), 0)?;
    let mut passed = true;
    let mut rows = Vec::with_capacity(cases.len());
    for (index, mut case) in cases.into_iter().enumerate() {
        let expected = case
            .as_object_mut()
            .and_then(|data| data.remove("expect"))
            .ok_or_else(|| anyhow::anyhow!("missing expectation"))?;
        let allowed = expected["primaryIn"].as_array();
        anyhow::ensure!(
            expected.is_string()
                || allowed.is_some_and(|ids| {
                    expected.as_object().is_some_and(|o| o.len() == 1)
                        && !ids.is_empty()
                        && ids.iter().all(Value::is_string)
                })
                || expected.as_array().is_some_and(|ids| {
                    (1..=2).contains(&ids.len()) && ids.iter().all(Value::is_string)
                }),
            "invalid expectation"
        );
        let input: Simulation = serde_json::from_value(case)?;
        anyhow::ensure!(input.rules.is_none(), "unexpected rule override");
        let mut report = match simulate(&app, input) {
            Ok(report) => report,
            Err((403, reason)) => json!({"denied":reason}),
            Err(_) => anyhow::bail!("invalid scenario"),
        };
        let actual = if let Some(reason) = report["denied"].as_str() {
            json!(reason)
        } else {
            Value::Array(
                report["plan"]["candidates"]
                    .as_array()
                    .ok_or_else(|| anyhow::anyhow!("missing plan"))?
                    .iter()
                    .filter(|row| row["role"] != "unused")
                    .map(|row| row["id"].clone())
                    .collect(),
            )
        };
        let matches = match allowed {
            Some(ids) => actual
                .as_array()
                .and_then(|a| a.first())
                .is_some_and(|id| ids.contains(id)),
            None => actual == expected,
        };
        report["matched"] = json!(matches);
        passed &= matches;
        report["case"] = json!(index + 1);
        report["actual"] = actual;
        rows.push(report);
    }
    Ok(json!({"source":"config","passed":passed,"cases":rows}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Publish {
    expected_version: i64,
    rules: Rules,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Rollback {
    expected_version: i64,
    target_version: i64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateKey {
    org: String,
    customer: String,
    label: String,
    #[serde(default)]
    rpm_limit: Option<u64>,
    #[serde(default)]
    tpm_limit: Option<u64>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RevokeKey {
    id: String,
}

async fn execute(app: &App, req: Request) -> Check<Value> {
    if req.method() == "GET" {
        return match req.uri().path() {
            "/admin/kpi" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Window {
                    hours: Option<u64>,
                }
                let w: Window = serde_urlencoded::from_str(req.uri().query().unwrap_or(""))
                    .map_err(|_| (400, "invalid_window"))?;
                let data = app.store.kpis(w.hours.unwrap_or(24))?;
                let last = app.benchmark.try_lock().ok();
                Ok(
                    json!({"observed":data,"writer":app.store.writer_stats(),"writable":app.store.writable(),"benchmark":last.as_deref(),"benchmarkRunning":last.is_none()}),
                )
            }
            "/admin/rules" => Ok(json!(&*app.store.snapshot())),
            "/admin/keys" => app.store.list_api_keys(),
            "/admin/orgs" => app.store.org_summary(),
            "/admin/audit" => app.store.list_audit_log(100),
            "/admin/teaching/jobs" => {
                crate::platform::handle_admin_teaching(app, "GET", "/admin/teaching/jobs", &[])
            }
            "/admin/ledger" => app.store.ledger(),
            "/admin/wallets" if app.store.prepaid => {
                let wallets = app
                    .customers
                    .keys()
                    .map(|c| app.store.wallet(c))
                    .collect::<Check<Vec<_>>>()?;
                Ok(json!({"mock":true,"wallets":wallets,"providers":app.store.suppliers()?}))
            }
            _ => Err((404, "unknown_route")),
        };
    }
    if req.method() != "POST" {
        return Err((405, "method_not_allowed"));
    }
    let (parts, body) = req.into_parts();
    let invalid = (400, "invalid_admin_request");
    let bytes = to_bytes(body, 1024 * 1024).await.map_err(|_| invalid)?;
    let (expected, rules) = match parts.uri.path() {
        "/admin/wallet/purchase" if app.store.prepaid => {
            return purchase(app, serde_json::from_slice(&bytes).map_err(|_| invalid)?);
        }
        path @ ("/admin/wallet/confirm" | "/admin/wallet/refund") if app.store.prepaid => {
            let input: Payment = serde_json::from_slice(&bytes).map_err(|_| invalid)?;
            let action = if path.ends_with("/confirm") {
                Action::Confirm
            } else {
                Action::Refund
            };
            return payment(app, action, input);
        }
        "/admin/login-link" => {
            let (ticket, expires) = app.console.issue_ticket();
            let url = format!("http://127.0.0.1:{}/console/t/{ticket}", app.console.port());
            return Ok(json!({"url": url, "expiresInSeconds": expires}));
        }
        "/admin/keys" => {
            let input: CreateKey = serde_json::from_slice(&bytes).map_err(|_| invalid)?;
            return app.store.create_api_key(
                &input.org,
                &input.customer,
                &input.label,
                input.rpm_limit,
                input.tpm_limit,
            );
        }
        "/admin/keys/revoke" => {
            let input: RevokeKey = serde_json::from_slice(&bytes).map_err(|_| invalid)?;
            let res = app.store.revoke_api_key(&input.id);
            if res.is_ok() {
                app.store
                    .record_audit("operator", "api_key.revoke", &input.id, "");
            }
            return res;
        }
        "/admin/reload" => {
            let res = app.reload_from_disk();
            if res.is_ok() {
                app.store
                    .record_audit("operator", "config.reload", "router.json", "");
            }
            return res;
        }
        path if path.starts_with("/admin/teaching/") => {
            return crate::platform::handle_admin_teaching(app, "POST", path, &bytes);
        }
        "/admin/simulate" => {
            return simulate(app, serde_json::from_slice(&bytes).map_err(|_| invalid)?);
        }
        "/admin/rules" => {
            let p: Publish = serde_json::from_slice(&bytes).map_err(|_| invalid)?;
            (p.expected_version, p.rules)
        }
        "/admin/rollback" => {
            let p: Rollback = serde_json::from_slice(&bytes).map_err(|_| invalid)?;
            (p.expected_version, app.store.version(p.target_version)?)
        }
        _ => return Err((404, "unknown_route")),
    };
    let version = app.store.publish(app, expected, rules)?;
    Ok(json!({"version":version}))
}
pub(crate) async fn handle(app: &App, req: Request) -> Response {
    respond(execute(app, req).await)
}

pub(crate) fn purchase(app: &App, p: Purchase) -> Check<Value> {
    if !app
        .catalog()
        .routes
        .iter()
        .any(|r| r.model.provider_id() == p.provider)
    {
        return Err((404, "unknown_provider"));
    }
    app.store.purchase(p)
}

pub(crate) fn payment(app: &App, action: Action, p: Payment) -> Check<Value> {
    if !app.customers.contains_key(&p.customer) {
        return Err((404, "unknown_customer"));
    }
    app.store.payment(action, p)
}

pub(crate) async fn customer_wallet(app: &App, customer: &str, req: Request) -> Response {
    if !app.store.prepaid {
        return error(404, "wallet_disabled", None, false);
    }
    match (req.method().as_str(), req.uri().path()) {
        ("GET", "/v1/wallet") => respond(app.store.wallet(customer)),
        ("POST", "/v1/wallet/orders") => {
            let Ok(bytes) = to_bytes(req.into_body(), 4096).await else {
                return error(400, "invalid_payment", None, false);
            };
            let Ok(order) = serde_json::from_slice::<Order>(&bytes) else {
                return error(400, "invalid_payment", None, false);
            };
            respond(payment(
                app,
                Action::Order,
                Payment {
                    customer: customer.into(),
                    order_id: order.order_id,
                    amount_krw: order.amount_krw,
                    refund_id: None,
                },
            ))
        }
        _ => error(405, "method_not_allowed", None, false),
    }
}

fn respond(result: Check<Value>) -> Response {
    let mut res = match result {
        Ok(data) => response(200, Body::from(data.to_string()), "application/json", None),
        Err((status, code)) => error(status, code, None, false),
    };
    res.headers_mut()
        .insert("cache-control", "no-store".parse().unwrap());
    res
}
