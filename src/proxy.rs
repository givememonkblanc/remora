use super::{
    App, Route, Sink, error,
    meter::Meter,
    response,
    runtime::remaining_context,
    slots::{Permit, Rejection},
};
use crate::store::{Receipt, confirm};
use axum::{
    body::{Body, Bytes},
    response::Response,
};
use futures_util::stream;
use serde_json::{Value, json};
use std::{
    io,
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

struct Attempt {
    route: Arc<Route>,
    sink: Option<Sink>,
    trace: Uuid,
    request_id: Uuid,
    alias: String,
    number: usize,
    sequence: usize,
    reviewer: bool,
    generation_ms: Option<u64>,
    start: Instant,
    at: u64,
    sent: Instant,
    available: usize,
    meter: Meter,
    permit: Option<Permit>,
    settled: bool,
    quality_retry: bool,
    charge: Option<Arc<crate::store::Charge>>,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        if !self.settled {
            drop(self.settle(499, "cancelled", self.reviewer));
            self.report(499, "cancelled", self.reviewer);
        }
    }
}

impl Attempt {
    async fn finish(
        &mut self,
        http: u16,
        result: &'static str,
        retry: bool,
    ) -> crate::rules::Check<()> {
        let committed = confirm(self.settle(http, result, retry)).await;
        match committed {
            Ok(()) => self.report(http, result, retry),
            Err((status, code)) => self.report(status, code, false),
        }
        committed
    }
    fn settle(&mut self, http: u16, result: &'static str, retry: bool) -> Option<Receipt> {
        self.settled = true;
        let model = &self.route.model;
        let meter = &self.meter;
        let cost = meter.estimated_cost(model);
        let attempt_ms = self
            .generation_ms
            .unwrap_or_else(|| self.sent.elapsed().as_millis() as u64);
        let mut counters = self.route.counters.lock().unwrap();
        if self.reviewer {
            counters.semantic_reviews += 1;
            counters.semantic_disagreements += u64::from(result == "review_fail");
            counters.semantic_unresolved +=
                u64::from(!matches!(result, "review_pass" | "review_fail"));
        }
        if meter.verification.is_some()
            && (result == "ok" || result.starts_with("quality_") || result == "blocked_response")
        {
            counters.quality_checked += 1;
            counters.quality_rejected += u64::from(result != "ok");
            counters.quality_retries += u64::from(retry);
        }
        if self.quality_retry {
            counters.quality_retry_ms += attempt_ms;
            counters.quality_recovered += u64::from(result == "ok" && meter.result() == "ok");
        }
        match result {
            "ok" | "review_pass" | "review_fail" | "review_unknown" => counters.completed += 1,
            "cancelled" => counters.cancelled += 1,
            "generation_timeout" => counters.timed_out += 1,
            "context_length_exceeded" | "tokenizer_unavailable" => counters.rejected += 1,
            _ if self.permit.is_none() && self.generation_ms.is_none() => counters.rejected += 1,
            _ => counters.failed += 1,
        }
        counters.attempt_ms += attempt_ms;
        counters.fallback_attempts += u64::from(!self.reviewer && self.number > 1);
        if let Some(first) = meter.first_ms {
            counters.first_token_samples += 1;
            counters.first_token_ms += first;
        }
        if let (Some(input), Some(output)) = (meter.input, meter.output) {
            counters.input_tokens = counters.input_tokens.saturating_add(input);
            counters.output_tokens = counters.output_tokens.saturating_add(output);
            counters.usage_reported += 1;
        } else if http == 200 {
            counters.usage_missing += 1;
        }
        if let Some(cost) = cost {
            counters.priced_requests += 1;
            *counters.estimated_micro_usd.get_or_insert(0.) += cost;
        }
        drop(counters);
        self.permit.take();
        let outcome = if result == "ok" {
            meter.result()
        } else {
            result
        };
        // A contract miss is not a provider outage. Do not demote the model for other requests.
        if !result.starts_with("quality_")
            && result != "blocked_response"
            && (self.reviewer || !result.starts_with("review_"))
        {
            self.route.health.lock().unwrap().record(
                attempt_ms,
                matches!(
                    outcome,
                    "ok" | "review_pass" | "review_fail" | "review_unknown"
                ),
                http,
            );
        }
        self.charge.as_ref().map(|charge| {
            charge.record(crate::store::Entry {
                number: self.sequence,
                route: &model.id,
                supplier: model.provider_id(),
                status: http,
                outcome,
                billable: outcome == "ok"
                    || (result == "ok"
                        && meter.finish == Some("length")
                        && meter.first_ms.is_some())
                    || (http == 499 && meter.output.unwrap_or(0) > 0),
                input: meter.input,
                output: meter.output,
                buy: crate::rules::Rates::purchase(model),
                retry,
            })
        })
    }
    fn report(&self, http: u16, result: &str, retry: bool) {
        let model = &self.route.model;
        let meter = &self.meter;
        let cost = meter.estimated_cost(model);
        let attempt_ms = self
            .generation_ms
            .unwrap_or_else(|| self.sent.elapsed().as_millis() as u64);
        let ms = self.start.elapsed().as_millis() as u64;
        if !retry {
            self.route.console.record(crate::console::Record {
                at: crate::console::now(),
                model: self.route.index,
                trace: self.trace,
                http,
                success: result == "ok" && meter.result() == "ok",
                ms,
                tokens: meter
                    .input
                    .zip(meter.output)
                    .map(|(i, o)| i.saturating_add(o)),
                cost,
                fallback: self.number > 1,
            });
        }
        let Some(sink) = &self.sink else {
            return;
        };
        let mut event = json!({"trace":self.trace.to_string(),"requestId":self.request_id.to_string(),
            "at":self.at,"outcome":if result=="ok"{meter.result()}else{result},"alias":self.alias,"model":model.wire(),
            "provider":model.provider_id(),"attempt":self.sequence,"http":http,
            "result":result,"attemptMs":attempt_ms,"elapsedMs":ms,"input":meter.input,"output":meter.output,
            "estimatedMicroUsd":cost});
        if let Some(charge) = &self.charge {
            event["ruleVersion"] = json!(charge.version);
        }
        if meter.verification.is_some() {
            event["qualityRetry"] = json!(self.quality_retry);
        }
        if let Some(runtime) = &model.runtime {
            event["runtime"] = json!(runtime);
        }
        if let Some(region) = &model.region {
            event["region"] = json!(region);
        }
        if let Some(id) = &model.allocation {
            event["allocation"] = json!(id);
        }
        sink(event);
        if !retry {
            let mut sample = json!({"trace":self.trace.to_string(),"phase":"model","at":self.at,"ms":ms,
                "model":self.alias,"http":http,"result":if result=="ok"{meter.result()}else{result},
                "firstMs":meter.first_ms,"finish":meter.finish,"calls":meter.calls.len(),
                "available":self.available,"input":meter.input,"output":meter.output});
            sample.as_object_mut().unwrap().retain(|_, v| !v.is_null());
            sink(sample);
        }
    }
}

