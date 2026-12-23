use crate::{
    App, Route,
    adaptive::{Arena, Intent},
    config::{Model, valid_region},
    policy,
    runtime::needs_tools,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

pub(crate) type Check<T> = Result<T, (u16, &'static str)>;
pub type Rules = BTreeMap<String, Account>;

#[derive(Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Account {
    pub request_limit: u64,
    pub models: BTreeMap<String, Offer>,
}

#[derive(Deserialize, Serialize, Clone, Copy, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Strategy {
    #[default]
    Priority,
    Cost,
    Latency,
    Adaptive,
}

#[derive(Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Offer {
    pub input_nano_usd: u64,
    pub output_nano_usd: u64,
    pub min_margin_bps: u16,
    #[serde(default)]
    pub strategy: Strategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arena: Option<Arena>,
    #[serde(default = "balanced")]
    pub input_share_pct: u8,
    #[serde(
        default,
        deserialize_with = "allow_list",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub regions: Vec<String>,
    #[serde(
        default,
        deserialize_with = "allow_list",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub providers: Vec<String>,
    #[serde(
        default,
        deserialize_with = "allow_list",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub advertised_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compact_tools: bool,
    #[serde(default)]
    pub local_only: bool,
    #[serde(default)]
    pub no_fallback: bool,
}

fn balanced() -> u8 {
    50
}

fn allow_list<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    let values = Vec::<String>::deserialize(d)?;
    if values.is_empty() {
        return Err(serde::de::Error::custom("empty allow list"));
    }
    Ok(values)
}

