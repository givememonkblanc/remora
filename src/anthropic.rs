//! Bidirectional Anthropic Messages API (`/v1/messages`) <-> OpenAI Chat Completions
//! translation so Claude Code (inbound) and `api.anthropic.com` (outbound) both work
//! natively through Remora's routing, `compactTools`, and SQLite metering pipeline.

use axum::{
    body::{Body, Bytes},
    response::Response,
};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::io;
use uuid::Uuid;

pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Formats an Anthropic-shaped JSON error response for `/v1/messages` callers.
pub(crate) fn error_response(status: u16, code: &str, trace: Option<Uuid>) -> Response {
    let err_type = match status {
        400 => "invalid_request_error",
        401 => "authentication_error",
        403 => "permission_error",
        404 => "not_found_error",
        429 => "rate_limit_error",
        _ => "api_error",
    };
    let body = json!({
        "type": "error",
        "error": {
            "type": err_type,
            "message": code
        }
    });
    crate::response(
        status,
        Body::from(body.to_string()),
        "application/json",
        trace,
    )
}

fn flatten_text_blocks(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                if let Some(s) = item.as_str() {
                    Some(s)
                } else if item["type"] == "text" {
                    item["text"].as_str()
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Translates an inbound Anthropic `POST /v1/messages` JSON payload into Remora's
/// canonical OpenAI Chat Completions JSON shape.
pub(crate) fn anthropic_to_openai_request(body: &Value) -> crate::rules::Check<Value> {
    let model = body["model"].as_str().ok_or((400, "invalid_request"))?;
    let raw_messages = body["messages"]
        .as_array()
        .filter(|m| !m.is_empty())
        .ok_or((400, "invalid_request"))?;
    if body.get("stream").is_some_and(|v| !v.is_boolean()) {
        return Err((400, "invalid_request"));
    }

    let mut messages = Vec::with_capacity(raw_messages.len() + 1);
    if let Some(sys) = body.get("system") {
        let text = flatten_text_blocks(sys);
        if !text.is_empty() {
            messages.push(json!({"role": "system", "content": text}));
        }
    }

    for msg in raw_messages {
        let role = msg["role"].as_str().ok_or((400, "invalid_request"))?;
        match (&msg["content"], role) {
            (Value::String(text), "user" | "assistant") => {
                messages.push(json!({"role": role, "content": text}));
            }
            (Value::Array(blocks), "user") => {
                let mut text_parts = Vec::new();
                for block in blocks {
                    match block["type"].as_str() {
                        Some("tool_result") => {
                            if !text_parts.is_empty() {
                                messages.push(json!({
                                    "role": "user",
                                    "content": text_parts.join("\n")
                                }));
                                text_parts.clear();
                            }
                            let id = block["tool_use_id"].as_str().unwrap_or_default();
                            let content = flatten_text_blocks(&block["content"]);
                            messages.push(json!({
                                "role": "tool",
                                "tool_call_id": id,
                                "content": content
                            }));
                        }
                        Some("text") => {
                            if let Some(t) = block["text"].as_str() {
                                text_parts.push(t.to_owned());
                            }
                        }
                        _ => {}
                    }
                }
                if !text_parts.is_empty() {
                    messages.push(json!({"role": "user", "content": text_parts.join("\n")}));
                }
            }
            (Value::Array(blocks), "assistant") => {
                let mut text_parts = Vec::new();
                let mut tool_calls = Vec::new();
                for block in blocks {
                    match block["type"].as_str() {
                        Some("text") => {
                            if let Some(t) = block["text"].as_str() {
                                text_parts.push(t.to_owned());
                            }
                        }
                        Some("tool_use") => {
                            let id = block["id"]
                                .as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| format!("call_{}", Uuid::new_v4().simple()));
                            let name = block["name"].as_str().unwrap_or_default();
                            let args = serde_json::to_string(&block["input"])
                                .unwrap_or_else(|_| "{}".to_owned());
                            tool_calls.push(json!({
                                "id": id,
                                "type": "function",
                                "function": {
                                    "name": name,
                                    "arguments": args
                                }
                            }));
                        }
                        _ => {}
                    }
                }
                let mut out = json!({"role": "assistant"});
                if !text_parts.is_empty() {
                    out["content"] = json!(text_parts.join("\n"));
                } else {
                    out["content"] = Value::Null;
                }
                if !tool_calls.is_empty() {
                    out["tool_calls"] = Value::Array(tool_calls);
                }
                messages.push(out);
            }
            _ => return Err((400, "invalid_request")),
        }
    }

    if messages.is_empty() {
        return Err((400, "invalid_request"));
    }

    let mut out = json!({
        "model": model,
        "messages": messages,
        "stream": body.get("stream").and_then(Value::as_bool).unwrap_or(false),
    });
    if let Some(max) = body.get("max_tokens").and_then(Value::as_u64) {
        out["max_tokens"] = json!(max);
    }
    if let Some(temp) = body.get("temperature") {
        out["temperature"] = temp.clone();
    }
    if let Some(top_p) = body.get("top_p") {
        out["top_p"] = top_p.clone();
    }
    if let Some(stops) = body.get("stop_sequences") {
        out["stop"] = stops.clone();
    }
    if let Some(tools) = body.get("tools").and_then(Value::as_array)
        && !tools.is_empty()
    {
        let mapped: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                let name = t["name"].as_str()?;
                let mut func = json!({
                    "name": name,
                    "parameters": t.get("input_schema").cloned().unwrap_or_else(|| json!({"type": "object"}))
                });
                if let Some(desc) = t.get("description").and_then(Value::as_str) {
                    func["description"] = json!(desc);
                }
                Some(json!({"type": "function", "function": func}))
            })
            .collect();
        if !mapped.is_empty() {
            out["tools"] = Value::Array(mapped);
        }
    }
    if let Some(choice) = body.get("tool_choice") {
        match choice["type"].as_str() {
            Some("auto") => out["tool_choice"] = json!("auto"),
            Some("any") => out["tool_choice"] = json!("required"),
            Some("none") => out["tool_choice"] = json!("none"),
            Some("tool") => {
                if let Some(name) = choice["name"].as_str() {
                    out["tool_choice"] = json!({"type": "function", "function": {"name": name}});
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

fn map_finish_to_stop(reason: Option<&str>, has_tools: bool) -> &'static str {
    match reason {
        Some("tool_calls" | "function_call") => "tool_use",
        Some("length") => "max_tokens",
        Some("stop") => {
            if has_tools {
                "tool_use"
            } else {
                "end_turn"
            }
        }
        _ if has_tools => "tool_use",
        _ => "end_turn",
    }
}

/// Translates a non-streaming OpenAI Chat Completions JSON response into an
/// Anthropic Messages API JSON response.
pub(crate) fn openai_json_to_anthropic(body: &Value, requested_model: &str) -> Value {
    let choice = &body["choices"][0];
    let msg = &choice["message"];
    let mut content = Vec::new();
    if let Some(text) = msg["content"].as_str()
        && !text.is_empty()
    {
        content.push(json!({"type": "text", "text": text}));
    }
    let mut has_tools = false;
    if let Some(calls) = msg["tool_calls"].as_array() {
        for call in calls {
            has_tools = true;
            let id = call["id"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("toolu_{}", Uuid::new_v4().simple()));
            let name = call["function"]["name"].as_str().unwrap_or_default();
            let input = call["function"]["arguments"]
                .as_str()
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                .unwrap_or_else(|| json!({}));
            content.push(json!({
                "type": "tool_use",
                "id": id,
                "name": name,
                "input": input
            }));
        }
    }
    let id = body["id"]
        .as_str()
        .map(|s| format!("msg_{}", s.trim_start_matches("chatcmpl-")))
        .unwrap_or_else(|| format!("msg_{}", Uuid::new_v4().simple()));
    let stop_reason = map_finish_to_stop(choice["finish_reason"].as_str(), has_tools);
    let input_tokens = body["usage"]["prompt_tokens"].as_u64().unwrap_or(0);
    let output_tokens = body["usage"]["completion_tokens"].as_u64().unwrap_or(0);
    json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": requested_model,
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": Value::Null,
        "usage": {
            "input_tokens": input_tokens,
            "output_tokens": output_tokens
        }
    })
}

fn sse_event(name: &str, data: &Value) -> String {
    format!("event: {name}\ndata: {data}\n\n")
}

struct OpenAiToAnthropicSse {
    model: String,
    msg_id: String,
    started: bool,
    finished: bool,
    next_block: usize,
    text_block: Option<usize>,
    tool_blocks: std::collections::BTreeMap<usize, usize>,
    has_tools: bool,
    stop_reason: Option<String>,
    input_tokens: u64,
    output_tokens: u64,
    buf: String,
}

impl OpenAiToAnthropicSse {
    fn new(model: String) -> Self {
        Self {
            model,
            msg_id: format!("msg_{}", Uuid::new_v4().simple()),
            started: false,
            finished: false,
            next_block: 0,
            text_block: None,
            tool_blocks: Default::default(),
            has_tools: false,
            stop_reason: None,
            input_tokens: 0,
            output_tokens: 0,
            buf: String::new(),
        }
    }

    fn ensure_started(&mut self, out: &mut String) {
        if self.started {
            return;
        }
        self.started = true;
        out.push_str(&sse_event(
            "message_start",
            &json!({
                "type": "message_start",
                "message": {
                    "id": self.msg_id,
                    "type": "message",
                    "role": "assistant",
                    "model": self.model,
                    "content": [],
                    "stop_reason": Value::Null,
                    "stop_sequence": Value::Null,
                    "usage": {"input_tokens": self.input_tokens, "output_tokens": 0}
                }
            }),
        ));
    }

    fn close_text_block(&mut self, out: &mut String) {
        if let Some(idx) = self.text_block.take() {
            out.push_str(&sse_event(
                "content_block_stop",
                &json!({"type": "content_block_stop", "index": idx}),
            ));
        }
    }

    fn feed(&mut self, chunk: &[u8]) -> String {
        self.buf.push_str(&String::from_utf8_lossy(chunk));
        let mut out = String::new();
        while let Some(pos) = self.buf.find('\n') {
            let line = self.buf[..pos].trim_end_matches('\r').to_owned();
            self.buf.drain(..=pos);
            let Some(payload) = line.strip_prefix("data:") else {
                continue;
            };
            let data = payload.trim();
            if data.is_empty() {
                continue;
            }
            if data == "[DONE]" {
                self.finish(&mut out);
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            if let Some(u) = val.get("usage").filter(|v| v.is_object()) {
                if let Some(i) = u["prompt_tokens"].as_u64() {
                    self.input_tokens = i;
                }
                if let Some(o) = u["completion_tokens"].as_u64() {
                    self.output_tokens = o;
                }
            }
            self.ensure_started(&mut out);
            let Some(choice) = val["choices"].as_array().and_then(|c| c.first()) else {
                continue;
            };
            let delta = &choice["delta"];
            if let Some(text) = delta["content"].as_str()
                && !text.is_empty()
            {
                let idx = match self.text_block {
                    Some(i) => i,
                    None => {
                        let i = self.next_block;
                        self.next_block += 1;
                        self.text_block = Some(i);
                        out.push_str(&sse_event(
                            "content_block_start",
                            &json!({
                                "type": "content_block_start",
                                "index": i,
                                "content_block": {"type": "text", "text": ""}
                            }),
                        ));
                        i
                    }
                };
                out.push_str(&sse_event(
                    "content_block_delta",
                    &json!({
                        "type": "content_block_delta",
                        "index": idx,
                        "delta": {"type": "text_delta", "text": text}
                    }),
                ));
            }
            if let Some(calls) = delta["tool_calls"].as_array() {
                for call in calls {
                    self.has_tools = true;
                    self.close_text_block(&mut out);
                    let tc_idx = call["index"].as_u64().unwrap_or(0) as usize;
                    let block_idx = if let Some(&idx) = self.tool_blocks.get(&tc_idx) {
                        idx
                    } else {
                        let idx = self.next_block;
                        self.next_block += 1;
                        self.tool_blocks.insert(tc_idx, idx);
                        let id = call["id"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("toolu_{}", Uuid::new_v4().simple()));
                        let name = call["function"]["name"].as_str().unwrap_or_default();
                        out.push_str(&sse_event(
                            "content_block_start",
                            &json!({
                                "type": "content_block_start",
                                "index": idx,
                                "content_block": {
                                    "type": "tool_use",
                                    "id": id,
                                    "name": name,
                                    "input": {}
                                }
                            }),
                        ));
                        idx
                    };
                    if let Some(args) = call["function"]["arguments"].as_str()
                        && !args.is_empty()
                    {
                        out.push_str(&sse_event(
                            "content_block_delta",
                            &json!({
                                "type": "content_block_delta",
                                "index": block_idx,
                                "delta": {"type": "input_json_delta", "partial_json": args}
                            }),
                        ));
                    }
                }
            }
            if let Some(reason) = choice["finish_reason"].as_str() {
                self.stop_reason = Some(reason.to_owned());
            }
        }
        out
    }

    fn finish(&mut self, out: &mut String) {
        if self.finished {
            return;
        }
        self.finished = true;
        self.ensure_started(out);
        self.close_text_block(out);
        let open_tools: Vec<usize> = self.tool_blocks.values().copied().collect();
        self.tool_blocks.clear();
        for idx in open_tools {
            out.push_str(&sse_event(
                "content_block_stop",
                &json!({"type": "content_block_stop", "index": idx}),
            ));
        }
        let stop = map_finish_to_stop(self.stop_reason.as_deref(), self.has_tools);
        out.push_str(&sse_event(
            "message_delta",
            &json!({
                "type": "message_delta",
                "delta": {"stop_reason": stop, "stop_sequence": Value::Null},
                "usage": {"output_tokens": self.output_tokens}
            }),
        ));
        out.push_str(&sse_event("message_stop", &json!({"type": "message_stop"})));
    }
}

/// Converts an OpenAI SSE `Body` into an Anthropic Messages SSE `Body` on the fly.
pub(crate) fn openai_sse_to_anthropic_sse(body: Body, requested_model: String) -> Body {
    let stream = body.into_data_stream();
    let state = (stream, OpenAiToAnthropicSse::new(requested_model), false);
    let out = stream::try_unfold(state, |(mut upstream, mut conv, mut done)| async move {
        if done {
            return Ok(None);
        }
        loop {
            match upstream.next().await {
                Some(Ok(bytes)) => {
                    let rendered = conv.feed(&bytes);
                    if !rendered.is_empty() {
                        return Ok(Some((Bytes::from(rendered), (upstream, conv, done))));
                    }
                }
                Some(Err(err)) => return Err(io::Error::other(err.to_string())),
                None => {
                    done = true;
                    let mut tail = String::new();
                    conv.finish(&mut tail);
                    if tail.is_empty() {
                        return Ok(None);
                    }
                    return Ok(Some((Bytes::from(tail), (upstream, conv, done))));
                }
            }
        }
    });
    Body::from_stream(out)
}

/// Translates Remora's canonical OpenAI Chat Completions payload into an outbound
/// Anthropic `POST /v1/messages` request for `api.anthropic.com`.
pub(crate) fn openai_to_anthropic_request(wire_model: &str, body: &Value) -> Value {
    let mut system_parts = Vec::new();
    let mut messages = Vec::new();
    if let Some(raw) = body["messages"].as_array() {
        for msg in raw {
            match msg["role"].as_str() {
                Some("system" | "developer") => {
                    let text = flatten_text_blocks(&msg["content"]);
                    if !text.is_empty() {
                        system_parts.push(text);
                    }
                }
                Some("user") => {
                    let text = flatten_text_blocks(&msg["content"]);
                    messages.push(json!({"role": "user", "content": text}));
                }
                Some("assistant") => {
                    let mut blocks = Vec::new();
                    let text = flatten_text_blocks(&msg["content"]);
                    if !text.is_empty() {
                        blocks.push(json!({"type": "text", "text": text}));
                    }
                    if let Some(calls) = msg["tool_calls"].as_array() {
                        for call in calls {
                            let id = call["id"]
                                .as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| format!("toolu_{}", Uuid::new_v4().simple()));
                            let name = call["function"]["name"].as_str().unwrap_or_default();
                            let input = call["function"]["arguments"]
                                .as_str()
                                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                                .unwrap_or_else(|| json!({}));
                            blocks.push(json!({
                                "type": "tool_use",
                                "id": id,
                                "name": name,
                                "input": input
                            }));
                        }
                    }
                    if !blocks.is_empty() {
                        messages.push(json!({"role": "assistant", "content": blocks}));
                    }
                }
                Some("tool") => {
                    let id = msg["tool_call_id"].as_str().unwrap_or_default();
                    let text = flatten_text_blocks(&msg["content"]);
                    let block = json!({
                        "type": "tool_result",
                        "tool_use_id": id,
                        "content": text
                    });
                    if let Some(last) = messages.last_mut()
                        && last["role"] == "user"
                        && let Some(arr) = last["content"].as_array_mut()
                    {
                        arr.push(block);
                    } else {
                        messages.push(json!({"role": "user", "content": [block]}));
                    }
                }
                _ => {}
            }
        }
    }
    let max_tokens = body
        .get("max_tokens")
        .or_else(|| body.get("max_completion_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(4096);
    let mut out = json!({
        "model": wire_model,
        "max_tokens": max_tokens,
        "messages": messages,
        "stream": body.get("stream").and_then(Value::as_bool).unwrap_or(false),
    });
    if !system_parts.is_empty() {
        out["system"] = json!(system_parts.join("\n\n"));
    }
    if let Some(temp) = body.get("temperature") {
        out["temperature"] = temp.clone();
    }
    if let Some(top_p) = body.get("top_p") {
        out["top_p"] = top_p.clone();
    }
    if let Some(tools) = body.get("tools").and_then(Value::as_array)
        && !tools.is_empty()
    {
        let mapped: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                let func = t.get("function")?;
                let name = func["name"].as_str()?;
                let mut entry = json!({
                    "name": name,
                    "input_schema": func.get("parameters").cloned().unwrap_or_else(|| json!({"type": "object"}))
                });
                if let Some(desc) = func.get("description").and_then(Value::as_str) {
                    entry["description"] = json!(desc);
                }
                Some(entry)
            })
            .collect();
        if !mapped.is_empty() {
            out["tools"] = Value::Array(mapped);
        }
    }
    out
}

/// Translates an outbound Anthropic non-streaming JSON response back into
/// Remora's canonical OpenAI Chat Completions JSON shape for metering & delivery.
pub(crate) fn anthropic_json_to_openai(body: &Value) -> Result<Value, &'static str> {
    let blocks = body["content"].as_array().ok_or("invalid_response")?;
    let mut text = String::new();
    let mut tool_calls = Vec::new();
    for block in blocks {
        match block["type"].as_str() {
            Some("text") => {
                if let Some(t) = block["text"].as_str() {
                    text.push_str(t);
                }
            }
            Some("tool_use") => {
                let id = block["id"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("call_{}", Uuid::new_v4().simple()));
                let name = block["name"].as_str().unwrap_or_default();
                let args =
                    serde_json::to_string(&block["input"]).unwrap_or_else(|_| "{}".to_owned());
                tool_calls.push(json!({
                    "id": id,
                    "type": "function",
                    "function": {"name": name, "arguments": args}
                }));
            }
            _ => {}
        }
    }
    let finish_reason = match body["stop_reason"].as_str() {
        Some("tool_use") => "tool_calls",
        Some("max_tokens") => "length",
        _ => "stop",
    };
    let mut message = json!({
        "role": "assistant",
        "content": if text.is_empty() && !tool_calls.is_empty() { Value::Null } else { json!(text) }
    });
    if !tool_calls.is_empty() {
        message["tool_calls"] = Value::Array(tool_calls);
    }
    let input = body["usage"]["input_tokens"].as_u64().unwrap_or(0);
    let output = body["usage"]["output_tokens"].as_u64().unwrap_or(0);
    let id = body["id"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("chatcmpl-{}", Uuid::new_v4().simple()));
    Ok(json!({
        "id": id,
        "object": "chat.completion",
        "model": body["model"].as_str().unwrap_or("claude"),
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": finish_reason
        }],
        "usage": {
            "prompt_tokens": input,
            "completion_tokens": output,
            "total_tokens": input.saturating_add(output)
        }
    }))
}

