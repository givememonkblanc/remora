//! OpenAI-compatible `/v1/embeddings` and SQLite-backed `/v1/batches` endpoints.

use crate::{
    App, error, guard, proxy, response,
    rules::{self, Account, Offer},
    runtime,
    store::{
        self, Entry,
        wallet::{Action, Payment},
    },
};
use axum::{
    body::{Body, to_bytes},
    extract::Request,
    response::Response,
};
use ring::hmac;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

const MAX_BATCH_ITEMS: usize = 500;

fn check_guard_limits(
    app: &App,
    subject: &str,
    body: &Value,
    rpm_override: Option<u64>,
    tpm_override: Option<u64>,
    trace: Uuid,
) -> Result<(), Response> {
    if let Err(rej) = app
        .guard
        .check_with_limits(subject, body, rpm_override, tpm_override)
    {
        return Err(match rej {
            guard::GuardRejection::RateLimited {
                code,
                retry_after_secs,
            } => {
                let mut res = error(429, code, Some(trace), true);
                res.headers_mut()
                    .insert("retry-after", retry_after_secs.into());
                res
            }
            guard::GuardRejection::PolicyBlocked { code } => error(400, code, Some(trace), false),
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_embeddings(
    app: &Arc<App>,
    req: Request,
    customer: Option<&str>,
    account: Option<&Account>,
    region: Option<&str>,
    local_only: bool,
    guard_subject: &str,
    rpm_override: Option<u64>,
    tpm_override: Option<u64>,
) -> Response {
    let trace = req
        .headers()
        .get("x-trace-id")
        .and_then(|v| Uuid::try_parse_ascii(v.as_bytes()).ok())
        .unwrap_or_else(Uuid::new_v4);
    let Ok(bytes) = to_bytes(req.into_body(), 8 * 1024 * 1024).await else {
        return error(413, "body_too_large", Some(trace), false);
    };
    let Ok(mut body) = serde_json::from_slice::<Value>(&bytes) else {
        return error(400, "invalid_request", Some(trace), false);
    };
    let Some(model_id) = body["model"].as_str().map(str::to_owned) else {
        return error(400, "invalid_request", Some(trace), false);
    };
    let valid_input = match body.get("input") {
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(arr)) => !arr.is_empty(),
        _ => false,
    };
    if !valid_input {
        return error(400, "invalid_request", Some(trace), false);
    }
    if let Err(res) =
        check_guard_limits(app, guard_subject, &body, rpm_override, tpm_override, trace)
    {
        return res;
    }
    if customer.is_some() && !account.is_some_and(|acc| acc.models.contains_key(&model_id)) {
        return error(403, "model_not_allowed", Some(trace), false);
    }

    let catalog = app.catalog();
    let candidates: Vec<_> = app
        .candidates(&model_id)
        .into_iter()
        .filter(|r| {
            !r.model.is_anthropic_api()
                && (!local_only || r.model.local())
                && app.region_allowed(&r.model, region)
        })
        .collect();
    if candidates.is_empty() {
        return error(404, "unknown_model", Some(trace), false);
    }
    let _ = catalog;

    let charge = if let (Some(cust), Some(offer)) =
        (customer, account.and_then(|acc| acc.models.get(&model_id)))
    {
        let snapshot = app.store.snapshot();
        let hold = if app.store.prepaid {
            match offer.sale().amount(8192, 0) {
                Some(amount) => Some(amount),
                None => return error(400, "invalid_token_limit", Some(trace), false),
            }
        } else {
            None
        };
        let refs: Vec<_> = candidates
            .iter()
            .filter_map(|r| rules::Rates::purchase(&r.model))
            .collect();
        match app
            .store
            .reserve(&snapshot, cust, &model_id, trace, trace, refs, hold)
            .await
        {
            Ok(ch) => Some(ch),
            Err((status, code)) => return error(status, code, Some(trace), false),
        }
    } else {
        None
    };

    let mut last_status = 502u16;
    for (attempt_idx, route) in candidates.iter().enumerate() {
        let mut payload = body.clone();
        payload["model"] = json!(
            route
                .model
                .upstream_model
                .as_deref()
                .unwrap_or(&route.model.id)
        );
        let endpoint = format!("{}/embeddings", route.model.base_url);
        let req_builder = runtime::authorize(
            app.client
                .post(endpoint)
                .timeout(std::time::Duration::from_millis(route.model.timeout_ms))
                .header("content-type", "application/json")
                .header("x-trace-id", trace.to_string())
                .body(payload.to_string()),
            &route.model,
        );
        match req_builder.send().await {
            Ok(up) => {
                let status = up.status().as_u16();
                let raw = up.bytes().await.unwrap_or_default();
                let is_last = attempt_idx + 1 == candidates.len();
                if status >= 500 && !is_last {
                    if let Some(ref ch) = charge {
                        let _ = store::confirm(Some(ch.record(Entry {
                            number: attempt_idx + 1,
                            route: &route.model.id,
                            supplier: route.model.provider_id(),
                            status,
                            outcome: "upstream_5xx",
                            billable: false,
                            input: None,
                            output: None,
                            buy: rules::Rates::purchase(&route.model),
                            retry: true,
                        })))
                        .await;
                    }
                    last_status = status;
                    continue;
                }
                if let Ok(mut parsed) = serde_json::from_slice::<Value>(&raw) {
                    let prompt_tokens = parsed["usage"]["prompt_tokens"]
                        .as_u64()
                        .or_else(|| parsed["usage"]["total_tokens"].as_u64());
                    if let Some(ref ch) = charge {
                        let ok = (200..300).contains(&status);
                        let _ = store::confirm(Some(ch.record(Entry {
                            number: attempt_idx + 1,
                            route: &route.model.id,
                            supplier: route.model.provider_id(),
                            status,
                            outcome: if ok { "ok" } else { "upstream_error" },
                            billable: ok,
                            input: prompt_tokens,
                            output: Some(0),
                            buy: rules::Rates::purchase(&route.model),
                            retry: false,
                        })))
                        .await;
                    }
                    if parsed.get("model").is_some() {
                        parsed["model"] = json!(model_id);
                    }
                    body = parsed;
                    return response(
                        status,
                        Body::from(body.to_string()),
                        "application/json",
                        Some(trace),
                    );
                }
                if let Some(ref ch) = charge {
                    let _ = store::confirm(Some(ch.record(Entry {
                        number: attempt_idx + 1,
                        route: &route.model.id,
                        supplier: route.model.provider_id(),
                        status,
                        outcome: "invalid_response",
                        billable: false,
                        input: None,
                        output: None,
                        buy: rules::Rates::purchase(&route.model),
                        retry: false,
                    })))
                    .await;
                }
                return response(status, Body::from(raw), "application/json", Some(trace));
            }
            Err(_) => {
                if let Some(ref ch) = charge {
                    let is_last = attempt_idx + 1 == candidates.len();
                    let _ = store::confirm(Some(ch.record(Entry {
                        number: attempt_idx + 1,
                        route: &route.model.id,
                        supplier: route.model.provider_id(),
                        status: 502,
                        outcome: "transport_error",
                        billable: false,
                        input: None,
                        output: None,
                        buy: rules::Rates::purchase(&route.model),
                        retry: !is_last,
                    })))
                    .await;
                }
                last_status = 502;
            }
        }
    }
    error(last_status, "upstream_unavailable", Some(trace), true)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_batches(
    app: &Arc<App>,
    req: Request,
    customer: Option<&str>,
    account: Option<&Account>,
    region: Option<&str>,
    local_only: bool,
    guard_subject: &str,
    rpm_override: Option<u64>,
    tpm_override: Option<u64>,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    let owner = customer.unwrap_or("__operator__");
    let scope = customer;

    if method == "GET" && path == "/v1/batches" {
        return match app.store.list_batches(scope) {
            Ok(data) => response(200, Body::from(data.to_string()), "application/json", None),
            Err((s, c)) => error(s, c, None, false),
        };
    }

    if let Some(rest) = path.strip_prefix("/v1/batches/") {
        if method == "GET" && !rest.contains('/') {
            return match app.store.get_batch(rest, scope) {
                Ok(data) => response(200, Body::from(data.to_string()), "application/json", None),
                Err((s, c)) => error(s, c, None, false),
            };
        }
        if method == "POST"
            && let Some(id) = rest.strip_suffix("/cancel")
            && !id.contains('/')
        {
            return match app.store.cancel_batch(id, scope) {
                Ok(data) => response(200, Body::from(data.to_string()), "application/json", None),
                Err((s, c)) => error(s, c, None, false),
            };
        }
        return error(404, "unknown_route", None, false);
    }

    if method != "POST" || path != "/v1/batches" {
        return error(405, "method_not_allowed", None, false);
    }

    let trace = Uuid::new_v4();
    let Ok(bytes) = to_bytes(req.into_body(), 16 * 1024 * 1024).await else {
        return error(413, "body_too_large", Some(trace), false);
    };
    let Ok(body) = serde_json::from_slice::<Value>(&bytes) else {
        return error(400, "invalid_request", Some(trace), false);
    };
    let Some(model_id) = body["model"].as_str().map(str::to_owned) else {
        return error(400, "invalid_request", Some(trace), false);
    };
    let loaded_items: Vec<Value>;
    let items: &[Value] = if let Some(arr) = body["requests"].as_array() {
        arr.as_slice()
    } else if let Some(file_id) = body["input_file_id"].as_str() {
        let raw_bytes = match app.store.get_file_content(file_id, scope) {
            Ok(b) => b,
            Err((s, c)) => return error(s, c, Some(trace), false),
        };
        let Ok(text) = std::str::from_utf8(&raw_bytes) else {
            return error(400, "invalid_file_content", Some(trace), false);
        };
        let mut parsed = Vec::new();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                return error(400, "invalid_file_content", Some(trace), false);
            };
            parsed.push(v);
        }
        loaded_items = parsed;
        loaded_items.as_slice()
    } else {
        return error(400, "invalid_request", Some(trace), false);
    };
    if items.is_empty() || items.len() > MAX_BATCH_ITEMS {
        return error(400, "invalid_batch_size", Some(trace), false);
    }
    if customer.is_some() && !account.is_some_and(|acc| acc.models.contains_key(&model_id)) {
        return error(403, "model_not_allowed", Some(trace), false);
    }

    // Validate every item up front (fail-closed) and run policy/guard check.
    let mut normalized = Vec::with_capacity(items.len());
    for item in items {
        let Some(custom_id) = item["custom_id"].as_str().filter(|s| !s.trim().is_empty()) else {
            return error(400, "invalid_batch_item", Some(trace), false);
        };
        let mut item_body = item["body"].clone();
        if !item_body.is_object() || item_body["messages"].as_array().is_none_or(Vec::is_empty) {
            return error(400, "invalid_batch_item", Some(trace), false);
        }
        item_body["model"] = json!(model_id);
        item_body["stream"] = json!(false);
        if let Err(res) = check_guard_limits(
            app,
            guard_subject,
            &item_body,
            rpm_override,
            tpm_override,
            trace,
        ) {
            return res;
        }
        normalized.push((custom_id.to_owned(), item_body));
    }

    let requests_json = serde_json::to_string(items).unwrap_or_else(|_| "[]".into());
    let created = match app
        .store
        .create_batch(owner, &model_id, &requests_json, normalized.len())
    {
        Ok(v) => v,
        Err((s, c)) => return error(s, c, Some(trace), false),
    };
    let batch_id = created["id"].as_str().unwrap_or_default().to_owned();
    let offer_bg = account.and_then(|a| a.models.get(&model_id)).cloned();
    spawn_batch_worker(
        Arc::clone(app),
        batch_id,
        customer.map(str::to_owned),
        model_id,
        normalized,
        Vec::new(),
        offer_bg,
        region.map(str::to_owned),
        local_only,
    );

    response(
        200,
        Body::from(created.to_string()),
        "application/json",
        Some(trace),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_batch_worker(
    app_bg: Arc<App>,
    batch_id: String,
    customer_bg: Option<String>,
    model_id: String,
    normalized: Vec<(String, Value)>,
    prior_results: Vec<Value>,
    offer_bg: Option<Offer>,
    region_bg: Option<String>,
    local_only: bool,
) {
    tokio::spawn(async move {
        let done_ids: std::collections::HashSet<String> = prior_results
            .iter()
            .filter_map(|r| r["custom_id"].as_str().map(str::to_owned))
            .collect();
        let mut completed = prior_results
            .iter()
            .filter(|r| {
                r["status_code"]
                    .as_u64()
                    .is_some_and(|s| (200..300).contains(&s))
            })
            .count();
        let mut failed = prior_results.len().saturating_sub(completed);
        let mut results: Vec<Value> = prior_results;
        let mut cancelled = false;

        for (custom_id, mut item_body) in normalized {
            if done_ids.contains(&custom_id) {
                continue;
            }
            if app_bg.store.batch_is_cancelled(&batch_id) {
                cancelled = true;
                break;
            }
            let item_trace = Uuid::new_v4();
            let plan = rules::plan(
                &app_bg,
                &mut item_body,
                region_bg.as_deref(),
                local_only,
                offer_bg.as_ref(),
                None,
            );
            match plan {
                Ok(mut plan) => {
                    let charge = if let (Some(cust), Some(offer)) =
                        (customer_bg.as_deref(), offer_bg.as_ref())
                    {
                        let snapshot = app_bg.store.snapshot();
                        let hold = if app_bg.store.prepaid {
                            match crate::store::wallet::quote(offer.sale(), &mut item_body) {
                                Ok(amount) => Some(amount),
                                Err((status, code)) => {
                                    failed += 1;
                                    results.push(json!({
                                        "custom_id": custom_id,
                                        "status_code": status,
                                        "error": {"code": code},
                                    }));
                                    let encoded = serde_json::to_string(&results).ok();
                                    app_bg.store.update_batch_progress(
                                        &batch_id,
                                        "in_progress",
                                        completed,
                                        failed,
                                        encoded.as_deref(),
                                        false,
                                    );
                                    continue;
                                }
                            }
                        } else {
                            None
                        };
                        match app_bg
                            .store
                            .reserve(
                                &snapshot,
                                cust,
                                &model_id,
                                item_trace,
                                item_trace,
                                std::mem::take(&mut plan.reference),
                                hold,
                            )
                            .await
                        {
                            Ok(ch) => Some(ch),
                            Err((status, code)) => {
                                failed += 1;
                                results.push(json!({
                                    "custom_id": custom_id,
                                    "status_code": status,
                                    "error": {"code": code},
                                }));
                                let encoded = serde_json::to_string(&results).ok();
                                app_bg.store.update_batch_progress(
                                    &batch_id,
                                    "in_progress",
                                    completed,
                                    failed,
                                    encoded.as_deref(),
                                    false,
                                );
                                continue;
                            }
                        }
                    } else {
                        None
                    };
                    let res =
                        proxy::dispatch(&app_bg, plan, item_body, item_trace, item_trace, charge)
                            .await;
                    let status = res.status().as_u16();
                    let raw = to_bytes(res.into_body(), 4 * 1024 * 1024)
                        .await
                        .unwrap_or_default();
                    let parsed = serde_json::from_slice::<Value>(&raw)
                        .unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&raw)}));
                    if (200..300).contains(&status) {
                        completed += 1;
                        results.push(json!({
                            "custom_id": custom_id,
                            "status_code": status,
                            "response": parsed,
                        }));
                    } else {
                        failed += 1;
                        results.push(json!({
                            "custom_id": custom_id,
                            "status_code": status,
                            "error": parsed,
                        }));
                    }
                }
                Err((status, code)) => {
                    failed += 1;
                    results.push(json!({
                        "custom_id": custom_id,
                        "status_code": status,
                        "error": {"code": code},
                    }));
                }
            }
            let encoded = serde_json::to_string(&results).ok();
            app_bg.store.update_batch_progress(
                &batch_id,
                "in_progress",
                completed,
                failed,
                encoded.as_deref(),
                false,
            );
        }

        let final_status = if cancelled || app_bg.store.batch_is_cancelled(&batch_id) {
            "cancelled"
        } else if completed == 0 && failed > 0 {
            "failed"
        } else {
            "completed"
        };
        let encoded = serde_json::to_string(&results).ok();
        app_bg.store.update_batch_progress(
            &batch_id,
            final_status,
            completed,
            failed,
            encoded.as_deref(),
            true,
        );
    });
}

