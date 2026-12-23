use crate::config::Model;
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

pub fn needs_tools(body: &Value) -> bool {
    ["tools", "functions"]
        .iter()
        .any(|key| body[*key].as_array().is_some_and(|v| !v.is_empty()))
        || ["function_call", "tool_choice"]
            .iter()
            .any(|key| !body[*key].is_null() && body[*key] != "none")
        || body["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|m| {
                matches!(m["role"].as_str(), Some("function" | "tool"))
                    || !m["function_call"].is_null()
                    || m["tool_calls"]
                        .as_array()
                        .is_some_and(|calls| !calls.is_empty())
            })
        })
}

pub fn authorize(request: RequestBuilder, m: &Model) -> RequestBuilder {
    if m.is_anthropic_api() {
        let req = request.header("anthropic-version", crate::anthropic::ANTHROPIC_VERSION);
        if m.key.is_empty() {
            req
        } else {
            req.header("x-api-key", &m.key)
        }
    } else if m.key.is_empty() {
        request
    } else {
        request.bearer_auth(&m.key)
    }
}

#[derive(Default)]
pub struct Probe(Mutex<Option<(Instant, Value)>>);

async fn probe_json(request: RequestBuilder) -> Option<Value> {
    let response = request.send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json().await.ok()
}

impl Probe {
    pub async fn inspect(&self, client: &Client, m: &Model) -> Value {
        let mut cache = self.0.lock().await;
        if let Some((time, result)) = &*cache
            && time.elapsed() < Duration::from_secs(3)
        {
            return result.clone();
        }
        let get = |url: String| authorize(client.get(url), m).timeout(Duration::from_millis(2500));
        let listed = async {
            let list = probe_json(get(format!("{}/models", m.base_url))).await?;
            Some(
                list["data"]
                    .as_array()?
                    .iter()
                    .any(|item| item["id"] == m.wire()),
            )
        };
        let root = m.base_url.strip_suffix("/v1").unwrap_or(&m.base_url);
        let extra = async {
            match m.engine() {
                "vllm" => get(format!("{root}/health"))
                    .send()
                    .await
                    .ok()
                    .map(|r| json!(r.status().is_success())),
                "ollama" => probe_json(get(format!("{root}/api/ps"))).await,
                _ => None,
            }
        };
        let (listed, extra) = tokio::join!(listed, extra);
        let listed = listed.unwrap_or(false);
        let healthy = extra
            .as_ref()
            .filter(|_| m.engine() == "vllm")
            .and_then(Value::as_bool);
        let models = extra.as_ref().and_then(|data| data["models"].as_array());
        let entry = models.and_then(|models| {
            models
                .iter()
                .find(|item| item["name"] == m.wire() || item["model"] == m.wire())
        });
        let loaded = models.map(|_| entry.is_some());
        let ready = listed
            && (m.engine() != "vllm" || healthy == Some(true))
            && (!m.warm_only.unwrap_or(false) || loaded == Some(true));
        let result = json!({"modelListed":listed,"healthy":healthy,"loaded":loaded,"vramBytes":entry.and_then(|item|item["size_vram"].as_u64()),"ready":ready});
        *cache = Some((Instant::now(), result.clone()));
        result
    }
}

#[derive(serde::Deserialize)]
struct TokenCount {
    count: u64,
    max_model_len: u64,
}

// Only send chat-template inputs, and only to the selected worker.
pub async fn remaining_context(
    client: &Client,
    model: &Model,
    body: &Value,
    window: u64,
) -> Option<u64> {
    let root = model.base_url.strip_suffix("/v1")?;
    let mut input = json!({"model":model.wire()});
    for key in [
        "messages",
        "tools",
        "documents",
        "add_generation_prompt",
        "add_special_tokens",
        "continue_final_message",
        "chat_template",
        "chat_template_kwargs",
        "reasoning_effort",
        "response_format",
        "media_io_kwargs",
        "mm_processor_kwargs",
    ] {
        if let Some(value) = body.get(key) {
            input[key] = value.clone();
        }
    }
    let request = client
        .post(format!("{root}/tokenize"))
        .timeout(Duration::from_millis(2500))
        .json(&input);
    let response = authorize(request, model).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let tokens = response.json::<TokenCount>().await.ok()?;
    if tokens.max_model_len == 0 {
        return None;
    }
    Some(
        window
            .min(tokens.max_model_len)
            .saturating_sub(tokens.count),
    )
}