/// Stateful translator converting outbound Anthropic SSE bytes into canonical OpenAI SSE bytes
/// so `Meter` and downstream clients handle Anthropic streams uniformly.
pub(crate) struct AnthropicToOpenAiSse {
    id: String,
    model: String,
    input_tokens: u64,
    output_tokens: u64,
    next_tool_index: usize,
    block_to_tool: std::collections::BTreeMap<usize, usize>,
    buf: String,
    done_emitted: bool,
}

impl AnthropicToOpenAiSse {
    pub(crate) fn new(model: String) -> Self {
        Self {
            id: format!("chatcmpl-{}", Uuid::new_v4().simple()),
            model,
            input_tokens: 0,
            output_tokens: 0,
            next_tool_index: 0,
            block_to_tool: Default::default(),
            buf: String::new(),
            done_emitted: false,
        }
    }

    pub(crate) fn feed(&mut self, bytes: &[u8]) -> Bytes {
        self.buf.push_str(&String::from_utf8_lossy(bytes));
        let mut out = String::new();
        while let Some(pos) = self.buf.find('\n') {
            let line = self.buf[..pos].trim_end_matches('\r').to_owned();
            self.buf.drain(..=pos);
            let Some(payload) = line.strip_prefix("data:") else {
                continue;
            };
            let raw = payload.trim();
            let Ok(val) = serde_json::from_str::<Value>(raw) else {
                continue;
            };
            match val["type"].as_str() {
                Some("message_start") => {
                    if let Some(id) = val["message"]["id"].as_str() {
                        self.id = id.to_owned();
                    }
                    if let Some(m) = val["message"]["model"].as_str() {
                        self.model = m.to_owned();
                    }
                    self.input_tokens = val["message"]["usage"]["input_tokens"]
                        .as_u64()
                        .unwrap_or(0);
                }
                Some("content_block_start") => {
                    let block = &val["content_block"];
                    if block["type"] == "tool_use" {
                        let bidx = val["index"].as_u64().unwrap_or(0) as usize;
                        let tidx = self.next_tool_index;
                        self.next_tool_index += 1;
                        self.block_to_tool.insert(bidx, tidx);
                        let chunk = json!({
                            "id": self.id,
                            "object": "chat.completion.chunk",
                            "model": self.model,
                            "choices": [{
                                "index": 0,
                                "delta": {
                                    "role": "assistant",
                                    "tool_calls": [{
                                        "index": tidx,
                                        "id": block["id"].as_str().unwrap_or("call_0"),
                                        "type": "function",
                                        "function": {
                                            "name": block["name"].as_str().unwrap_or(""),
                                            "arguments": ""
                                        }
                                    }]
                                },
                                "finish_reason": Value::Null
                            }]
                        });
                        out.push_str(&format!("data: {chunk}\n\n"));
                    }
                }
                Some("content_block_delta") => {
                    let delta = &val["delta"];
                    match delta["type"].as_str() {
                        Some("text_delta") => {
                            if let Some(text) = delta["text"].as_str() {
                                let chunk = json!({
                                    "id": self.id,
                                    "object": "chat.completion.chunk",
                                    "model": self.model,
                                    "choices": [{
                                        "index": 0,
                                        "delta": {"content": text},
                                        "finish_reason": Value::Null
                                    }]
                                });
                                out.push_str(&format!("data: {chunk}\n\n"));
                            }
                        }
                        Some("input_json_delta") => {
                            let bidx = val["index"].as_u64().unwrap_or(0) as usize;
                            let tidx = self.block_to_tool.get(&bidx).copied().unwrap_or(0);
                            if let Some(partial) = delta["partial_json"].as_str() {
                                let chunk = json!({
                                    "id": self.id,
                                    "object": "chat.completion.chunk",
                                    "model": self.model,
                                    "choices": [{
                                        "index": 0,
                                        "delta": {
                                            "tool_calls": [{
                                                "index": tidx,
                                                "function": {"arguments": partial}
                                            }]
                                        },
                                        "finish_reason": Value::Null
                                    }]
                                });
                                out.push_str(&format!("data: {chunk}\n\n"));
                            }
                        }
                        _ => {}
                    }
                }
                Some("message_delta") => {
                    if let Some(o) = val["usage"]["output_tokens"].as_u64() {
                        self.output_tokens = o;
                    }
                    let finish = match val["delta"]["stop_reason"].as_str() {
                        Some("tool_use") => "tool_calls",
                        Some("max_tokens") => "length",
                        _ => "stop",
                    };
                    let chunk = json!({
                        "id": self.id,
                        "object": "chat.completion.chunk",
                        "model": self.model,
                        "choices": [{
                            "index": 0,
                            "delta": {},
                            "finish_reason": finish
                        }],
                        "usage": {
                            "prompt_tokens": self.input_tokens,
                            "completion_tokens": self.output_tokens,
                            "total_tokens": self.input_tokens.saturating_add(self.output_tokens)
                        }
                    });
                    out.push_str(&format!("data: {chunk}\n\n"));
                }
                Some("message_stop") if !self.done_emitted => {
                    self.done_emitted = true;
                    out.push_str("data: [DONE]\n\n");
                }
                _ => {}
            }
        }
        Bytes::from(out)
    }

