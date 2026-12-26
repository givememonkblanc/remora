//! OpenAI-compatible `/v1/embeddings` with offer policy enforcement, moderation, and prepaid metering.

use super::check_guard_limits;
use crate::{
    App, error, response,
    rules::{self, Account},
    runtime,
    store::{self, Entry},
};
use axum::{
    body::{Body, to_bytes},
    extract::Request,
    response::Response,
};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

fn estimate_embedding_input_tokens(body: &Value) -> u64 {
    let mut chars: usize = 0;
    let mut token_ids: usize = 0;
    match body.get("input") {
        Some(Value::String(s)) => chars += s.len(),
        Some(Value::Array(arr)) => {
            for item in arr {
                match item {
                    Value::String(s) => chars += s.len(),
                    Value::Number(_) => token_ids += 1,
                    Value::Array(inner) => token_ids += inner.len(),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    let from_chars = (chars / 3).max(usize::from(chars > 0));
    (from_chars + token_ids).max(256) as u64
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
    let offer = account.and_then(|acc| acc.models.get(&model_id));
    if customer.is_some() && offer.is_none() {
        return error(403, "model_not_allowed", Some(trace), false);
    }

    let must_be_local = local_only || offer.is_some_and(|o| o.local_only);
    let candidates: Vec<_> = app
        .candidates(&model_id)
        .into_iter()
        .filter(|r| {
            !r.model.is_anthropic_api()
                && (!must_be_local || r.model.local())
                && app.region_allowed(&r.model, region)
        })
        .collect();
    if candidates.is_empty() {
        return error(404, "unknown_model", Some(trace), false);
    }

    let charge = if let (Some(cust), Some(offer)) = (customer, offer) {
        let snapshot = app.store.snapshot();
        let est_tokens = estimate_embedding_input_tokens(&body);
        let hold = if app.store.prepaid {
            match offer.sale().amount(est_tokens, 0) {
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
        let _permit = match route.pool.enter(&route.model).await {
            Ok(p) => p,
            Err(_) => {
                last_status = 503;
                continue;
            }
        };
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
                        if let Err((s, c)) = store::confirm(Some(ch.record(Entry {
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
                        .await
                            && ok
                        {
                            return error(s, c, Some(trace), false);
                        }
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
