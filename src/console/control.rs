use super::{Options, catalog::escape, view::icon};
use crate::{
    App,
    admin::{Simulation, simulate},
    rules::{Account, Check, Offer, Rules, Snapshot, Strategy},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fmt::Write;

#[derive(Deserialize, Default)]
pub(super) struct Editor {
    action: String,
    version: i64,
    customer: String,
    model: String,
    rules: Option<String>,
    limit: Option<u64>,
    input_price: Option<String>,
    output_price: Option<String>,
    margin: Option<String>,
    share: Option<u8>,
    strategy: Option<Strategy>,
    arena: Option<String>,
    sample: Option<String>,
    regions: Option<String>,
    providers: Option<String>,
    advertised_tools: Option<String>,
    compact_tools: Option<String>,
    local: Option<String>,
    single: Option<String>,
    #[serde(default)]
    region: String,
    #[serde(default)]
    input: u32,
    #[serde(default)]
    output: u32,
    stream: Option<String>,
    tools: Option<String>,
    target: Option<i64>,
}

// Prices are entered in dollars per million tokens. Parse directly into integer nanodollars.
fn decimal(value: &Option<String>, places: u32) -> Check<u64> {
    let err = (400, "invalid_decimal");
    let v = value.as_deref().ok_or(err)?.trim();
    let (whole, frac) = v.split_once('.').unwrap_or((v, ""));
    if whole.is_empty()
        || frac.len() > places as usize
        || !whole
            .bytes()
            .chain(frac.bytes())
            .all(|c| c.is_ascii_digit())
    {
        return Err(err);
    }
    let whole = whole.parse::<u64>().map_err(|_| err)?;
    let part = frac.parse::<u64>().unwrap_or(0) * 10u64.pow(places - frac.len() as u32);
    whole
        .checked_mul(10u64.pow(places))
        .and_then(|v| v.checked_add(part))
        .ok_or(err)
}

fn list(raw: &Option<String>) -> Check<Vec<String>> {
    let raw = raw.as_deref().ok_or((400, "invalid_offer"))?.trim();
    Ok(if raw.is_empty() {
        vec![]
    } else {
        raw.split(',').map(|v| v.trim().to_owned()).collect()
    })
}

impl Editor {
    fn draft(&self, s: &Snapshot) -> Check<Rules> {
        if let Some(text) = &self.rules {
            return serde_json::from_str(text).map_err(|_| (400, "invalid_rules"));
        }
        let err = (400, "invalid_offer");
        let offer = Offer {
            input_nano_usd: decimal(&self.input_price, 3)?,
            output_nano_usd: decimal(&self.output_price, 3)?,
            min_margin_bps: decimal(&self.margin, 2)?.try_into().map_err(|_| err)?,
            input_share_pct: self.share.ok_or(err)?,
            strategy: self.strategy.ok_or(err)?,
            arena: if self.strategy == Some(Strategy::Adaptive) {
                Some(
                    serde_json::from_str(self.arena.as_deref().unwrap_or_default())
                        .map_err(|_| (400, "invalid_arena"))?,
                )
            } else {
                None
            },
            regions: list(&self.regions)?
                .into_iter()
                .map(|v| v.to_ascii_lowercase())
                .collect(),
            providers: list(&self.providers)?,
            advertised_tools: if self.advertised_tools.is_some() {
                list(&self.advertised_tools)?
            } else {
                s.rules
                    .get(&self.customer)
                    .and_then(|a| a.models.get(&self.model))
                    .map(|o| o.advertised_tools.clone())
                    .unwrap_or_default()
            },
            compact_tools: self.compact_tools.is_some(),
            local_only: self.local.is_some(),
            no_fallback: self.single.is_some(),
        };
        let mut rules = s.rules.clone();
        let account = rules
            .entry(self.customer.clone())
            .or_insert_with(|| Account {
                request_limit: 0,
                models: Default::default(),
            });
        account.request_limit = self.limit.ok_or(err)?;
        account.models.insert(self.model.clone(), offer);
        Ok(rules)
    }

    fn apply(&self, app: &App, s: &Snapshot) -> Check<String> {
        if self.version != s.version {
            return Err((409, "stale_version"));
        }
        let rules = if self.action == "rollback" {
            app.store
                .version(self.target.ok_or((400, "unknown_version"))?)?
        } else {
            self.draft(s)?
        };
        match self.action.as_str() {
            "simulate" => {
                let mut request = json!({"model":self.model,"stream":self.stream.is_some()});
                if let Some(text) = &self.sample {
                    request["messages"] = json!([{"role":"user","content":text}]);
                }
                if self.tools.is_some() {
                    request["tools"] = json!([{"type":"function"}])
                }
                let report = simulate(
                    app,
                    Simulation {
                        customer: self.customer.clone(),
                        request,
                        region: (!self.region.is_empty()).then(|| self.region.clone()),
                        local_only: false,
                        input_tokens: self.input,
                        output_tokens: self.output,
                        rules: Some(rules),
                    },
                )?;
                if report["version"] != s.version {
                    return Err((409, "stale_version"));
                }
                Ok(comparison(&report))
            }
            "publish" | "rollback" => {
                let v = app.store.publish(app, self.version, rules)?;
                Ok(format!(
                    "<p class=notice role=status>규칙 v{v} 적용 완료 · 새 요청부터 사용합니다.</p>"
                ))
            }
            _ => Err((400, "invalid_action")),
        }
    }
}

pub(super) fn usd(value: &Value) -> String {
    let Some(n) = value.as_i64() else {
        return "—".into();
    };
    let v = n.unsigned_abs();
    let digits = format!("{:09}", v % 1_000_000_000);
    format!(
        "{}${}.{}",
        if n < 0 { "−" } else { "" },
        v / 1_000_000_000,
        &digits[..digits.trim_end_matches('0').len().max(2)]
    )
}
fn reason(code: &str) -> &str {
    match code {
        "region_not_allowed" => "처리 지역 불일치",
        "margin_too_low" => "최소 마진 미달",
        "price_missing" => "매입 단가 미확인",
        "local_only" => "로컬 전용",
        "invalid_arena" => "Arena 평가 결과와 모델 ID를 확인하세요.",
        "arena_not_qualified" => "Arena 자격 미확인",
        "unsupported_capability" => "기능 미지원",
        "provider_unavailable" => "공급처 제한",
        "provider_cooldown" => "공급처 재시도 대기",
        "model_not_allowed" | "customer_disabled" => "판매 규칙 없음",
        "no_eligible_offer" => "조건을 만족하는 공급처 없음",
        "customer_limit" => "고객 요청 한도 소진",
        "invalid_offer" => "단가와 마진, 등록 지역과 공급처를 확인하세요.",
        "invalid_rules" => "JSON 형식과 필드 이름을 확인하세요.",
        "invalid_decimal" => "판매가는 소수 셋째 자리, 마진은 둘째 자리까지 입력하세요.",
        "stale_version" => "다른 운영자가 변경했습니다. 최신 규칙을 다시 확인하세요.",
        "invalid_region" => "처리 지역 형식을 확인하세요.",
        _ => code,
    }
}
fn comparison(report: &Value) -> String {
    let mut html = String::from(r#"<div class="preview" role="status"><h3>시뮬레이션 결과</h3>"#);
    for pair in report["blockedOffers"].as_array().into_iter().flatten() {
        write!(
            html,
            "<p class=warn>배포 불가 · {} / {}에 허용된 공급처가 없습니다.</p>",
            pair["customer"].as_str().unwrap(),
            pair["model"].as_str().unwrap()
        )
        .unwrap();
    }
    html.push_str(r#"<div class="rule-compare">"#);
    for (title, r) in [("현재 규칙", &report["current"]), ("변경안", report)] {
        write!(html, "<article><h3>{title}</h3>").unwrap();
        if let Some(code) = r["denied"].as_str() {
            write!(html, "<b class=warn>{}</b>", reason(code)).unwrap();
        } else {
            let row = &r["plan"]["candidates"][0];
            let margin = row["marginBps"]
                .as_u64()
                .map(|n| format!("{}.{:02}%", n / 100, n % 100))
                .unwrap_or("—".into());
            write!(html, "<strong>{}</strong><dl>", row["id"].as_str().unwrap()).unwrap();
            for (k, v) in [
                ("원가", usd(&row["costNanoUsd"])),
                ("매출", usd(&row["revenueNanoUsd"])),
                ("예상 이익", usd(&row["profitNanoUsd"])),
                ("마진", margin),
            ] {
                write!(html, "<div><dt>{k}</dt><dd>{v}</dd></div>").unwrap();
            }
            let backup = r["plan"]["candidates"][1]
                .as_object()
                .filter(|v| v.get("role").is_some_and(|role| role == "fallback"))
                .and_then(|v| v.get("id")?.as_str())
                .unwrap_or("없음");
            write!(html, "</dl><small>예비 · {backup}</small>").unwrap();
        }
        html.push_str("</article>")
    }
    html.push_str("</div>");
    let plan = &report["plan"];
    if let Some(rows) = plan["candidates"].as_array() {
        let strategy = match plan["strategy"].as_str() {
            Some("cost") => format!("입력 비중 {}%로 원가 비교", plan["inputSharePct"]),
            Some("adaptive") => match plan["intent"].as_str() {
                Some("simple") => "짧은 일반 요청 · 원가 우선",
                Some("code") => "코드 요청 · 평가 점수 우선",
                Some("tools") => "도구 요청 · 평가 점수 우선",
                Some("reasoning") => "계산·추론 · 유형별 점수 우선",
                Some("scheduling") => "일정 제안 · 유형별 점수 우선",
                _ => "복합 요청 · 평가 점수 우선",
            }
            .to_string(),
            Some("latency") => "최근 지연이 낮은 순".to_string(),
            _ => "지정한 우선순위".to_string(),
        };
        write!(
            html,
            "<p>{strategy} · 누적 요청 {} / {}건</p>",
            report["used"], report["limit"]
        )
        .unwrap();
        for r in rows {
            let role = match r["role"].as_str() {
                Some("primary") => "우선",
                Some("fallback") => "예비",
                _ => "후순위",
            };
            let mut status = if r["recentFailure"] == true {
                "최근 장애".to_string()
            } else {
                r["recentLatencyMs"]
                    .as_u64()
                    .map(|v| format!("{v} ms"))
                    .unwrap_or_else(|| "지연 미측정".into())
            };
            if let Some(pass) = r["arenaPassed"].as_u64() {
                let busy = if r["busy"] == true { " · 혼잡" } else { "" };
                write!(status, "{busy} · Arena {pass}/{}", plan["arena"]["total"]).unwrap();
                if let Some(n) = r["intentPassed"].as_u64() {
                    write!(status, " · 유형 {n}/{}", plan["intentTotal"]).unwrap();
                }
            }
            write!(
                html,
                "<div class=decision><b>{role}</b> {} <span>{status}</span></div>",
                r["id"].as_str().unwrap()
            )
            .unwrap();
        }
    }
    for r in plan["excluded"].as_array().into_iter().flatten() {
        write!(
            html,
            "<div class=decision><b class=warn>제외</b> {} <span>{}{}</span></div>",
            r["id"].as_str().unwrap(),
            reason(r["reason"].as_str().unwrap()),
            r["retryAfterSeconds"]
                .as_u64()
                .map(|s| format!(" · {s}초"))
                .unwrap_or_default()
        )
        .unwrap();
    }
    html.push_str("</div>");
    html
}

fn options<'a>(items: impl Iterator<Item = &'a str>, chosen: &str) -> String {
    let mut out = String::new();
    for v in items {
        let selected = if v == chosen { " selected" } else { "" };
        write!(out, "<option{selected}>{v}</option>").unwrap();
    }
    out
}

fn fields(app: &App, s: &Snapshot, f: &Editor) -> String {
    if let Some(data) = &f.rules {
        return format!(
            r#"<p>전체 고객의 규칙을 교체합니다. 누락한 고객은 비활성화됩니다.</p><textarea name="rules" spellcheck="false" aria-label="판매 규칙 JSON" required>{}</textarea>"#,
            escape(data)
        );
    }
    let current = s.rules.get(&f.customer);
    let offer = current.and_then(|a| a.models.get(&f.model));
    let posted = !f.action.is_empty();
    let price = |raw: &Option<String>, n: Option<u64>| {
        raw.as_ref()
            .map(|v| escape(v))
            .or_else(|| n.map(|n| format!("{}.{:03}", n / 1000, n % 1000)))
            .unwrap_or_default()
    };
    let input = price(&f.input_price, offer.map(|v| v.input_nano_usd));
    let output = price(&f.output_price, offer.map(|v| v.output_nano_usd));
    let margin = f
        .margin
        .as_ref()
        .map(|v| escape(v))
        .or_else(|| {
            offer.map(|o| format!("{}.{:02}", o.min_margin_bps / 100, o.min_margin_bps % 100))
        })
        .unwrap_or("15".into());
    let strategy = f
        .strategy
        .or_else(|| offer.map(|v| v.strategy))
        .unwrap_or_default();
    let arena = escape(
        &f.arena
            .clone()
            .or_else(|| offer?.arena.as_ref().map(|a| json!(a).to_string()))
            .unwrap_or_default(),
    );
    let select = |v| if strategy == v { " selected" } else { "" };
    let compact_tools = if posted {
        f.compact_tools.is_some()
    } else {
        offer.is_some_and(|o| o.compact_tools)
    };
    let local = if posted {
        f.local.is_some()
    } else {
        offer.is_some_and(|o| o.local_only)
    };
    let single = if posted {
        f.single.is_some()
    } else {
        offer.is_some_and(|o| o.no_fallback)
    };
    let regions = f
        .regions
        .clone()
        .or_else(|| offer.map(|o| o.regions.join(", ")))
        .unwrap_or_default();
    let advertised_tools = f
        .advertised_tools
        .clone()
        .or_else(|| offer.map(|o| o.advertised_tools.join(", ")))
        .unwrap_or_default();
    let providers = f
        .providers
        .clone()
        .or_else(|| offer.map(|o| o.providers.join(", ")))
        .unwrap_or_default();
    let routes = app.candidates(&f.model);
    let hints = |values: Vec<&str>| {
        values
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(", ")
    };
    let region_hint = hints(
        routes
            .iter()
            .filter_map(|r| r.model.region.as_deref())
            .collect(),
    );
    let provider_hint = hints(routes.iter().map(|r| r.model.provider_id()).collect());
    format!(
        r#"<p>단가는 100만 토큰당 USD입니다. 요청 한도는 고객의 모든 모델에 적용됩니다.</p>
    <div class="rule-fields">
    <label>입력 판매가 ($)<input type="number" name="input_price" step="0.001" min="0" max="1000000" value="{input}" required></label>
    <label>출력 판매가 ($)<input type="number" name="output_price" step="0.001" min="0" max="1000000" value="{output}" required></label>
    <label>최소 마진 (%)<input type="number" name="margin" min="0" max="100" step="0.01" value="{margin}" required></label>
    <label>고객 누적 한도 (건)<input type="number" name="limit" min="0" required value="{}"></label>
    <label>선택 전략<select name="strategy"><option value="priority"{}>지정 순서</option><option value="cost"{}>최저 원가</option><option value="latency"{}>최저 지연</option><option value="adaptive"{}>Arena 자동 선택</option></select></label>
    <label>원가 비교 시 입력 비중 (%)<input type="number" name="share" min="0" max="100" value="{}" required></label>
    <label>허용 지역<input name="regions" value="{}" placeholder="전체 지역"><small>등록 지역 · {region_hint}</small></label>
    <label>모델에 표시할 도구<input name="advertised_tools" value="{}" placeholder="전체 도구"><small>쉼표로 구분 · 실행 권한은 앱에서 검사</small></label>
    <label>허용 공급처와 순서<input name="providers" value="{}" placeholder="전체 공급처"><small>등록 공급처 · {provider_hint}</small></label>
    </div><details{open}><summary>Arena 평가 결과</summary><p>자동 선택을 쓰려면 remora arena-fit 출력 JSON을 붙여 넣으세요. 점수가 없는 모델은 제외됩니다.</p>
    <textarea name="arena" aria-label="Arena 평가 JSON" spellcheck="false">{arena}</textarea></details><p>여러 값은 쉼표로 구분하세요. 비워 두면 전역 정책을 따릅니다.</p>
    <div class="checks"><label><input type="checkbox" name="compact_tools"{}> 도구 스키마 압축</label><label><input type="checkbox" name="local"{}> 로컬 전용</label><label><input type="checkbox" name="single"{}> 장애 전환 끄기</label></div>"#,
        f.limit
            .or_else(|| current.map(|v| v.request_limit))
            .map(|v| v.to_string())
            .unwrap_or_default(),
        select(Strategy::Priority),
        select(Strategy::Cost),
        select(Strategy::Latency),
        select(Strategy::Adaptive),
        f.share
            .or_else(|| offer.map(|v| v.input_share_pct))
            .unwrap_or(50),
        escape(&regions),
        escape(&advertised_tools),
        escape(&providers),
        checked(compact_tools),
        checked(local),
        checked(single),
        open = if strategy == Strategy::Adaptive {
            " open"
        } else {
            ""
        }
    )
}
fn checked(value: bool) -> &'static str {
    if value { " checked" } else { "" }
}

pub(super) fn editor(app: &App, opt: &Options, mut posted: Option<Editor>) -> String {
    if app.customers.is_empty() {
        return "<p>고객 키를 등록하면 여기서 판매 규칙을 편집하고 시험할 수 있습니다.</p>".into();
    }
    let cat = app.catalog();
    if cat.routes.is_empty() {
        return r#"<section class="card settings"><h2>등록된 모델이 없습니다</h2><p>먼저 <a href="?page=connect" style="color:var(--accent);text-decoration:underline">연결 설정</a>에서 OpenAI, Gemini, Anthropic 또는 로컬 모델을 연결하세요.</p></section>"#.into();
    }
    let mut s = app.store.snapshot();
    let customer = posted
        .as_ref()
        .map(|v| v.customer.as_str())
        .or(opt.buyer.as_deref())
        .filter(|id| app.customers.contains_key(*id))
        .or_else(|| s.rules.keys().next().map(String::as_str))
        .unwrap_or_else(|| app.customers.keys().next().unwrap())
        .to_owned();
    let model = posted
        .as_ref()
        .map(|v| v.model.as_str())
        .or(opt.product.as_deref())
        .filter(|id| !app.candidates(id).is_empty())
        .or_else(|| {
            s.rules
                .get(&customer)?
                .models
                .keys()
                .next()
                .map(String::as_str)
        })
        .or_else(|| cat.aliases.keys().next().map(String::as_str))
        .unwrap_or(&cat.routes[0].model.id)
        .to_owned();
    let advanced = posted
        .as_ref()
        .map_or(opt.advanced == Some(true), |v| v.rules.is_some());
    let message = if let Some(f) = &posted {
        if f.customer != customer || f.model != model {
            return "<p role=alert>등록된 고객과 모델을 선택하세요.</p>".into();
        }
        match f.apply(app, &s) {
            Ok(html) => {
                if f.action != "simulate" {
                    posted = None;
                    s = app.store.snapshot();
                }
                html
            }
            Err((_, code)) => {
                if code == "stale_version" || f.action == "rollback" {
                    posted = None;
                    s = app.store.snapshot();
                }
                format!(
                    "<p role=alert class=warn>적용하지 않았습니다 · {}</p>",
                    reason(code)
                )
            }
        }
    } else {
        String::new()
    };
    let customers = options(app.customers.keys().map(String::as_str), &customer);
    let models = options(
        cat.aliases
            .keys()
            .map(String::as_str)
            .chain(cat.routes.iter().map(|r| r.model.id.as_str())),
        &model,
    );
    let f = posted.unwrap_or_else(|| Editor {
        version: s.version,
        customer,
        model,
        rules: advanced.then(|| serde_json::to_string_pretty(&s.rules).unwrap()),
        input: 1000,
        output: 300,
        ..Default::default()
    });
    let version = f.version;
    let restore = if version > 1 {
        format!(
            r#"<form class="restore" method="post" action="/console?page=routes">
        <input type="hidden" name="customer" value="{}"><input type="hidden" name="model" value="{}"><input type="hidden" name="version" value="{version}">
        <label>복원할 버전<input name="target" type="number" min="1" max="{}" value="{}" required></label>
        <button name="action" value="rollback">전체 규칙 복원</button></form>"#,
            f.customer,
            f.model,
            version - 1,
            version - 1
        )
    } else {
        String::new()
    };
    format!(
        r#"<form class="rule-scope" method="get" action="/console">
    <input type="hidden" name="page" value="routes">
    <label>고객<select name="buyer">{customers}</select></label><label>판매 모델<select name="product">{models}</select></label>
    <button name="advanced" value="false" {}>규칙 불러오기</button><button name="advanced" value="true" {}>전체 JSON</button>
    <strong>현재 버전 · v{version}</strong></form>
    <form method="post" action="/console?page=routes" class="rule-editor" autocomplete="off">
    <input type="hidden" name="customer" value="{}"><input type="hidden" name="model" value="{}">
    <input type="hidden" name="version" value="{version}"><button type="submit" hidden disabled></button>
    <section class="card"><h2>{} {} <span>{} / {}</span></h2>{}
    <div class="publish"><button class="primary" name="action" value="publish">규칙 검증 후 배포</button></div></section>
    <section class="card"><h2>{} 규칙 시뮬레이터</h2><p>같은 요청으로 현재 규칙과 변경안을 비교합니다. 호출 비용은 발생하지 않습니다.</p>
    <div class="rule-fields"><label>입력 토큰<input type="number" name="input" min="0" max="4294967295" value="{}" required></label>
    <label>출력 토큰<input type="number" name="output" min="0" max="4294967295" value="{}" required></label>
    <label>처리 지역<input name="region" placeholder="전체 허용 지역" maxlength="64" value="{}"></label>
    <label>시험 문장<input name="sample" placeholder="예시 문장만 입력하세요" value="{}" maxlength="500"></label>
    <div class="checks"><label><input type="checkbox" name="stream"{}> 스트리밍</label><label><input type="checkbox" name="tools"{}> 도구 호출</label></div></div>
    <button name="action" value="simulate">변경안 비교</button>{message}</section></form>{restore}"#,
        if advanced { "" } else { "aria-pressed=true" },
        if advanced { "aria-pressed=true" } else { "" },
        f.customer,
        f.model,
        icon("settings"),
        if advanced {
            "전체 판매 규칙"
        } else {
            "판매 규칙"
        },
        f.customer,
        f.model,
        fields(app, &s, &f),
        icon("routes"),
        f.input,
        f.output,
        escape(&f.region),
        escape(f.sample.as_deref().unwrap_or_default()),
        checked(f.stream.is_some()),
        checked(f.tools.is_some())
    )
}
pub(super) fn ledger(app: &App) -> String {
    let Ok(ledger) = app.store.ledger() else {
        return "<p class=warn>사용량 원장을 읽을 수 없습니다.</p>".into();
    };
    let rows = ledger["customers"].as_array().unwrap();
    if rows.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        r#"<section class="card table-card"><div class="heading"><h2>제품·고객별 원장 · 전체 기간 · USD</h2></div><div class="table-wrap"><table><thead><tr><th>고객</th><th>요청</th><th>입력 토큰</th><th>출력 토큰</th><th>청구</th><th>미계측</th><th>미완료</th><th>매출</th><th>보고된 원가</th><th>이익</th></tr></thead><tbody>"#,
    );
    let tokens = |v: &Value| {
        v.as_u64()
            .map(super::view::number)
            .unwrap_or_else(|| "—".into())
    };
    for r in rows {
        write!(out, "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            escape(r["customer"].as_str().unwrap()), r["requests"],
            tokens(&r["reportedInputTokens"]), tokens(&r["reportedOutputTokens"]),
            r["charged"], r["unmetered"], r["pending"], usd(&r["revenueNanoUsd"]),
            usd(&r["reportedCostNanoUsd"]), usd(&r["profitNanoUsd"])).unwrap()
    }
    out.push_str("</tbody></table></div></section>");
    out
}

#[cfg(test)]
mod tests {
    use super::decimal;
    #[test]
    fn unit_price_requires_exact_decimal_precision() {
        assert_eq!(decimal(&Some("0.001".into()), 3), Ok(1));
        assert_eq!(decimal(&Some("15.2".into()), 2), Ok(1520));
        for invalid in [
            "0.0001",
            "-1",
            "2e2",
            "NaN",
            "1.2.3",
            "18446744073709551615",
        ] {
            assert!(decimal(&Some(invalid.into()), 3).is_err());
        }
    }
}