pub(crate) fn resume_pending_batches(app: &Arc<App>) {
    let pending = app.store.pending_batches_for_recovery();
    if pending.is_empty() {
        return;
    }
    let snapshot = app.store.snapshot();
    for (batch_id, owner, model_id, raw_requests, raw_results) in pending {
        let Ok(items) = serde_json::from_str::<Vec<Value>>(&raw_requests) else {
            app.store
                .update_batch_progress(&batch_id, "failed", 0, 1, None, true);
            continue;
        };
        let prior_results: Vec<Value> = raw_results
            .as_deref()
            .and_then(|s| serde_json::from_str::<Vec<Value>>(s).ok())
            .unwrap_or_default();
        let mut normalized = Vec::with_capacity(items.len());
        for item in items {
            let Some(cid) = item["custom_id"].as_str() else {
                continue;
            };
            let mut body = item["body"].clone();
            body["model"] = json!(model_id);
            body["stream"] = json!(false);
            normalized.push((cid.to_owned(), body));
        }
        let customer_opt = (owner != "__operator__").then_some(owner);
        let offer = customer_opt
            .as_deref()
            .and_then(|c| snapshot.rules.get(c))
            .and_then(|a| a.models.get(&model_id))
            .cloned();
        spawn_batch_worker(
            Arc::clone(app),
            batch_id,
            customer_opt,
            model_id,
            normalized,
            prior_results,
            offer,
            None,
            app.local_only,
        );
    }
}

