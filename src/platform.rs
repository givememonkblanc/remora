//! OpenAI-compatible `/v1/embeddings` and SQLite-backed `/v1/batches` endpoints.

use crate::{
    App, error, guard, proxy, response,
    rules::{self, Account},
    runtime,
};
use axum::{
    body::{Body, to_bytes},
    extract::Request,
    response::Response,
};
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

    let mut last_status = 502u16;
    for route in candidates {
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
                if status >= 500 {
                    last_status = status;
                    continue;
                }
                if let Ok(mut parsed) = serde_json::from_slice::<Value>(&raw) {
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
                return response(status, Body::from(raw), "application/json", Some(trace));
            }
            Err(_) => {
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
    let Some(items) = body["requests"].as_array() else {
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
    let app_bg = Arc::clone(app);
    let offer_bg = account.and_then(|a| a.models.get(&model_id)).cloned();
    let region_bg = region.map(str::to_owned);

    tokio::spawn(async move {
        let mut completed = 0usize;
        let mut failed = 0usize;
        let mut results: Vec<Value> = Vec::with_capacity(normalized.len());
        let mut cancelled = false;

        for (custom_id, mut item_body) in normalized {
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
                Ok(plan) => {
                    let res =
                        proxy::dispatch(&app_bg, plan, item_body, item_trace, item_trace, None)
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

    response(
        200,
        Body::from(created.to_string()),
        "application/json",
        Some(trace),
    )
}
