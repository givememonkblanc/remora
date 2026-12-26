//! SQLite-backed asynchronous `/v1/batches` with idempotent crash recovery and fail-closed billing.

use super::check_guard_limits;
use crate::{
    App, error, proxy, response,
    rules::{self, Account, Offer},
};
use axum::{
    body::{Body, to_bytes},
    extract::Request,
    response::Response,
};
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc};
use uuid::Uuid;

const MAX_BATCH_ITEMS: usize = 500;

fn deterministic_item_trace(batch_id: &str, custom_id: &str) -> Uuid {
    let input = format!("remora-batch:{batch_id}:{custom_id}");
    let d = ring::digest::digest(&ring::digest::SHA256, input.as_bytes());
    let mut b = [0u8; 16];
    b.copy_from_slice(&d.as_ref()[..16]);
    b[6] = (b[6] & 0x0f) | 0x50;
    b[8] = (b[8] & 0x3f) | 0x80;
    Uuid::from_bytes(b)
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

    // Validate all items up front (including duplicate custom_id rejection) before touching rate limits.
    let mut seen_ids = HashSet::with_capacity(items.len());
    let mut normalized = Vec::with_capacity(items.len());
    for item in items {
        let Some(custom_id) = item["custom_id"].as_str().filter(|s| !s.trim().is_empty()) else {
            return error(400, "invalid_batch_item", Some(trace), false);
        };
        if !seen_ids.insert(custom_id.to_owned()) {
            return error(400, "duplicate_custom_id", Some(trace), false);
        }
        let mut item_body = item["body"].clone();
        if !item_body.is_object() || item_body["messages"].as_array().is_none_or(Vec::is_empty) {
            return error(400, "invalid_batch_item", Some(trace), false);
        }
        item_body["model"] = json!(model_id);
        item_body["stream"] = json!(false);
        normalized.push((custom_id.to_owned(), item_body));
    }
    for (_, item_body) in &normalized {
        if let Err(res) = check_guard_limits(
            app,
            guard_subject,
            item_body,
            rpm_override,
            tpm_override,
            trace,
        ) {
            return res;
        }
    }

    // Store normalized envelope preserving policy metadata (`region`, `local_only`) for crash recovery.
    let stored_payload = json!({
        "region": region,
        "localOnly": local_only,
        "items": items,
    });
    let requests_json = serde_json::to_string(&stored_payload).unwrap_or_else(|_| "[]".into());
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
        let done_ids: HashSet<String> = prior_results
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
            let item_trace = deterministic_item_trace(&batch_id, &custom_id);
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
        let Ok(parsed_req) = serde_json::from_str::<Value>(&raw_requests) else {
            app.store
                .update_batch_progress(&batch_id, "failed", 0, 1, None, true);
            continue;
        };
        // Support both legacy array storage and structured envelope preserving region/localOnly.
        let (items, saved_region, saved_local_only) = if let Some(arr) = parsed_req.as_array() {
            (arr.clone(), None, app.local_only)
        } else if let Some(arr) = parsed_req["items"].as_array() {
            (
                arr.clone(),
                parsed_req["region"].as_str().map(str::to_owned),
                parsed_req["localOnly"].as_bool().unwrap_or(app.local_only) || app.local_only,
            )
        } else {
            app.store
                .update_batch_progress(&batch_id, "failed", 0, 1, None, true);
            continue;
        };

        let prior_results: Vec<Value> = raw_results
            .as_deref()
            .and_then(|s| serde_json::from_str::<Vec<Value>>(s).ok())
            .unwrap_or_default();
        let customer_opt = (owner != "__operator__").then_some(owner);
        let offer = customer_opt
            .as_deref()
            .and_then(|c| snapshot.rules.get(c))
            .and_then(|a| a.models.get(&model_id))
            .cloned();

        // Fail closed: never resume a customer batch unbilled if the customer/model offer was revoked.
        if customer_opt.is_some() && offer.is_none() {
            let encoded = serde_json::to_string(&prior_results).ok();
            let comp = prior_results
                .iter()
                .filter(|r| {
                    r["status_code"]
                        .as_u64()
                        .is_some_and(|s| (200..300).contains(&s))
                })
                .count();
            app.store.update_batch_progress(
                &batch_id,
                "failed",
                comp,
                items.len().saturating_sub(comp),
                encoded.as_deref(),
                true,
            );
            continue;
        }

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
        spawn_batch_worker(
            Arc::clone(app),
            batch_id,
            customer_opt,
            model_id,
            normalized,
            prior_results,
            offer,
            saved_region,
            saved_local_only,
        );
    }
}
