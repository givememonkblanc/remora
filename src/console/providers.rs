use super::catalog::escape;
use crate::{
    App,
    adaptive::Arena,
    config::{DataScope, Model, valid_id},
    rules::{Account, Check, Offer, Strategy},
};
use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fmt::Write,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Deserialize)]
pub(super) struct ProviderForm {
    provider: String,
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    model_id: String,
    #[serde(default)]
    flagship: String,
}

fn atomic_write_secret(path: &Path, content: &str) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", Uuid::new_v4().simple()));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp)?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)?;
    Ok(())
}

fn provider_models(
    provider: &str,
    api_key: &str,
    key_file: Option<PathBuf>,
    custom_url: &str,
    custom_model: &str,
) -> Check<Vec<Model>> {
    let make = |id: &str,
                prov: &str,
                base_url: &str,
                in_usd: f64,
                out_usd: f64,
                scope: DataScope,
                runtime: Option<&str>| Model {
        id: id.into(),
        provider: Some(prov.into()),
        region: Some(if scope == DataScope::Local {
            "kr".into()
        } else {
            "us".into()
        }),
        upstream_model: Some(id.into()),
        runtime: runtime.map(str::to_owned),
        data_scope: Some(scope),
        context_window: None,
        tools: Some(true),
        streaming: Some(true),
        warm_only: None,
        input_micro_usd: Some(in_usd),
        output_micro_usd: Some(out_usd),
        base_url: base_url.into(),
        key_file: key_file.clone(),
        key: api_key.into(),
        parallel: if scope == DataScope::Local { 2 } else { 8 },
        queue: 16,
        queue_ms: 15_000,
        timeout_ms: 180_000,
        allocation: None,
        gguf: None,
        port: None,
        threads: None,
        context: None,
    };
    match provider {
        "openai" => Ok(vec![make(
            "gpt-5.4",
            "openai",
            "https://api.openai.com/v1",
            2.5,
            15.0,
            DataScope::External,
            None,
        )]),
        "gemini" => Ok(vec![
            make(
                "gemini-3.5-flash-lite",
                "gemini",
                "https://generativelanguage.googleapis.com/v1beta/openai",
                0.25,
                1.5,
                DataScope::External,
                None,
            ),
            make(
                "gemini-4-neon",
                "gemini",
                "https://generativelanguage.googleapis.com/v1beta/openai",
                3.0,
                15.0,
                DataScope::External,
                None,
            ),
        ]),
        "anthropic" => Ok(vec![
            make(
                "claude-haiku-4-5",
                "anthropic",
                "https://api.anthropic.com/v1",
                1.0,
                5.0,
                DataScope::External,
                Some("anthropic"),
            ),
            make(
                "claude-sonnet-4-6",
                "anthropic",
                "https://api.anthropic.com/v1",
                3.0,
                15.0,
                DataScope::External,
                Some("anthropic"),
            ),
        ]),
        "deepseek" => Ok(vec![make(
            "deepseek-chat",
            "deepseek",
            "https://api.deepseek.com/v1",
            0.28,
            0.42,
            DataScope::External,
            None,
        )]),
        "openrouter" => {
            let model_id = if custom_model.trim().is_empty() {
                "anthropic/claude-sonnet-4.6"
            } else {
                custom_model.trim()
            };
            if !valid_id(model_id) {
                return Err((400, "invalid_model_id"));
            }
            Ok(vec![make(
                model_id,
                "openrouter",
                "https://openrouter.ai/api/v1",
                3.0,
                15.0,
                DataScope::External,
                None,
            )])
        }
        "ollama" => {
            let model_id = custom_model.trim();
            if !valid_id(model_id) {
                return Err((400, "invalid_model_id"));
            }
            let raw_url = if custom_url.trim().is_empty() {
                "http://127.0.0.1:11434/v1"
            } else {
                custom_url.trim()
            };
            let url = Url::parse(raw_url).map_err(|_| (400, "invalid_endpoint"))?;
            let local = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
            if !((url.scheme() == "https" || (local && url.scheme() == "http"))
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none())
            {
                return Err((400, "invalid_endpoint"));
            }
            let base = url.as_str().trim_end_matches('/');
            if !base.ends_with("/v1") {
                return Err((400, "invalid_endpoint"));
            }
            Ok(vec![make(
                model_id,
                "ollama",
                base,
                0.0,
                0.0,
                DataScope::Local,
                Some("ollama"),
            )])
        }
        _ => Err((400, "invalid_provider")),
    }
}