impl Offer {
    pub(crate) fn sale(&self) -> Rates {
        Rates(self.input_nano_usd, self.output_nano_usd)
    }
    fn rejection(&self, m: &Model) -> Option<&'static str> {
        if !self.regions.is_empty() && !m.region.as_ref().is_some_and(|r| self.regions.contains(r))
        {
            return Some("region_not_allowed");
        }
        if self.local_only && !m.local() {
            return Some("local_only");
        }
        if !self.providers.is_empty() && !self.providers.iter().any(|p| p == m.provider_id()) {
            return Some("provider_unavailable");
        }
        if self.strategy == Strategy::Adaptive
            && !self
                .arena
                .as_ref()
                .is_some_and(|a| a.passed.contains_key(&m.id))
        {
            return Some("arena_not_qualified");
        }
        let Some(cost) = Rates::purchase(m) else {
            return Some("price_missing");
        };
        // Both unit prices must pass, even for an unexpected input/output mix.
        let within =
            |buy: u64, sell: u64| buy * 10_000 <= sell * (10_000 - u64::from(self.min_margin_bps));
        if !within(cost.0, self.input_nano_usd) || !within(cost.1, self.output_nano_usd) {
            return Some("margin_too_low");
        }
        None
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Rates(pub u64, pub u64);
const MAX_RATE: u64 = 1_000_000_000;
impl Rates {
    pub fn purchase(m: &Model) -> Option<Self> {
        let nano = |v: f64| {
            let n = v * 1000.;
            (n >= 0.
                && n <= MAX_RATE as f64
                && (n - n.round()).abs() < 1e-7
                && (n == 0. || n >= 0.5))
                .then(|| n.round() as u64)
        };
        Some(Self(nano(m.input_micro_usd?)?, nano(m.output_micro_usd?)?))
    }
    pub fn amount(self, input: u64, output: u64) -> Option<i64> {
        self.0
            .checked_mul(input)?
            .checked_add(self.1.checked_mul(output)?)?
            .try_into()
            .ok()
    }
}

#[derive(Serialize)]
pub(crate) struct Snapshot {
    pub version: i64,
    pub rules: Rules,
}

impl App {
    pub(crate) fn candidates(&self, id: &str) -> Vec<Arc<Route>> {
        let cat = self.catalog();
        match cat.aliases.get(id) {
            Some(ids) => ids.iter().map(|&i| cat.routes[i].clone()).collect(),
            None => cat
                .route_by_id
                .get(id)
                .map(|&i| cat.routes[i].clone())
                .into_iter()
                .collect(),
        }
    }
    pub(crate) fn validate_rules(&self, rules: &Rules) -> Check<()> {
        for (name, a) in rules {
            if !self.customers.contains_key(name) || a.request_limit > i64::MAX as u64 {
                return Err((400, "invalid_customer"));
            }
            for (id, o) in &a.models {
                let routes = self.candidates(id);
                if (o.strategy == Strategy::Adaptive) != o.arena.is_some()
                    || o.arena.as_ref().is_some_and(|a| {
                        !a.valid()
                            || a.semantic_judge.as_ref().is_some_and(|id| {
                                routes
                                    .iter()
                                    .find(|r| r.model.id == *id)
                                    .is_none_or(|judge| {
                                        routes.iter().any(|r| {
                                            r.model.id != *id
                                                && a.passed.contains_key(&r.model.id)
                                                && r.model.wire() == judge.model.wire()
                                        })
                                    })
                            })
                            || a.passed
                                .keys()
                                .any(|id| !routes.iter().any(|r| r.model.id == *id))
                    })
                {
                    return Err((400, "invalid_arena"));
                }
                let unique = |v: &[String]| v.iter().collect::<HashSet<_>>().len() == v.len();
                if routes.is_empty()
                    || o.min_margin_bps > 10000
                    || o.input_share_pct > 100
                    || o.input_nano_usd > MAX_RATE
                    || o.output_nano_usd > MAX_RATE
                    || !unique(&o.regions)
                    || !unique(&o.providers)
                    || !unique(&o.advertised_tools)
                    || o.advertised_tools.len() > 128
                    || o.advertised_tools
                        .iter()
                        .any(|name| !crate::config::valid_id(name))
                    || o.regions.iter().any(|r| {
                        !valid_region(r)
                            || r.to_ascii_lowercase() != *r
                            || !routes.iter().any(|t| t.model.region.as_ref() == Some(r))
                    })
                    || o.providers
                        .iter()
                        .any(|p| !routes.iter().any(|t| t.model.provider_id() == p))
                {
                    return Err((400, "invalid_offer"));
                }
            }
        }
        Ok(())
    }
    fn has_candidate(&self, id: &str, offer: &Offer, region: Option<&str>, local: bool) -> bool {
        self.candidates(id).iter().any(|r| {
            self.region_allowed(&r.model, region)
                && (!local || r.model.local())
                && offer.rejection(&r.model).is_none()
        })
    }
    pub(crate) fn blocked_offers(&self, rules: &Rules) -> Vec<Value> {
        let mut blocked = Vec::new();
        for (customer, account) in rules {
            for (model, offer) in &account.models {
                if !self.has_candidate(model, offer, None, self.local_only) {
                    blocked.push(json!({"customer":customer,"model":model}));
                }
            }
        }
        blocked
    }
    pub(crate) fn customer_models(
        &self,
        account: &Account,
        region: Option<&str>,
        local: bool,
    ) -> Vec<Value> {
        account
            .models
            .iter()
            .filter(|(id, offer)| self.has_candidate(id, offer, region, local))
            .map(|(id, _)| json!({"id":id,"object":"model","owned_by":"remora"}))
            .collect()
    }
}

#[derive(Default)]
pub(crate) struct Health {
    latency: Option<(Instant, u64)>,
    failed: Option<Instant>,
    resume_at: Option<Instant>,
}
impl Health {
    pub fn pause(&mut self, seconds: u64) {
        let until = Instant::now() + Duration::from_secs(seconds.min(3600));
        // A late response to a concurrent request must not shorten an existing pause.
        self.resume_at = Some(self.resume_at.map_or(until, |old| old.max(until)));
    }
    pub fn retry_after(&self) -> Option<u64> {
        let remaining = self.resume_at?.checked_duration_since(Instant::now())?;
        (!remaining.is_zero())
            .then(|| remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0))
    }
    pub fn record(&mut self, ms: u64, success: bool, http: u16) {
        if success {
            let avg = self.recent().latency.map_or(ms, |old| (3 * old + ms) / 4);
            self.latency = Some((Instant::now(), avg));
            self.failed = None;
        } else if http >= 500 || http == 429 {
            self.failed = Some(Instant::now());
        }
    }
    fn recent(&self) -> Observation {
        Observation {
            latency: self
                .latency
                .filter(|(t, _)| t.elapsed() < Duration::from_secs(300))
                .map(|(_, v)| v),
            failed: self
                .failed
                .is_some_and(|t| t.elapsed() < Duration::from_secs(30)),
            retry_after: self.retry_after(),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Observation {
    latency: Option<u64>,
    failed: bool,
    retry_after: Option<u64>,
}

pub(crate) struct Estimate {
    pub input: u32,
    pub output: u32,
    pub excluded: Vec<Value>,
    pub health: BTreeMap<usize, Observation>,
    pub busy: BTreeMap<usize, bool>,
}

pub(crate) struct Plan {
    pub targets: Vec<Arc<Route>>,
    pub retry_after: Option<u64>,
    pub reference: Vec<Rates>,
    pub local_only: bool,
    pub report: Value,
    pub intent: Option<Intent>,
    pub verification: Option<Verification>,
}

pub(crate) struct Verification {
    pub structured: bool,
    pub selective: bool,
    pub trust_answers: bool,
    pub retry: Option<Arc<Route>>,
    pub judge: Option<Arc<Route>>,
    pub expected: Option<crate::quality::Expected>,
}

// Reduce only the tool catalog on an explicitly scoped offer. Authorization still
// belongs to the executor. Never rewrite messages, previous calls or a forced choice.
fn scope_tools(
    body: &mut Value,
    names: &[String],
    expected: Option<&crate::quality::Expected>,
) -> Check<usize> {
    let mismatch = (400, "tool_scope_mismatch");
    let forced = match body.get("tool_choice") {
        None => None,
        Some(choice) if matches!(choice.as_str(), Some("none" | "auto" | "required")) => None,
        Some(choice) if choice["type"] == "function" => Some(
            choice["function"]["name"]
                .as_str()
                .ok_or(mismatch)?
                .to_owned(),
        ),
        _ => return Err(mismatch),
    };
    let Some(tools) = body.get_mut("tools") else {
        return if forced.is_some() || body["tool_choice"] == "required" {
            Err(mismatch)
        } else {
            Ok(0)
        };
    };
    let tools = tools.as_array_mut().ok_or((400, "invalid_tools"))?;
    let before = tools.len();
    if tools
        .iter()
        .any(|t| t["type"] != "function" || !t["function"]["name"].is_string())
    {
        return Err((400, "unsupported_tool_catalog"));
    }
    tools.retain(|t| names.iter().any(|n| t["function"]["name"] == *n));
    let removed = before - tools.len();
    let unavailable = |name: &str| !tools.iter().any(|t| t["function"]["name"] == name);
    if (before > 0 && tools.is_empty())
        || forced.as_deref().is_some_and(unavailable)
        || matches!(expected, Some(crate::quality::Expected::Tool {tool,..}) if unavailable(tool))
    {
        return Err(mismatch);
    }
    Ok(removed)
}

fn compact_schema(node: &mut Value) {
    let Some(map) = node.as_object_mut() else {
        return;
    };
    let keep_desc = map.contains_key("pattern") || map.contains_key("format");
    map.remove("title");
    map.remove("examples");
    map.remove("default");
    if !keep_desc {
        map.remove("description");
    }
    for key in [
        "properties",
        "patternProperties",
        "$defs",
        "definitions",
        "dependentSchemas",
    ] {
        if let Some(entries) = map.get_mut(key).and_then(Value::as_object_mut) {
            for sub in entries.values_mut() {
                compact_schema(sub);
            }
        }
    }
    for key in ["items", "additionalProperties", "if", "then", "else", "not"] {
        if let Some(sub) = map.get_mut(key) {
            compact_schema(sub);
        }
    }
    for key in ["allOf", "anyOf", "oneOf", "prefixItems"] {
        if let Some(list) = map.get_mut(key).and_then(Value::as_array_mut) {
            for sub in list {
                compact_schema(sub);
            }
        }
    }
}

// Strip non-structural schema prose on an explicitly opted-in offer while preserving
// format hints (`pattern`/`format`), all JSON Schema constraints, and KV-cache determinism.
fn compact_tool_schemas(body: &mut Value, measure: bool) -> Check<usize> {
    let Some(tools) = body.get_mut("tools") else {
        return Ok(0);
    };
    let before = if measure {
        serde_json::to_string(tools).map_or(0, |s| s.len())
    } else {
        0
    };
    let list = tools.as_array_mut().ok_or((400, "invalid_tools"))?;
    for tool in list.iter_mut() {
        if tool["type"] != "function" {
            continue;
        }
        let Some(func) = tool.get_mut("function").and_then(Value::as_object_mut) else {
            continue;
        };
        if let Some(desc) = func.get("description").and_then(Value::as_str) {
            let trimmed: String = desc.split_whitespace().collect::<Vec<_>>().join(" ");
            if trimmed != desc {
                func.insert("description".into(), Value::String(trimmed));
            }
        }
        if let Some(params) = func.get_mut("parameters") {
            compact_schema(params);
        }
    }
    if !measure {
        return Ok(0);
    }
    let after = serde_json::to_string(tools).map_or(before, |s| s.len());
    Ok(before.saturating_sub(after))
}

// The simulator and gateway apply the same request transformation.
pub(crate) fn plan(
    app: &App,
    body: &mut Value,
    region: Option<&str>,
    local: bool,
    offer: Option<&Offer>,
    mut estimate: Option<&mut Estimate>,
) -> Check<Plan> {
    let expected = body
        .as_object_mut()
        .and_then(|o| o.remove("remora_verify"))
        .map(crate::quality::Expected::parse)
        .transpose()?;
    let arena = offer.and_then(|o| o.arena.as_ref());
    if expected.is_some() && arena.and_then(|a| a.quality_reference.as_ref()).is_none() {
        return Err((400, "verification_not_enabled"));
    }
    let removed_tools = match offer {
        Some(o) if !o.advertised_tools.is_empty() => {
            scope_tools(body, &o.advertised_tools, expected.as_ref())?
        }
        _ => 0,
    };
    let compacted_tool_bytes = match offer {
        Some(o) if o.compact_tools => compact_tool_schemas(body, estimate.is_some())?,
        _ => 0,
    };
    let id = body["model"].as_str().ok_or((400, "invalid_request"))?;
    let mut routes = app.candidates(id);
    if routes.is_empty() {
        return Err((404, "model_not_found"));
    }
    let local_only = local || offer.is_some_and(|o| o.local_only);
    let mut retain = |routes: &mut Vec<Arc<Route>>,
                      rejection: &dyn Fn(&Model) -> Option<&'static str>| {
        routes.retain(|r| {
            let Some(reason) = rejection(&r.model) else {
                return true;
            };
            if let Some(e) = &mut estimate {
                e.excluded.push(json!({"id":r.model.id,"reason":reason}));
            }
            false
        });
    };
    retain(&mut routes, &|m| {
        (!app.region_allowed(m, region)).then_some("region_not_allowed")
    });
    if routes.is_empty() {
        return Err((403, "region_not_allowed"));
    }
    let p = policy::take_providers(body).ok_or((400, "invalid_provider_policy"))?;
    if local_only {
        retain(&mut routes, &|m| (!m.local()).then_some("local_only"));
        if routes.is_empty() {
            return Err((403, "local_only"));
        }
    }
    if let Some(o) = offer {
        if p.order.is_some() {
            return Err((400, "customer_order_forbidden"));
        }
        retain(&mut routes, &|m| o.rejection(m));
        if routes.is_empty() {
            return Err((403, "no_eligible_offer"));
        }
    }
    if let Some(only) = p.only {
        retain(&mut routes, &|m| {
            (!only.iter().any(|id| id == m.provider_id())).then_some("provider_unavailable")
        });
    }
    let order = p
        .order
        .as_deref()
        .or_else(|| offer.map(|o| o.providers.as_slice()))
        .unwrap_or_default();
    if !order.is_empty() {
        routes.sort_by_key(|r| {
            order
                .iter()
                .position(|id| id == r.model.provider_id())
                .unwrap_or(usize::MAX)
        });
    }
    if offer.is_none() && p.allow_fallbacks == Some(false) {
        if let Some(first) = order.first() {
            routes.retain(|r| r.model.provider_id() == first);
        }
        routes.truncate(1);
    }
    if routes.is_empty() {
        return Err((400, "provider_unavailable"));
    }
    // Remove the judge before checking generation capabilities. Reviews are text only.
    let judge = if let Some(id) = arena.and_then(|a| a.semantic_judge.as_ref()) {
        let index = routes
            .iter()
            .position(|r| r.model.id == *id)
            .ok_or((403, "judge_not_allowed"))?;
        Some(routes.remove(index))
    } else {
        None
    };
    let tools = needs_tools(body);
    retain(&mut routes, &|m| {
        ((tools && !m.supports_tools()) || (body["stream"] == true && m.streaming == Some(false)))
            .then_some("unsupported_capability")
    });
    if routes.is_empty() {
        return Err((400, "unsupported_capability"));
    }
    let strategy = offer.map(|o| o.strategy).unwrap_or_default();
    let limit = if p.allow_fallbacks == Some(false) || offer.is_some_and(|o| o.no_fallback) {
        1
    } else {
        2
    };
    let share = offer.map_or(50, |o| u64::from(o.input_share_pct));
    let mut earliest: Option<u64> = None;
    if offer.is_none() && estimate.is_none() {
        routes.retain(|r| {
            if let Some(seconds) = r.health.lock().unwrap().retry_after() {
                earliest = Some(earliest.map_or(seconds, |old| old.min(seconds)));
                return false;
            }
            true
        });
        return Ok(Plan {
            retry_after: if routes.is_empty() { earliest } else { None },
            targets: routes.into_iter().take(limit).collect(),
            reference: vec![],
            local_only,
            report: Value::Null,
            intent: None,
            verification: None,
        });
    }
    let reference_id = arena.and_then(|a| a.quality_reference.as_ref());
    if reference_id.is_some() && body.get("n").is_some_and(|n| n != 1) {
        return Err((400, "quality_requires_single_choice"));
    }
    // Hosted tools may have already produced side effects before a retry.
    if reference_id.is_some()
        && (body.get("functions").is_some()
            || body["tools"]
                .as_array()
                .is_some_and(|list| list.iter().any(|tool| tool["type"] != "function")))
    {
        return Err((400, "quality_requires_function_tools"));
    }
    let workload = arena.map(|_| Intent::classify(body, tools));
    let scores = arena.and_then(|a| a.by_intent.get(&workload?));
    // Older Arena snapshots keep their original ranking and metrics.
    let intent = workload.map(|kind| match kind {
        Intent::Reasoning if scores.is_none() => Intent::Simple,
        Intent::Scheduling if scores.is_none() => Intent::Tools,
        _ => kind,
    });
    let mut ranked: Vec<_> = routes
        .iter()
        .filter_map(|r| {
            let recent = || r.health.lock().unwrap().recent();
            let observation = match estimate.as_mut() {
                Some(e) => *e.health.entry(r.index).or_insert_with(recent),
                None => recent(),
            };
            if let Some(seconds) = observation.retry_after {
                earliest = Some(earliest.map_or(seconds, |old| old.min(seconds)));
                if let Some(e) = &mut estimate {
                    e.excluded.push(json!({"id":r.model.id,"reason":"provider_cooldown","retryAfterSeconds":seconds}));
                }
                return None;
            }
            let ms = observation.latency;
            let failed = observation.failed;
            let price = Rates::purchase(&r.model);
            let cost=||price.map_or(u64::MAX, |v| v.0 * share + v.1 * (100 - share));
            let score = match strategy {
                Strategy::Priority => 0,
                Strategy::Cost | Strategy::Adaptive => cost(),
                Strategy::Latency => ms.unwrap_or(u64::MAX),
            };
            let mut busy=false;
            let mut missed=0;
            let mut latency=0;
            if let Some(a)=arena {
                let saturated=|| !r.running() || r.pool.busy(&r.model);
                busy=match estimate.as_mut(){
                    Some(e)=>*e.busy.entry(r.index).or_insert_with(saturated),
                    None=>saturated()
                };
                missed=match scores {
                    Some(s) => s.total - s.passed[&r.model.id],
                    None => a.total - a.passed[&r.model.id],
                };
                latency=ms.unwrap_or(u64::MAX);
            }
            // Within the qualified pool, simple text and routine coding turns favor price;
            // code diagnosis, edits, and failure recovery favor quality.
            let quality_first = if matches!(intent, Some(Intent::Simple | Intent::Routine)) {
                0
            } else {
                missed
            };
            let key=(strategy!=Strategy::Priority && failed,busy,quality_first,score,missed,latency);
            Some((r, ms, failed, key, price))
        })
        .collect();
    let retry_after = if ranked.is_empty() { earliest } else { None };
    // Preserve pre-sort order for the baseline, excluding paused routes.
    let reference = if offer.is_some() && estimate.is_none() && ranked.len() > 1 {
        let first = &ranked.iter().min_by_key(|row| row.3).unwrap().0.model;
        ranked
            .iter()
            .filter(|(r, ..)| r.model.wire() == first.wire() && r.model.region == first.region)
            .filter_map(|row| row.4)
            .collect()
    } else {
        vec![]
    };
    ranked.sort_by_key(|row| row.3);
    // Only a separately approved, healthy route may receive a rejected generation.
    let verification = reference_id.map(|id| Verification {
        structured: arena.is_some_and(|a| a.structured_judge),
        selective: arena.is_some_and(|a| a.selective_review),
        trust_answers: arena.is_some_and(|a| a.trust_expected_answers),
        judge,
        expected,
        retry: ranked
            .iter()
            .skip(1)
            .find(|(r, _, failed, key, _)| limit > 1 && !failed && !key.1 && r.model.id == *id)
            .map(|row| row.0.clone()),
    });
    let report = if let Some(e) = estimate {
        let (input, output) = (u64::from(e.input), u64::from(e.output));
        let revenue = offer.and_then(|o| o.sale().amount(input, output));
        let candidates:Vec<_>=ranked.iter().enumerate().map(|(i,(r,ms,failed,key,rates))|{
            let cost=rates.and_then(|v|v.amount(input,output));
            let profit=revenue.zip(cost).map(|(a,b)|a-b);
            let mut candidate=json!({"id":r.model.id,"provider":r.model.provider_id(),"region":r.model.region,
                "role":if i==0{"primary"}else if i<limit{"fallback"}else{"unused"},
                "recentLatencyMs":ms,"recentFailure":failed,"costNanoUsd":cost,"revenueNanoUsd":revenue,
                "profitNanoUsd":profit,"marginBps":profit.zip(revenue).filter(|(_,v)|*v>0).map(|(p,v)|(p as i128*10000/v as i128) as i64)});
            if let Some(a)=arena{
                candidate["arenaPassed"]=json!(a.passed[&r.model.id]);
                if let Some(s) = scores {
                    candidate["intentPassed"]=json!(s.passed[&r.model.id]);
                }
                candidate["busy"]=json!(key.1);
            }
            candidate
        }).collect();
        let mut report = json!({"strategy":strategy,"inputSharePct":share,"candidates":candidates});
        if removed_tools > 0 {
            report["removedTools"] = json!(removed_tools);
        }
        if compacted_tool_bytes > 0 {
            report["compactedToolBytes"] = json!(compacted_tool_bytes);
        }
        if let Some(check) = &verification {
            report["qualityCheck"] = json!(true);
            if let Some(judge) = &check.judge {
                report["semanticJudge"] = json!(judge.model.id);
                report["structuredJudge"] = json!(check.structured);
                report["selectiveReview"] = json!(check.selective);
                report["trustExpectedAnswers"] = json!(check.trust_answers);
            }
            report["qualityRetry"] = json!(check.retry.as_ref().map(|r| &r.model.id));
        }
        if let Some(a) = arena {
            report["workload"] = json!(workload);
            if let Some(s) = scores {
                report["intentTotal"] = json!(s.total);
            }
            report["intent"] = json!(intent);
            report["arena"] = json!({"runId":a.run_id,"role":a.role,"total":a.total});
        }
        report
    } else {
        Value::Null
    };
    Ok(Plan {
        verification,
        intent,
        reference,
        retry_after,
        targets: ranked
            .into_iter()
            .take(limit)
            .map(|r| r.0.clone())
            .collect(),
        local_only,
        report,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cooldown_expires_and_is_not_shortened_by_concurrent_responses() {
        let mut health = Health::default();
        health.pause(u64::MAX);
        health.pause(1);
        health.record(10, true, 200);
        assert_eq!(health.retry_after(), Some(3600));
        health.resume_at = Some(Instant::now() - Duration::from_secs(1));
        assert_eq!(health.retry_after(), None);
    }
}