struct Failure(u16, &'static str, bool);

fn retry_delay(value: &str, now: SystemTime) -> Option<u64> {
    let value = value.trim();
    if value.bytes().all(|c| c.is_ascii_digit()) {
        return value.parse::<u64>().ok().filter(|n| *n > 0);
    }
    let delay = httpdate::parse_http_date(value)
        .ok()?
        .duration_since(now)
        .ok()?;
    (!delay.is_zero()).then(|| delay.as_secs() + u64::from(delay.subsec_nanos() > 0))
}

fn needs_openai_completion_tokens(m: &crate::config::Model, body: &Value) -> bool {
    if !m
        .provider
        .as_deref()
        .is_some_and(|p| p.eq_ignore_ascii_case("openai"))
    {
        return false;
    }
    let id = m.wire();
    (id.starts_with("gpt-5")
        || id.starts_with("o1")
        || id.starts_with("o3")
        || id.starts_with("o4"))
        && body.get("max_tokens").is_some()
        && body.get("max_completion_tokens").is_none()
}

// Normalize provider-specific wire quirks on cross-provider aliases without mutating the caller body.
fn adapt_provider_wire(m: &crate::config::Model, body: &Value) -> Option<Value> {
    if m.provider
        .as_deref()
        .is_some_and(|p| p.eq_ignore_ascii_case("gemini"))
        && needs_gemini_thought_signature(body)
    {
        let mut wire = body.clone();
        ensure_gemini_thought_signatures(&mut wire);
        return Some(wire);
    }
    if needs_openai_completion_tokens(m, body) {
        let mut wire = body.clone();
        if let Some(obj) = wire.as_object_mut()
            && let Some(val) = obj.remove("max_tokens")
        {
            obj.insert("max_completion_tokens".into(), val);
        }
        return Some(wire);
    }
    None
}

fn needs_gemini_thought_signature(body: &Value) -> bool {
    body["messages"].as_array().is_some_and(|msgs| {
        msgs.iter().any(|m| {
            m["role"] == "assistant"
                && m["tool_calls"].as_array().is_some_and(|calls| {
                    calls.iter().any(|c| {
                        c.as_object()
                            .is_some_and(|o| !o.contains_key("extra_content"))
                    })
                })
        })
    })
}

fn ensure_gemini_thought_signatures(body: &mut Value) {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for msg in messages {
        if msg["role"] != "assistant" {
            continue;
        }
        let Some(calls) = msg.get_mut("tool_calls").and_then(Value::as_array_mut) else {
            continue;
        };
        for call in calls {
            if let Some(obj) = call.as_object_mut()
                && !obj.contains_key("extra_content")
            {
                obj.insert(
                    "extra_content".into(),
                    json!({"google": {"thought_signature": "skip_thought_signature_validator"}}),
                );
            }
        }
    }
}

fn transport(err: reqwest::Error) -> Failure {
    if err.is_timeout() {
        Failure(504, "generation_timeout", false)
    } else {
        Failure(502, "engine_unavailable", false)
    }
}

async fn context_cap(
    client: &reqwest::Client,
    model: &crate::config::Model,
    body: &Value,
) -> Result<Option<u64>, Failure> {
    let Some(window) = model.context_window else {
        return Ok(None);
    };
    let output = match (&body["max_tokens"], &body["max_completion_tokens"]) {
        (Value::Null, Value::Null) => None,
        (value, Value::Null) | (Value::Null, value) => Some(
            value
                .as_u64()
                .filter(|n| *n > 0)
                .ok_or(Failure(400, "invalid_token_limit", false))?,
        ),
        _ => return Err(Failure(400, "invalid_token_limit", false)),
    };
    if output.is_some_and(|n| n > window) {
        return Err(Failure(400, "context_length_exceeded", true));
    }
    let remaining = remaining_context(client, model, body, window)
        .await
        .ok_or(Failure(503, "tokenizer_unavailable", true))?;
    if output.unwrap_or(1) > remaining {
        return Err(Failure(400, "context_length_exceeded", true));
    }
    Ok(output.is_none().then_some(remaining))
}

async fn send(
    app: &App,
    attempt: &mut Attempt,
    body: &mut Value,
    local_only: bool,
) -> Result<reqwest::Response, Failure> {
    let route = &attempt.route;
    route.counters.lock().unwrap().received += 1;
    let m = &route.model;
    if !route.running()
        || (m.worker()
            && route.pool.available()
            && route.probe.inspect(&app.client, m).await["ready"] != true)
    {
        return Err(Failure(503, "runtime_unavailable", true));
    }
    let queued = Instant::now();
    let permit = route.pool.enter(m).await;
    route.counters.lock().unwrap().wait_ms += queued.elapsed().as_millis() as u64;
    attempt.permit = Some(permit.map_err(|reason| match reason {
        Rejection::Full => Failure(429, "queue_full", true),
        Rejection::Expired => Failure(429, "queue_expired", true),
        Rejection::Unavailable => Failure(503, "allocation_unavailable", true),
    })?);
    if !route.running() {
        return Err(Failure(503, "engine_unavailable", true));
    }
    // Another in-flight request may have been rate limited while this one queued.
    if route.health.lock().unwrap().retry_after().is_some() {
        return Err(Failure(429, "provider_cooldown", true));
    }
    let cap = context_cap(&app.client, m, body).await?;
    if !route.pool.available() {
        return Err(Failure(503, "allocation_unavailable", true));
    }
    if body["model"] != m.wire() {
        body["model"] = Value::String(m.wire().to_owned());
    }
    let mut request = route
        .upstream
        .try_clone()
        .ok_or(Failure(502, "engine_unavailable", false))?
        .header("x-trace-id", attempt.trace.to_string());
    if m.engine() == "manta-serve" {
        request = request
            .header("x-remora-fixed-model", "true")
            .header("x-remora-request-id", attempt.request_id.to_string());
        if let Some(region) = &m.region {
            request = request.header("x-remora-region", region);
        }
        if local_only {
            request = request.header("x-remora-local-only", "true");
        }
    }
    if m.is_anthropic_api() {
        let wire = crate::anthropic::openai_to_anthropic_request(m.wire(), body);
        request = request.json(&wire);
    } else if let Some(limit) = cap {
        // Keep this worker's inferred output cap out of subsequent attempts.
        body["max_tokens"] = json!(limit);
        request = request.json(body);
        body.as_object_mut().unwrap().remove("max_tokens");
    } else if let Some(wire) = adapt_provider_wire(m, body) {
        request = request.json(&wire);
    } else {
        request = request.json(body);
    }
    let upstream = request.send().await.map_err(transport)?;
    let status = upstream.status().as_u16();
    if !upstream.status().is_success() {
        let header = |name: &str| upstream.headers().get(name).and_then(|v| v.to_str().ok());
        if m.engine() == "manta-serve"
            && status == 400
            && header("x-remora-fallback") == Some("context")
        {
            return Err(Failure(400, "context_length_exceeded", true));
        }
        if m.allocation.is_some()
            && status == 503
            && header("x-remora-allocation-state") == Some("unavailable")
        {
            route.pool.disable();
        }
        if matches!(status, 429 | 503)
            && let Some(seconds) =
                header("retry-after").and_then(|s| retry_delay(s, SystemTime::now()))
        {
            route.health.lock().unwrap().pause(seconds);
        }
        let retry =
            matches!(status, 429 | 502 | 503 | 504) && header("x-remora-fallback") != Some("stop");
        return Err(Failure(
            if status < 400 { 502 } else { status },
            "upstream_error",
            retry,
        ));
    }
    let expected = if body["stream"] == true {
        "text/event-stream"
    } else {
        "application/json"
    };
    let content_type = upstream
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if !content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .eq_ignore_ascii_case(expected)
    {
        return Err(Failure(502, "unexpected_response_type", false));
    }
    Ok(upstream)
}

async fn complete(upstream: reqwest::Response, attempt: &mut Attempt) -> Result<Body, Failure> {
    let bytes = upstream.bytes().await.map_err(transport)?;
    let raw_data = serde_json::from_slice::<Value>(&bytes)
        .map_err(|_| Failure(502, "invalid_response", false))?;
    if attempt.route.model.is_anthropic_api() {
        let openai = crate::anthropic::anthropic_json_to_openai(&raw_data)
            .map_err(|_| Failure(502, "invalid_response", false))?;
        attempt
            .meter
            .observe(&openai, attempt.start)
            .map_err(|_| Failure(502, "invalid_response", false))?;
        return Ok(Body::from(openai.to_string()));
    }
    attempt
        .meter
        .observe(&raw_data, attempt.start)
        .map_err(|_| Failure(502, "invalid_response", false))?;
    Ok(Body::from(bytes))
}

// Write review usage before closing the generation. It is a supplier cost only,
// never a second customer charge or a recursively verified generation.
async fn review(
    app: &App,
    answer: &mut Attempt,
    judge: &Arc<Route>,
    mut body: Value,
    local_only: bool,
) -> Result<bool, Failure> {
    let structured = body.get("response_format").is_some();
    let mut check = Attempt {
        route: judge.clone(),
        sink: answer.sink.clone(),
        trace: answer.trace,
        request_id: answer.request_id,
        alias: answer.alias.clone(),
        number: answer.number,
        sequence: answer.sequence,
        reviewer: true,
        generation_ms: None,
        start: answer.start,
        at: answer.at,
        sent: Instant::now(),
        available: 0,
        meter: Meter::for_provider(judge.model.provider.as_deref()),
        permit: None,
        settled: false,
        quality_retry: false,
        charge: answer.charge.clone(),
    };
    answer.sequence += 1;
    let evaluation = async {
        let mut res = send(app, &mut check, &mut body, local_only).await?;
        let mut raw = Vec::new();
        while let Some(bytes) = res.chunk().await.map_err(transport)? {
            if raw.len() + bytes.len() > 64 * 1024 {
                return Err(Failure(502, "review_invalid", false));
            }
            raw.extend_from_slice(&bytes);
        }
        let data =
            serde_json::from_slice(&raw).map_err(|_| Failure(502, "review_invalid", false))?;
        check
            .meter
            .observe(&data, check.sent)
            .map_err(|_| Failure(502, "review_invalid", false))?;
        let candidate = structured.then(|| answer.meter.verification.as_ref().unwrap().candidate());
        Ok(crate::quality::verdict(&data, candidate))
    };
    let (http, result) =
        match tokio::time::timeout(std::time::Duration::from_secs(15), evaluation).await {
            Ok(Ok("review_invalid")) => (502, "review_invalid"),
            Ok(Ok(decision)) => (200, decision),
            Ok(Err(Failure(status, code, _))) => (status, code),
            Err(_) => (504, "generation_timeout"),
        };
    check
        .finish(http, result, true)
        .await
        .map_err(|(s, c)| Failure(s, c, false))?;
    match result {
        "review_pass" => Ok(true),
        "review_fail" => Ok(false),
        "review_unknown" => Err(Failure(502, "quality_uncertain", false)),
        _ => Err(Failure(502, "review_unavailable", false)),
    }
}

async fn guarded(
    app: &App,
    verification: &crate::rules::Verification,
    local_only: bool,
    mut upstream: reqwest::Response,
    attempt: &mut Attempt,
    request: &Value,
) -> Result<Body, Failure> {
    // No bytes may reach a caller until every tool delta and the finish reason have been checked.
    let mut raw = Vec::new();
    while let Some(bytes) = upstream.chunk().await.map_err(transport)? {
        if raw.len() + bytes.len() > 2_000_000 {
            return Err(Failure(502, "verification_limit", false));
        }
        raw.extend_from_slice(&bytes);
    }
    let meter = &mut attempt.meter;
    meter.verification = Some(Default::default());
    let invalid = |_| Failure(502, "invalid_response", false);
    if request["stream"] == true {
        meter.feed(&raw, attempt.start).map_err(invalid)?;
        meter.feed(b"\n", attempt.start).map_err(invalid)?;
        if !meter.done {
            return Err(Failure(502, "interrupted", false));
        }
    } else {
        let data =
            serde_json::from_slice(&raw).map_err(|_| Failure(502, "invalid_response", false))?;
        meter.observe(&data, attempt.start).map_err(invalid)?;
    }
    let output = meter.verification.as_ref().unwrap();
    output
        .verify(request)
        .map_err(|code| Failure(502, code, false))?;
    if let Some(mut payload) = output
        .review_request(
            request,
            verification.expected.as_ref(),
            verification.judge.is_some(),
        )
        .map_err(|code| Failure(502, code, false))?
    {
        let judge = verification.judge.as_ref().unwrap();
        let single_text = request["messages"].as_array().is_some_and(|m| m.len() == 1)
            && request.get("tools").is_none()
            && request.get("tool_choice").is_none()
            && request.get("response_format").is_none();
        // The contract has already been checked locally. Only a trusted caller can be authoritative.
        if single_text
            && verification.trust_answers
            && matches!(
                &verification.expected,
                Some(crate::quality::Expected::Answer { .. })
            )
        {
            judge.counters.lock().unwrap().semantic_local += 1;
            return Ok(Body::from(raw));
        }
        if verification.structured {
            crate::quality::structured_request(&mut payload);
        }
        let slot = if single_text
            && verification.selective
            && let Some(charge) = &attempt.charge
        {
            app.reviews.slot(
                (
                    &charge.customer,
                    charge.version,
                    &attempt.alias,
                    &attempt.route.model.id,
                    &judge.model.id,
                ),
                &payload,
            )
        } else {
            Default::default()
        };
        attempt.generation_ms = Some(attempt.sent.elapsed().as_millis() as u64);
        // The judge may share an allocation with the generator.
        attempt.permit.take();
        let mut reused = true;
        // Bound the queue too when several identical reviews fail in succession.
        let verdict = tokio::time::timeout(
            std::time::Duration::from_secs(16),
            slot.get_or_try_init(|| {
                reused = false;
                review(app, attempt, judge, payload, local_only)
            }),
        )
        .await
        .map_err(|_| Failure(504, "review_unavailable", false))??;
        if reused {
            judge.counters.lock().unwrap().semantic_reused += 1;
        }
        if !verdict {
            return Err(Failure(502, "quality_semantic", false));
        }
    }
    Ok(Body::from(raw))
}

fn streaming(upstream: reqwest::Response, attempt: Attempt) -> Body {
    let anthropic_conv = attempt.route.model.is_anthropic_api().then(|| {
        crate::anthropic::AnthropicToOpenAiSse::new(attempt.route.model.wire().to_owned())
    });
    let chunks = stream::try_unfold(
        (upstream, attempt, Vec::<u8>::new(), anthropic_conv),
        |(mut upstream, mut attempt, mut held, mut conv)| async move {
            if attempt.settled {
                return Ok(None);
            }
            let result = loop {
                match upstream.chunk().await {
                    Ok(Some(raw_bytes)) => {
                        let bytes = match conv.as_mut() {
                            Some(c) => c.feed(&raw_bytes),
                            None => raw_bytes,
                        };
                        if bytes.is_empty() {
                            continue;
                        }
                        if attempt.meter.feed(&bytes, attempt.start).is_err() {
                            break "interrupted";
                        }
                        if attempt.charge.is_none() {
                            return Ok(Some((bytes, (upstream, attempt, held, conv))));
                        }
                        // A DONE line can straddle chunks. Keep partial lines and the terminal
                        // chunk private until the complete stream and its settlement are verified.
                        held.extend_from_slice(&bytes);
                        if attempt.meter.done {
                            if held.len() > 2_000_000 {
                                break "interrupted";
                            }
                            continue;
                        }
                        if let Some(last) = bytes.iter().rposition(|b| *b == b'\n') {
                            let tail = held.split_off(held.len() - bytes.len() + last + 1);
                            return Ok(Some((Bytes::from(held), (upstream, attempt, tail, conv))));
                        }
                    }
                    Ok(None) => {
                        if let Some(c) = conv.as_mut() {
                            let tail = c.finish();
                            if !tail.is_empty() {
                                if attempt.meter.feed(&tail, attempt.start).is_err() {
                                    break "interrupted";
                                }
                                held.extend_from_slice(&tail);
                            }
                        }
                        if attempt.meter.feed(b"\n", attempt.start).is_err() || !attempt.meter.done
                        {
                            break "interrupted";
                        }
                        attempt
                            .finish(200, "ok", false)
                            .await
                            .map_err(|_| io::Error::other("ledger unavailable"))?;
                        if held.is_empty() {
                            return Ok(None);
                        }
                        return Ok(Some((
                            Bytes::from(held),
                            (upstream, attempt, Vec::new(), conv),
                        )));
                    }
                    Err(e) if e.is_timeout() => break "generation_timeout",
                    Err(_) => break "interrupted",
                }
            };
            let _ = attempt.finish(200, result, false).await;
            Err(io::Error::other("stream interrupted"))
        },
    );
    Body::from_stream(chunks)
}

pub(super) async fn dispatch(
    app: &App,
    plan: crate::rules::Plan,
    mut body: Value,
    trace: Uuid,
    request_id: Uuid,
    charge: Option<Arc<crate::store::Charge>>,
) -> Response {
    let alias = body["model"].as_str().unwrap().to_owned();
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let start = Instant::now();
    let mut targets = plan.targets.into_iter();
    let mut next = targets.next();
    let mut quality_retry = false;
    let mut sequence = 1;
    for index in 0..2 {
        let Some(route) = next.take() else { break };
        let m = &route.model;
        let log = request_id != trace
            || !app.serving
            || app.catalog().aliases.contains_key(&alias)
            || m.provider.is_some()
            || m.input_micro_usd.is_some()
            || m.output_micro_usd.is_some();
        let meter = Meter::for_provider(m.provider.as_deref());
        let mut attempt = Attempt {
            route,
            sink: log.then(|| app.sink.clone()),
            trace,
            request_id,
            alias: alias.clone(),
            number: index + 1,
            sequence,
            reviewer: false,
            generation_ms: None,
            start,
            at,
            sent: Instant::now(),
            available: body["tools"].as_array().map_or(0, Vec::len),
            meter,
            permit: None,
            settled: false,
            quality_retry,
            charge: charge.clone(),
        };
        let result = match send(app, &mut attempt, &mut body, plan.local_only).await {
            Ok(upstream) if plan.verification.is_some() => {
                guarded(
                    app,
                    plan.verification.as_ref().unwrap(),
                    plan.local_only,
                    upstream,
                    &mut attempt,
                    &body,
                )
                .await
            }
            Ok(upstream) if body["stream"] == true => {
                return response(
                    200,
                    streaming(upstream, attempt),
                    "text/event-stream",
                    Some(trace),
                );
            }
            Ok(upstream) => complete(upstream, &mut attempt).await,
            Err(failure) => Err(failure),
        };
        match result {
            Ok(body) => {
                if let Err((status, code)) = attempt.finish(200, "ok", false).await {
                    return error(status, code, Some(trace), false);
                }
                let content_type = if attempt.meter.done {
                    "text/event-stream"
                } else {
                    "application/json"
                };
                return response(200, body, content_type, Some(trace));
            }
            Err(Failure(status, code, eligible)) => {
                if index == 0 {
                    if code.starts_with("quality_") {
                        next = plan.verification.as_ref().and_then(|v| v.retry.clone());
                        quality_retry = next.is_some();
                    } else if eligible {
                        next = targets.next();
                    }
                }
                let retry = next.is_some();
                sequence = attempt.sequence + 1;
                if let Err((status, code)) = attempt.finish(status, code, retry).await {
                    return error(status, code, Some(trace), false);
                }
                if !retry {
                    let mut res = error(status, code, Some(trace), eligible);
                    if matches!(status, 429 | 503)
                        && let Some(seconds) = attempt.route.health.lock().unwrap().retry_after()
                    {
                        res.headers_mut().insert("retry-after", seconds.into());
                    }
                    return res;
                }
            }
        }
    }
    error(503, "runtime_unavailable", Some(trace), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_retry_after_seconds_and_dates() {
        let now = UNIX_EPOCH + std::time::Duration::from_millis(500);
        assert_eq!(retry_delay(" 30 ", now), Some(30));
        assert_eq!(retry_delay("Thu, 01 Jan 1970 00:01:00 GMT", now), Some(60));
        for value in [
            "",
            "0",
            "-1",
            "+3",
            "nan",
            "2.5",
            "Thu, 01 Jan 1970 00:00:00 GMT",
        ] {
            assert_eq!(retry_delay(value, now), None);
        }
    }

    #[test]
    fn injects_gemini_thought_signature_only_when_missing() {
        let mut body = json!({
            "messages": [
                {"role": "assistant", "tool_calls": [
                    {"id": "1", "type": "function", "function": {"name": "read_file"}},
                    {"id": "2", "type": "function", "function": {"name": "edit_file"}, "extra_content": {"google": {"thought_signature": "keep"}}}
                ]}
            ]
        });
        assert!(needs_gemini_thought_signature(&body));
        ensure_gemini_thought_signatures(&mut body);
        assert!(!needs_gemini_thought_signature(&body));
        assert_eq!(
            body["messages"][0]["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
            "skip_thought_signature_validator"
        );
        assert_eq!(
            body["messages"][0]["tool_calls"][1]["extra_content"]["google"]["thought_signature"],
            "keep"
        );
    }

    #[test]
    fn rewrites_max_tokens_for_openai_gpt5_aliases() {
        let mut m: crate::config::Model = serde_json::from_value(
            json!({"id": "gpt-5.4", "provider": "openai", "baseUrl": "https://api.openai.com/v1"}),
        )
        .unwrap();
        let body = json!({"model": "gpt-5.4", "max_tokens": 4096, "messages": []});
        let wire = adapt_provider_wire(&m, &body).unwrap();
        assert!(wire.get("max_tokens").is_none());
        assert_eq!(wire["max_completion_tokens"], 4096);
        m.id = "gpt-4.1".into();
        assert!(adapt_provider_wire(&m, &body).is_none());
    }
}