pub(crate) async fn handle_files(app: &Arc<App>, req: Request, customer: Option<&str>) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    let owner = customer.unwrap_or("__operator__");
    let scope = customer;

    if method == "GET" && path == "/v1/files" {
        return match app.store.list_files(scope) {
            Ok(data) => response(200, Body::from(data.to_string()), "application/json", None),
            Err((s, c)) => error(s, c, None, false),
        };
    }

    if let Some(rest) = path.strip_prefix("/v1/files/") {
        if method == "GET"
            && let Some(id) = rest.strip_suffix("/content")
            && !id.contains('/')
        {
            return match app.store.get_file_content(id, scope) {
                Ok(bytes) => response(200, Body::from(bytes), "application/octet-stream", None),
                Err((s, c)) => error(s, c, None, false),
            };
        }
        if !rest.contains('/') {
            if method == "GET" {
                return match app.store.get_file(rest, scope) {
                    Ok(data) => {
                        response(200, Body::from(data.to_string()), "application/json", None)
                    }
                    Err((s, c)) => error(s, c, None, false),
                };
            }
            if method == "DELETE" {
                return match app.store.delete_file(rest, scope) {
                    Ok(data) => {
                        response(200, Body::from(data.to_string()), "application/json", None)
                    }
                    Err((s, c)) => error(s, c, None, false),
                };
            }
        }
        return error(404, "unknown_route", None, false);
    }

    if method != "POST" || path != "/v1/files" {
        return error(405, "method_not_allowed", None, false);
    }

    let query = req.uri().query().unwrap_or("").to_owned();
    let content_type = req
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let Ok(bytes) = to_bytes(req.into_body(), 8 * 1024 * 1024).await else {
        return error(413, "body_too_large", None, false);
    };

    let (filename, purpose, payload): (String, String, Vec<u8>) =
        if content_type.starts_with("application/json") {
            let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
                return error(400, "invalid_file_upload", None, false);
            };
            let Some(name) = v["filename"].as_str() else {
                return error(400, "invalid_file_upload", None, false);
            };
            let purpose = v["purpose"].as_str().unwrap_or("batch");
            let Some(content) = v["content"].as_str() else {
                return error(400, "invalid_file_upload", None, false);
            };
            (
                name.to_owned(),
                purpose.to_owned(),
                content.as_bytes().to_vec(),
            )
        } else {
            #[derive(Deserialize, Default)]
            struct UploadQuery {
                filename: Option<String>,
                purpose: Option<String>,
            }
            let q: UploadQuery = serde_urlencoded::from_str(&query).unwrap_or_default();
            (
                q.filename.unwrap_or_else(|| "upload.jsonl".into()),
                q.purpose.unwrap_or_else(|| "batch".into()),
                bytes.to_vec(),
            )
        };

    match app.store.create_file(owner, &filename, &purpose, &payload) {
        Ok(data) => response(200, Body::from(data.to_string()), "application/json", None),
        Err((s, c)) => error(s, c, None, false),
    }
}