fn model_json(m: &Model) -> Value {
    let mut obj = json!({
        "id": m.id,
        "provider": m.provider,
        "region": m.region,
        "upstreamModel": m.upstream_model,
        "dataScope": m.data_scope,
        "tools": m.tools,
        "streaming": m.streaming,
        "inputMicroUsd": m.input_micro_usd,
        "outputMicroUsd": m.output_micro_usd,
        "baseUrl": m.base_url,
        "parallel": m.parallel,
        "queue": m.queue,
        "queueMs": m.queue_ms,
        "timeoutMs": m.timeout_ms,
    });
    if let Some(rt) = &m.runtime {
        obj["runtime"] = json!(rt);
    }
    if let Some(kf) = &m.key_file {
        obj["keyFile"] = json!(kf.display().to_string());
    }
    obj
}

fn is_flagship(id: &str) -> bool {
    matches!(
        id,
        "gpt-5.4" | "gemini-4-neon" | "claude-sonnet-4-6" | "anthropic/claude-sonnet-4.6"
    )
}

fn is_cheap_tier(m: &Model) -> bool {
    m.local() || m.input_micro_usd.is_some_and(|v| v <= 1.0)
}

fn build_gate_targets(models: &[Model], preferred_flagship: &str) -> Vec<String> {
    let mut local_ids = Vec::new();
    let mut cheap_ids = Vec::new();
    let mut flagship_ids = Vec::new();
    for m in models {
        if !m.supports_tools() {
            continue;
        }
        if is_flagship(&m.id) {
            flagship_ids.push(m.id.clone());
        } else if m.local() && !m.id.starts_with("smol-") {
            local_ids.push(m.id.clone());
        } else if is_cheap_tier(m) && !m.id.starts_with("smol-") {
            cheap_ids.push(m.id.clone());
        }
    }
    if !preferred_flagship.is_empty()
        && let Some(pos) = flagship_ids.iter().position(|id| id == preferred_flagship)
    {
        let top = flagship_ids.remove(pos);
        flagship_ids.insert(0, top);
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for id in local_ids.into_iter().chain(cheap_ids).chain(flagship_ids) {
        if seen.insert(id.clone()) {
            out.push(id);
        }
    }
    if out.is_empty() {
        for m in models {
            if seen.insert(m.id.clone()) {
                out.push(m.id.clone());
            }
        }
    }
    out
}

fn build_gate_offer(targets: &[String], models: &[Model], preferred_flagship: &str) -> Offer {
    let mut passed = BTreeMap::new();
    let mut has_cheap = false;
    let mut has_flagship = false;
    let mut first_flagship: Option<String> = None;
    for id in targets {
        let model = models.iter().find(|m| m.id == *id);
        let score = if is_flagship(id) {
            has_flagship = true;
            if first_flagship.is_none() {
                first_flagship = Some(id.clone());
            }
            if (!preferred_flagship.is_empty() && id == preferred_flagship)
                || (preferred_flagship.is_empty() && first_flagship.as_deref() == Some(id.as_str()))
            {
                98
            } else {
                96
            }
        } else if model.is_some_and(Model::local) {
            has_cheap = true;
            88
        } else {
            has_cheap = true;
            84
        };
        passed.insert(id.clone(), score);
    }
    let adaptive = targets.len() >= 2 && has_cheap && has_flagship;
    Offer {
        input_nano_usd: 15_000,
        output_nano_usd: 60_000,
        min_margin_bps: 0,
        strategy: if adaptive {
            Strategy::Adaptive
        } else {
            Strategy::Priority
        },
        arena: adaptive.then(|| Arena {
            run_id: Uuid::new_v4().to_string(),
            role: "manta".into(),
            total: 100,
            passed,
            quality_reference: None,
            semantic_judge: None,
            structured_judge: false,
            selective_review: false,
            trust_expected_answers: false,
            by_intent: BTreeMap::new(),
        }),
        input_share_pct: 50,
        regions: vec![],
        providers: vec![],
        advertised_tools: vec![],
        compact_tools: true,
        local_only: false,
        no_fallback: false,
    }
}

pub(super) fn submit(app: &App, form: ProviderForm) -> Check<&'static str> {
    let provider = form.provider.trim().to_ascii_lowercase();
    let preferred_flagship = form.flagship.trim().to_owned();
    let _guard = app.catalog_lock.lock().unwrap();

    let (new_models, saved_tag): (Vec<Model>, &'static str) = if provider == "gate" {
        if !preferred_flagship.is_empty() && !is_flagship(&preferred_flagship) {
            return Err((400, "invalid_flagship"));
        }
        (vec![], "gate")
    } else {
        let key = form.api_key.trim();
        let needs_key = matches!(
            provider.as_str(),
            "openai" | "gemini" | "anthropic" | "deepseek" | "openrouter"
        );
        if needs_key && (key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic())) {
            return Err((400, "invalid_api_key"));
        }
        if !needs_key && !key.is_empty() && !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err((400, "invalid_api_key"));
        }
        let key_file = if !key.is_empty() {
            if let Some(cfg_path) = &app.config_path {
                let path = cfg_path
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .join(format!("{provider}.key"));
                atomic_write_secret(&path, &format!("{key}\n"))
                    .map_err(|_| (500, "key_write_failed"))?;
                Some(path)
            } else {
                None
            }
        } else {
            None
        };
        let models = provider_models(&provider, key, key_file, &form.base_url, &form.model_id)?;
        let tag = match provider.as_str() {
            "openai" => "openai",
            "gemini" => "gemini",
            "anthropic" => "anthropic",
            "deepseek" => "deepseek",
            "openrouter" => "openrouter",
            "ollama" => "ollama",
            _ => return Err((400, "invalid_provider")),
        };
        (models, tag)
    };

    // Build combined model list for gate computation (existing + upserted).
    let mut combined: Vec<Model> = app
        .catalog()
        .routes
        .iter()
        .map(|r| r.model.clone())
        .collect();
    for m in &new_models {
        if let Some(slot) = combined.iter_mut().find(|cur| cur.id == m.id) {
            *slot = m.clone();
        } else {
            combined.push(m.clone());
        }
    }
    let gate_targets = build_gate_targets(&combined, &preferred_flagship);
    let mut aliases = BTreeMap::new();
    if !gate_targets.is_empty() {
        aliases.insert("remora-gate".to_owned(), gate_targets.clone());
    }

    // Apply live in memory first so rules validation sees the new routes/alias.
    app.upsert_catalog(new_models.clone(), aliases.clone())
        .map_err(|_| (500, "catalog_update_failed"))?;

    // Update live customer rules for manta/ide (or all customers if no rules exist yet).
    let mut published_rules = None;
    if !app.customers.is_empty() && !gate_targets.is_empty() {
        let snap = app.store.snapshot();
        let mut next_rules = snap.rules.clone();
        let gate_offer = build_gate_offer(&gate_targets, &combined, &preferred_flagship);
        let init_all = next_rules.is_empty();
        let mut changed = false;
        for customer in app.customers.keys() {
            let should_update = init_all
                || matches!(customer.as_str(), "manta" | "ide")
                || next_rules
                    .get(customer)
                    .is_some_and(|a| a.models.contains_key("remora-gate"));
            if should_update {
                let account = next_rules
                    .entry(customer.clone())
                    .or_insert_with(|| Account {
                        request_limit: 100_000,
                        models: BTreeMap::new(),
                    });
                account
                    .models
                    .insert("remora-gate".into(), gate_offer.clone());
                changed = true;
            }
        }
        if changed {
            app.store.publish(app, snap.version, next_rules.clone())?;
            published_rules = Some(next_rules);
        }
    }

    // Persist router.json atomically if backed by a file on disk.
    if let Some(cfg_path) = &app.config_path
        && cfg_path.is_file()
    {
        let raw = fs::read(cfg_path).map_err(|_| (500, "config_read_failed"))?;
        let mut doc: Value =
            serde_json::from_slice(&raw).map_err(|_| (500, "config_parse_failed"))?;
        let models_arr = doc
            .as_object_mut()
            .ok_or((500, "config_parse_failed"))?
            .entry("models")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or((500, "config_parse_failed"))?;
        for m in &new_models {
            let entry = model_json(m);
            if let Some(slot) = models_arr
                .iter_mut()
                .find(|v| v.get("id").and_then(Value::as_str) == Some(m.id.as_str()))
            {
                *slot = entry;
            } else {
                models_arr.push(entry);
            }
        }
        if !gate_targets.is_empty() {
            let aliases_obj = doc
                .as_object_mut()
                .unwrap()
                .entry("aliases")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or((500, "config_parse_failed"))?;
            aliases_obj.insert("remora-gate".into(), json!(gate_targets));
        }
        if let Some(rules) = published_rules {
            doc["rules"] = serde_json::to_value(rules).map_err(|_| (500, "config_parse_failed"))?;
        }
        let encoded =
            serde_json::to_string_pretty(&doc).map_err(|_| (500, "config_parse_failed"))?;
        atomic_write_secret(cfg_path, &format!("{encoded}\n"))
            .map_err(|_| (500, "config_write_failed"))?;
    }

    Ok(saved_tag)
}