    pub(crate) fn finish(&mut self) -> Bytes {
        if self.done_emitted {
            Bytes::new()
        } else {
            self.done_emitted = true;
            Bytes::from_static(b"data: [DONE]\n\n")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_anthropic_tools_and_streaming_sse() {
        let req = json!({
            "model": "claude-sonnet-4-6",
            "max_tokens": 256,
            "system": [{"type": "text", "text": "You are concise."}],
            "messages": [
                {"role": "user", "content": "Read lib.rs"},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "toolu_1", "name": "read_file", "input": {"path": "src/lib.rs"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1", "content": "pub fn ok() {}"}
                ]}
            ],
            "tools": [{
                "name": "read_file",
                "description": "Read a file",
                "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}
            }],
            "stream": true
        });
        let openai = anthropic_to_openai_request(&req).unwrap();
        assert_eq!(openai["messages"][0]["role"], "system");
        assert_eq!(openai["messages"][2]["tool_calls"][0]["id"], "toolu_1");
        assert_eq!(openai["messages"][3]["role"], "tool");
        assert_eq!(openai["tools"][0]["function"]["name"], "read_file");

        let back = openai_to_anthropic_request("claude-sonnet-4-6", &openai);
        assert_eq!(back["system"], "You are concise.");
        assert_eq!(back["tools"][0]["name"], "read_file");
        assert_eq!(back["messages"][2]["content"][0]["type"], "tool_result");

        let mut sse = OpenAiToAnthropicSse::new("claude-sonnet-4-6".into());
        let rendered = sse.feed(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n\
              data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\\\"a\\\"}\"}}]}}]}\n\n\
              data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n\
              data: [DONE]\n\n",
        );
        assert!(rendered.contains("event: message_start"));
        assert!(rendered.contains("text_delta"));
        assert!(rendered.contains("\"type\":\"tool_use\""));
        assert!(rendered.contains("\"stop_reason\":\"tool_use\""));
        assert!(rendered.contains("event: message_stop"));
    }
}