fn decode_hex(raw: &str) -> Option<Vec<u8>> {
    let s = raw.trim();
    if !s.len().is_multiple_of(2) || s.is_empty() {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

pub(crate) async fn handle_billing_webhook(app: &Arc<App>, req: Request) -> Response {
    if req.method() != "POST" {
        return error(405, "method_not_allowed", None, false);
    }
    let Some(secret) = app.billing_webhook_secret.as_deref() else {
        return error(404, "billing_webhook_disabled", None, false);
    };
    if !app.store.prepaid {
        return error(404, "wallet_disabled", None, false);
    }
    let sig_header = req
        .headers()
        .get("x-remora-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let Some(sig_bytes) = decode_hex(sig_header.strip_prefix("sha256=").unwrap_or(&sig_header))
    else {
        return error(401, "invalid_signature", None, false);
    };
    let Ok(raw_body) = to_bytes(req.into_body(), 256 * 1024).await else {
        return error(413, "body_too_large", None, false);
    };
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    if hmac::verify(&key, &raw_body, &sig_bytes).is_err() {
        return error(401, "invalid_signature", None, false);
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct BillingEvent {
        event_id: String,
        customer: String,
        amount_krw: i64,
        #[serde(rename = "type")]
        kind: String,
        #[serde(default)]
        refund_id: Option<String>,
    }
    let Ok(ev) = serde_json::from_slice::<BillingEvent>(&raw_body) else {
        return error(400, "invalid_webhook_payload", None, false);
    };
    if !app.customers.contains_key(&ev.customer) {
        return error(404, "unknown_customer", None, false);
    }
    let result = match ev.kind.as_str() {
        "topup" => {
            let _ = app.store.payment(
                Action::Order,
                Payment {
                    customer: ev.customer.clone(),
                    order_id: ev.event_id.clone(),
                    amount_krw: ev.amount_krw,
                    refund_id: None,
                },
            );
            app.store.payment(
                Action::Confirm,
                Payment {
                    customer: ev.customer,
                    order_id: ev.event_id,
                    amount_krw: ev.amount_krw,
                    refund_id: None,
                },
            )
        }
        "refund" => app.store.payment(
            Action::Refund,
            Payment {
                customer: ev.customer,
                order_id: ev.event_id,
                amount_krw: ev.amount_krw,
                refund_id: ev.refund_id,
            },
        ),
        _ => Err((400, "unsupported_webhook_type")),
    };
    match result {
        Ok(data) => response(200, Body::from(data.to_string()), "application/json", None),
        Err((s, c)) => error(s, c, None, false),
    }
}