pub(super) fn error_message(code: &str) -> &'static str {
    match code {
        "invalid_api_key" => "API 키 형식을 확인하세요 (공백 없는 출력 가능 ASCII 문자열).",
        "invalid_model_id" => "로컬 모델 ID 형식을 확인하세요 (예: qwen3-coder).",
        "invalid_endpoint" => {
            "엔드포인트는 로컬 http://127.0.0.1:.../v1 또는 https://.../v1 형식이어야 합니다."
        }
        "invalid_flagship" => "지원하지 않는 플래그십 모델입니다.",
        "invalid_provider" => "지원하지 않는 공급자입니다.",
        _ => "공급자 연결을 저장하지 못했습니다. 설정 파일 권한과 상태를 확인하세요.",
    }
}

pub(super) fn render(app: &App, saved: Option<&str>, en: bool) -> String {
    let cat = app.catalog();
    let mut by_provider: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut local_models = Vec::new();
    for r in &cat.routes {
        if r.model.local() {
            local_models.push(r.model.id.clone());
        } else {
            by_provider
                .entry(r.model.provider_id().to_owned())
                .or_default()
                .push(r.model.id.clone());
        }
    }

    let gate_targets: Vec<String> = cat
        .aliases
        .get("remora-gate")
        .map(|idxs| {
            idxs.iter()
                .map(|&i| cat.routes[i].model.id.clone())
                .collect()
        })
        .unwrap_or_default();

    let banner = match (en, saved) {
        (true, Some("openai")) => {
            r#"<p class="notice" role="status">Saved OpenAI API key — <code>gpt-5.4</code> and <code>remora-gate</code> are active now.</p>"#
        }
        (false, Some("openai")) => {
            r#"<p class="notice" role="status">OpenAI API 키를 저장했고 <code>gpt-5.4</code> 및 <code>remora-gate</code>에 즉시 반영했습니다.</p>"#
        }
        (true, Some("gemini")) => {
            r#"<p class="notice" role="status">Saved Gemini API key — <code>gemini-3.5-flash-lite</code>, <code>gemini-4-neon</code>, and <code>remora-gate</code> are active now.</p>"#
        }
        (false, Some("gemini")) => {
            r#"<p class="notice" role="status">Gemini API 키를 저장했고 <code>gemini-3.5-flash-lite</code> · <code>gemini-4-neon</code> 및 <code>remora-gate</code>에 즉시 반영했습니다.</p>"#
        }
        (true, Some("anthropic")) => {
            r#"<p class="notice" role="status">Saved Anthropic API key — <code>claude-haiku-4-5</code>, <code>claude-sonnet-4-6</code>, and <code>remora-gate</code> are active now.</p>"#
        }
        (false, Some("anthropic")) => {
            r#"<p class="notice" role="status">Anthropic API 키를 저장했고 <code>claude-haiku-4-5</code> · <code>claude-sonnet-4-6</code> 및 <code>remora-gate</code>에 즉시 반영했습니다.</p>"#
        }
        (true, Some("deepseek")) => {
            r#"<p class="notice" role="status">Saved DeepSeek API key — <code>deepseek-chat</code> and <code>remora-gate</code> are active now.</p>"#
        }
        (false, Some("deepseek")) => {
            r#"<p class="notice" role="status">DeepSeek API 키를 저장했고 <code>deepseek-chat</code> 및 <code>remora-gate</code>에 즉시 반영했습니다.</p>"#
        }
        (true, Some("openrouter")) => {
            r#"<p class="notice" role="status">Saved OpenRouter API key and updated <code>remora-gate</code>.</p>"#
        }
        (false, Some("openrouter")) => {
            r#"<p class="notice" role="status">OpenRouter API 키를 저장했고 <code>remora-gate</code>에 즉시 반영했습니다.</p>"#
        }
        (true, Some("ollama")) => {
            r#"<p class="notice" role="status">Added local Ollama model and updated <code>remora-gate</code>.</p>"#
        }
        (false, Some("ollama")) => {
            r#"<p class="notice" role="status">로컬 Ollama 모델을 등록했고 <code>remora-gate</code>에 즉시 반영했습니다.</p>"#
        }
        (true, Some("gate")) => {
            r#"<p class="notice" role="status">Updated <code>remora-gate</code> primary flagship preference.</p>"#
        }
        (false, Some("gate")) => {
            r#"<p class="notice" role="status"><code>remora-gate</code> 우선순위 라우팅을 업데이트했습니다.</p>"#
        }
        _ => "",
    };

    let openai_models = by_provider.get("openai").cloned().unwrap_or_default();
    let gemini_models = by_provider.get("gemini").cloned().unwrap_or_default();
    let anthropic_models = by_provider.get("anthropic").cloned().unwrap_or_default();
    let deepseek_models = by_provider.get("deepseek").cloned().unwrap_or_default();
    let openrouter_models = by_provider.get("openrouter").cloned().unwrap_or_default();
    let port = app.console.port();

    let gate_summary = if gate_targets.is_empty() {
        if en {
            r#"<div class="setup-hero setup-empty"><strong>Step 1 · Connect at least one AI key</strong><p>Save a key below to start using Manta or Claude Code right away. Connect 2+ tiers to automatically route routine steps to cheaper models.</p></div>"#.to_owned()
        } else {
            r#"<div class="setup-hero setup-empty"><strong>1단계 · AI 키를 1개 이상 연결하세요</strong><p>키를 저장하면 Manta · Claude Code에서 바로 동작하고, 2개 이상 연결하면 저렴한 모델과 고성능 모델을 자동 분배합니다.</p></div>"#.to_owned()
        }
    } else {
        let chain = gate_targets
            .iter()
            .map(|id| format!("<code>{}</code>", escape(id)))
            .collect::<Vec<_>>()
            .join(" → ");
        if en {
            format!(
                r#"<div class="setup-hero setup-ready"><span class="pill-ok">✓ Ready</span><p>Active auto-route (<code>remora-gate</code>): {chain}</p></div>"#
            )
        } else {
            format!(
                r#"<div class="setup-hero setup-ready"><span class="pill-ok">✓ 준비 완료</span><p>현재 자동 라우팅(<code>remora-gate</code>): {chain}</p></div>"#
            )
        }
    };

    let connected_flagships: Vec<&str> = ["gpt-5.4", "gemini-4-neon", "claude-sonnet-4-6"]
        .into_iter()
        .filter(|id| cat.route_by_id.contains_key(*id))
        .collect();
    let flagship_selector = if connected_flagships.len() >= 2 {
        let mut opts = String::new();
        for id in &connected_flagships {
            let selected = if gate_targets
                .iter()
                .find(|t| is_flagship(t))
                .is_some_and(|t| t == id)
            {
                "selected"
            } else {
                ""
            };
            write!(opts, r#"<option value="{id}" {selected}>{id}</option>"#).unwrap();
        }
        let (lbl, btn) = if en {
            ("Primary flagship model", "Apply")
        } else {
            ("고난도 작업 메인 모델", "적용")
        };
        format!(
            r#"<form method="post" action="/console/providers" class="provider-inline">
            <input type="hidden" name="provider" value="gate">
            <label>{lbl} <select name="flagship">{opts}</select></label>
            <button class="primary">{btn}</button></form>"#
        )
    } else {
        String::new()
    };

    let more_open =
        if !deepseek_models.is_empty() || !openrouter_models.is_empty() || !local_models.is_empty()
        {
            " open"
        } else {
            ""
        };

    let badge = |models: &[String]| -> String {
        if models.is_empty() {
            if en {
                r#"<span class="pill-off">Not set</span>"#.into()
            } else {
                r#"<span class="pill-off">미연결</span>"#.into()
            }
        } else if en {
            format!(
                r#"<span class="pill-ok">✓ Connected ({})</span>"#,
                escape(&models.join(", "))
            )
        } else {
            format!(
                r#"<span class="pill-ok">✓ 연결됨 ({})</span>"#,
                escape(&models.join(", "))
            )
        }
    };

    let claude_cmd = format!(
        "export ANTHROPIC_BASE_URL=\"http://127.0.0.1:{port}\"\nexport ANTHROPIC_API_KEY=\"$(cat ~/.config/remora/manta.key)\"\nclaude"
    );
    let openai_cmd = format!(
        "export OPENAI_BASE_URL=\"http://127.0.0.1:{port}/v1\"\nexport OPENAI_API_KEY=\"$(cat ~/.config/remora/manta.key)\""
    );

    let (
        step1_title,
        step1_sub,
        save_lbl,
        add_lbl,
        ph_openai,
        ph_gemini,
        ph_anthropic,
        free_key_lbl,
        more_summary,
        ph_deepseek,
        ph_or_key,
        ph_or_model,
        ollama_title,
        ph_ollama_model,
        step2_title,
        auto_pill,
        manta_desc,
        copy_lbl,
        copied_lbl,
    ) = if en {
        (
            "1. Quick API Key Setup",
            "Keys stay local on your machine (0600)",
            "Save",
            "Add",
            "sk-... paste OpenAI API key",
            "AIza... paste Gemini API key",
            "sk-ant-... paste Anthropic API key",
            "Get free key ↗",
            "More AI providers (DeepSeek · OpenRouter · Local Ollama)",
            "sk-... DeepSeek API key",
            "sk-or-... OpenRouter API key",
            "Model ID",
            "Local Ollama",
            "Model ID (e.g. qwen3-coder)",
            "2. Use with your coding tool",
            "Auto-connected",
            "No extra config needed — just run <code>manta</code> in your terminal.",
            "Copy",
            "Copied ✓",
        )
    } else {
        (
            "1. API 키 빠른 연결",
            "키는 내 PC에만 안전하게 저장됩니다",
            "저장",
            "추가",
            "sk-... API 키 붙여넣기",
            "AIza... API 키 붙여넣기",
            "sk-ant-... API 키 붙여넣기",
            "무료 키 발급 ↗",
            "다른 AI 추가 (DeepSeek · OpenRouter · 로컬 Ollama)",
            "sk-... DeepSeek API 키",
            "sk-or-... OpenRouter API 키",
            "모델 ID",
            "로컬 Ollama",
            "모델 ID (예: qwen3-coder)",
            "2. 코딩 툴에서 바로 쓰기",
            "자동 연결",
            "별도 설정 없이 터미널에서 <code>manta</code>만 실행하면 바로 연결됩니다.",
            "복사",
            "복사됨 ✓",
        )
    };

    format!(
        r#"<section class="card settings provider-card">
        {banner}
        {gate_summary}
        {flagship_selector}
        <h2 class="step-title">{step1_title} <small>{step1_sub}</small></h2>
        <div class="provider-list">
          <div class="provider-row">
            <div class="provider-head"><strong>OpenAI</strong>{}</div>
            <form method="post" action="/console/providers" autocomplete="off" class="provider-form">
              <input type="hidden" name="provider" value="openai">
              <input type="password" name="api_key" placeholder="{ph_openai}" required autocomplete="off">
              <button class="primary">{save_lbl}</button>
            </form>
          </div>
          <div class="provider-row">
            <div class="provider-head"><strong>Google Gemini</strong><span>{} <a class="ext-link" href="https://aistudio.google.com/apikey" target="_blank" rel="noopener">{free_key_lbl}</a></span></div>
            <form method="post" action="/console/providers" autocomplete="off" class="provider-form">
              <input type="hidden" name="provider" value="gemini">
              <input type="password" name="api_key" placeholder="{ph_gemini}" required autocomplete="off">
              <button class="primary">{save_lbl}</button>
            </form>
          </div>
          <div class="provider-row">
            <div class="provider-head"><strong>Anthropic (Claude)</strong>{}</div>
            <form method="post" action="/console/providers" autocomplete="off" class="provider-form">
              <input type="hidden" name="provider" value="anthropic">
              <input type="password" name="api_key" placeholder="{ph_anthropic}" required autocomplete="off">
              <button class="primary">{save_lbl}</button>
            </form>
          </div>
        </div>

        <details class="more-providers"{more_open}>
          <summary>{more_summary}</summary>
          <div class="provider-list">
            <div class="provider-row">
              <div class="provider-head"><strong>DeepSeek</strong>{}</div>
              <form method="post" action="/console/providers" autocomplete="off" class="provider-form">
                <input type="hidden" name="provider" value="deepseek">
                <input type="password" name="api_key" placeholder="{ph_deepseek}" required autocomplete="off">
                <button class="primary">{save_lbl}</button>
              </form>
            </div>
            <div class="provider-row">
              <div class="provider-head"><strong>OpenRouter</strong>{}</div>
              <form method="post" action="/console/providers" autocomplete="off" class="provider-form">
                <input type="hidden" name="provider" value="openrouter">
                <input type="password" name="api_key" placeholder="{ph_or_key}" required autocomplete="off">
                <input type="text" name="model_id" placeholder="{ph_or_model}" value="anthropic/claude-sonnet-4.6" autocomplete="off">
                <button class="primary">{save_lbl}</button>
              </form>
            </div>
            <div class="provider-row">
              <div class="provider-head"><strong>{ollama_title}</strong>{}</div>
              <form method="post" action="/console/providers" autocomplete="off" class="provider-form">
                <input type="hidden" name="provider" value="ollama">
                <input type="text" name="model_id" placeholder="{ph_ollama_model}" required autocomplete="off">
                <input type="text" name="base_url" placeholder="http://127.0.0.1:11434/v1" value="http://127.0.0.1:11434/v1" autocomplete="off">
                <button>{add_lbl}</button>
              </form>
            </div>
          </div>
        </details>

        <h2 class="step-title">{step2_title}</h2>
        <div class="agent-grid">
          <div class="agent-card">
            <div class="agent-head"><strong>Manta</strong><span class="pill-ok">{auto_pill}</span></div>
            <p>{manta_desc}</p>
          </div>
          <div class="agent-card">
            <div class="agent-head"><strong>Claude Code</strong><button type="button" class="copy-btn" data-copy="{claude_attr}" data-done="{copied_lbl}">{copy_lbl}</button></div>
            <pre>{claude_html}</pre>
          </div>
          <div class="agent-card">
            <div class="agent-head"><strong>OpenCode · Aider · Cline</strong><button type="button" class="copy-btn" data-copy="{openai_attr}" data-done="{copied_lbl}">{copy_lbl}</button></div>
            <pre>{openai_html}</pre>
          </div>
        </div>
        </section>"#,
        badge(&openai_models),
        badge(&gemini_models),
        badge(&anthropic_models),
        badge(&deepseek_models),
        badge(&openrouter_models),
        badge(&local_models),
        claude_attr = escape(&claude_cmd),
        claude_html = escape(&claude_cmd),
        openai_attr = escape(&openai_cmd),
        openai_html = escape(&openai_cmd),
    )
}
