use super::{
    Options, charts,
    data::{Dashboard, Model, Stats},
};
use std::fmt::Write;

fn tr<'a>(en: bool, e: &'a str, k: &'a str) -> &'a str {
    if en { e } else { k }
}

pub fn number(n: u64) -> String {
    let digits = n.to_string();
    let mut result = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            result.push(',');
        }
        result.push(c);
    }
    result
}
pub fn clock(at: u64) -> String {
    format!("{:02}:{:02}", (at / 3600 + 9) % 24, (at / 60) % 60)
}
pub(super) fn icon(name: &str) -> String {
    format!(r##"<svg aria-hidden="true" class="icon"><use href="#{name}"/></svg>"##)
}
fn money(cost: f64) -> String {
    let amount = cost / 1_000_000.;
    if amount > 0. && amount < 0.01 {
        format!("${amount:.6}")
    } else {
        format!("${amount:.2}")
    }
}
fn price(s: Stats) -> String {
    if s.priced == 0 {
        "—".into()
    } else {
        money(s.cost)
    }
}
pub(super) fn latency(s: Stats) -> String {
    if s.count == 0 {
        "—".into()
    } else {
        format!("{} ms", number(s.latency().round() as u64))
    }
}

const PAGES: [(&str, &str, &str); 9] = [
    ("models", "All Models", "전체 모델"),
    ("connect", "Connect", "연결"),
    ("overview", "Overview", "현황"),
    ("requests", "Logs", "기록"),
    ("routes", "Routing", "라우팅 규칙"),
    ("usage", "Usage", "상세 사용량"),
    ("keys", "Orgs & Keys", "조직 · API 키"),
    ("kpi", "KPI", "KPI"),
    ("guide", "API Guide", "API 가이드"),
];

const PRIMARY_NAV: [(&str, &str, &str); 3] = [
    ("connect", "Connect", "연결"),
    ("overview", "Overview", "현황"),
    ("requests", "Logs", "기록"),
];

const ADVANCED_NAV: [(&str, &str, &str); 6] = [
    ("models", "All Models", "전체 모델"),
    ("routes", "Routing", "라우팅 규칙"),
    ("usage", "Usage", "상세 사용량"),
    ("keys", "Orgs & Keys", "조직 · API 키"),
    ("kpi", "KPI", "KPI"),
    ("guide", "API Guide", "API 가이드"),
];

fn menu(page: &str, d: &Dashboard, live: bool, options: &Options, en: bool) -> String {
    let search_bar = if page == "models" {
        format!(
            r#"<form class="search" method="get" action="/console" role="search">{}</form>"#,
            super::catalog::search(options)
        )
    } else {
        String::new()
    };
    let menu_aria = tr(en, "Open menu", "메뉴 열기");
    let nav_aria = tr(en, "Main", "메인");
    let mut html = format!(
        r#"<header><div class="top"><a class="logo" href="/console?page=connect">{}Remora</a>
        {search_bar}
        <input class="toggle" id="toggle" type="checkbox" aria-label="{menu_aria}"><label for="toggle">{}</label><nav aria-label="{nav_aria}">"#,
        icon("fish"),
        icon("menu")
    );
    for (key, en_name, ko_name) in PRIMARY_NAV {
        let current = if key == page { "aria-current=page" } else { "" };
        let name = tr(en, en_name, ko_name);
        write!(
            html,
            r#"<a href="?page={key}&amp;hours={}" {current}>{name}</a>"#,
            d.hours
        )
        .unwrap();
    }
    let in_advanced = ADVANCED_NAV.iter().any(|(k, _, _)| *k == page);
    let adv_cls = if in_advanced {
        r#" class="nav-more active""#
    } else {
        r#" class="nav-more""#
    };
    let more_label = tr(en, "More", "고급");
    write!(
        html,
        r#"<details{adv_cls}><summary>{more_label} {}</summary><div class="options">"#,
        icon("down")
    )
    .unwrap();
    for (key, en_name, ko_name) in ADVANCED_NAV {
        let current = if key == page { "aria-current=page" } else { "" };
        let name = tr(en, en_name, ko_name);
        write!(
            html,
            r#"<a href="?page={key}&amp;hours={}" {current}>{name}</a>"#,
            d.hours
        )
        .unwrap();
    }
    let source = if live {
        tr(en, "Live", "실시간 데이터")
    } else if options.demo == Some(true) {
        tr(en, "Demo preview", "데모 미리보기")
    } else {
        tr(en, "Sign-in required", "로그인 필요")
    };
    let live_cls = if live { "source live" } else { "source" };
    let (next_lang, lang_label) = if en {
        ("ko", "한국어")
    } else {
        ("en", "EN")
    };
    let lang_btn = format!(
        r#"<a class="lang-btn" href="?page={page}&amp;hours={}&amp;lang={next_lang}">{lang_label}</a>"#,
        d.hours
    );
    let action = if live {
        String::new()
    } else {
        let lbl = tr(en, "Sign in", "로그인");
        format!(r#"<a class="button" href="?page=connect">{lbl}</a>"#)
    };
    write!(
        html,
        r#"</div></details></nav><div class="actions"><span class="{live_cls}">{source}</span>{lang_btn}{action}</div></div></header>"#
    )
    .unwrap();
    html
}

fn controls(d: &Dashboard, page: &str, auto: bool, filters: &str, en: bool) -> String {
    let summary_lbl = if en {
        format!("Last {}h", d.hours)
    } else {
        format!("최근 {}시간", d.hours)
    };
    let refresh_lbl = tr(en, "Refresh", "새로고침");
    let mut out = format!(
        r#"<div class="controls"><details><summary>{}{summary_lbl} {}</summary><div class="options">"#,
        icon("calendar"),
        icon("down")
    );
    for hours in [1, 6, 24] {
        let item_lbl = if en {
            format!("Last {hours}h")
        } else {
            format!("최근 {hours}시간")
        };
        write!(
            out,
            r#"<a href="?page={page}&amp;hours={hours}&amp;auto={auto}{filters}">{item_lbl}</a>"#
        )
        .unwrap();
    }
    write!(out,r#"</div></details><a class="button" aria-label="{refresh_lbl}" title="{refresh_lbl}" href="?page={page}&amp;hours={}&amp;auto={auto}{filters}">{}</a></div>"#,d.hours,icon("refresh")).unwrap();
    out
}

fn metrics(d: &Dashboard, en: bool) -> String {
    let t = d.total;
    let values = [
        (
            "activity",
            tr(en, "Total Requests", "총 요청 수"),
            number(t.count),
            t.count as f64,
            d.prior.count as f64,
        ),
        (
            "success",
            tr(en, "Success Rate", "성공률"),
            if t.count == 0 {
                "—".into()
            } else {
                format!("{:.2}%", t.success())
            },
            t.success(),
            d.prior.success(),
        ),
        (
            "clock",
            tr(en, "Avg Latency", "평균 지연 시간"),
            latency(t),
            t.latency(),
            d.prior.latency(),
        ),
        (
            "cost",
            tr(en, "Estimated Cost", "추정 비용"),
            price(t),
            t.cost,
            d.prior.cost,
        ),
    ];
    let mut html = String::from("<div class=metrics>");
    for (index, (symbol, name, value, v, prior)) in values.into_iter().enumerate() {
        let diff = if index == 1 {
            v - prior
        } else {
            100. * (v / prior - 1.)
        };
        let comparison = if d.comparable && prior > 0. && (index != 3 || t.priced > 0) {
            let color = if (diff >= 0.) == (index <= 1) {
                "good"
            } else {
                "subtle"
            };
            let arrow = if diff >= 0. { "↗" } else { "↘" };
            let unit = if index == 1 { "%p" } else { "%" };
            if en {
                format!(
                    r#"<span class="{color}">{arrow} {:.1}{unit}</span> vs prior {}h"#,
                    diff.abs(),
                    d.hours
                )
            } else {
                format!(
                    r#"<span class="{color}">{arrow} {:.1}{unit}</span> 이전 {}시간 대비"#,
                    diff.abs(),
                    d.hours
                )
            }
        } else if en {
            match index {
                0 => format!("{} failovers", number(t.fallbacks)),
                1 => format!("{} succeeded", number(t.ok)),
                2 => format!("{} completed", number(t.count)),
                _ => format!("{} metered", number(t.priced)),
            }
        } else {
            match index {
                0 => format!("장애 전환 {}건", number(t.fallbacks)),
                1 => format!("성공 {}건", number(t.ok)),
                2 => format!("완료 {}건", number(t.count)),
                _ => format!("비용 확인 {}건", number(t.priced)),
            }
        };
        let spark = if t.count > 0 && (index != 3 || t.priced > 0) {
            charts::spark(d, index)
        } else {
            String::new()
        };
        write!(html,r#"<article class="card metric"><div class="metric-name">{}{name}</div><div class="value"><strong>{value}</strong>{spark}</div><div class="comparison">{comparison}</div></article>"#,icon(symbol)).unwrap();
    }
    html.push_str("</div>");
    html
}

fn status(model: &Model, en: bool) -> String {
    if let Some(seconds) = model.retry_after {
        if en {
            format!(r#"<span class="status warn">Cooldown {seconds}s</span>"#)
        } else {
            format!(r#"<span class="status warn">재시도 대기 {seconds}초</span>"#)
        }
    } else if model.ready {
        format!(
            r#"<span class="status good">{}</span>"#,
            tr(en, "Healthy", "정상")
        )
    } else {
        format!(
            r#"<span class="status warn">{}</span>"#,
            tr(en, "Check", "확인 필요")
        )
    }
}

pub(super) fn mark(m: &Model) -> String {
    let logo = match m.provider.as_str() {
        "OpenAI" => {
            r#"<svg viewBox="0 0 24 24" class="mark open"><g fill="none" stroke="currentColor" stroke-width="1.5"><ellipse cx="12" cy="12" rx="10" ry="5"/><ellipse cx="12" cy="12" rx="10" ry="5" transform="rotate(60 12 12)"/><ellipse cx="12" cy="12" rx="10" ry="5" transform="rotate(120 12 12)"/></g></svg>"#
        }
        "Anthropic" => {
            r#"<svg viewBox="0 0 24 24" class="mark claude"><path stroke="currentColor" stroke-width="2.2" d="M12 1v22M1 12h22M6.5 2.5l11 19M2.5 6.5l19 11M2.5 17.5l19-11M6.5 21.5l11-19"/></svg>"#
        }
        "Meta" => {
            r#"<svg viewBox="0 0 24 24" class="mark meta"><path fill="none" stroke="currentColor" stroke-width="2.4" d="M12 11C8 5 6 4 3 11s1 10 5 6l8-10c4-5 11 13 3 11-3 0-4-4-7-7Z"/></svg>"#
        }
        "Google" => {
            r#"<svg viewBox="0 0 24 24" class="mark gem"><path fill="currentColor" d="M12 0Q13 11 24 12 13 13 12 24 11 13 0 12 11 11 12 0"/></svg>"#
        }
        _ => return icon(if m.local { "chip" } else { "models" }),
    };
    logo.into()
}

fn models(d: &Dashboard, usage: bool, short: bool, en: bool) -> String {
    let kind = if usage { "usage" } else { "models" };
    let mut html = format!(r#"<section class="card table-card {kind}"><div class="heading">"#);
    let title = if usage {
        tr(en, "Usage by Model", "모델별 사용량")
    } else {
        tr(en, "Model Status", "모델 상태")
    };
    write!(html, "<h2>{title}</h2>").unwrap();
    if short {
        let all_lbl = tr(en, "View all", "전체 보기");
        write!(
            html,
            r#"<a class="more" href="?page=models&amp;hours={}">{all_lbl} {}</a>"#,
            d.hours,
            icon("arrow")
        )
        .unwrap();
    }
    let col_model = tr(en, "Model", "모델");
    write!(
        html,
        r#"</div><div class="table-wrap"><table><thead><tr><th>{col_model}</th>"#
    )
    .unwrap();
    if usage {
        html.push_str(tr(
            en,
            "<th>Tokens</th><th>Unreported</th><th>Metered</th><th>Failovers</th>",
            "<th>토큰 합계</th><th>사용량 미보고</th><th>비용 확인</th><th>장애 전환</th>",
        ));
    } else {
        html.push_str(tr(
            en,
            "<th>Provider</th><th>Status</th><th>Requests</th><th>Avg Latency</th>",
            "<th>공급자</th><th>상태</th><th>요청 수</th><th>평균 지연</th>",
        ));
    }
    let col_cost = tr(en, "Est. Cost", "추정 비용");
    write!(html, "<th>{col_cost}</th><th></th></tr></thead><tbody>").unwrap();
    for (index, m) in d
        .models
        .iter()
        .enumerate()
        .take(if short { 5 } else { usize::MAX })
    {
        let s = m.stats;
        write!(html,r#"<tr><td><a class="model" href="?page=models&amp;model={index}&amp;hours={}">{}<strong>{}</strong></a></td>"#,d.hours,mark(m),m.title).unwrap();
        if usage {
            let tokens = if s.reported > 0 {
                number(s.tokens)
            } else {
                "—".to_string()
            };
            write!(
                html,
                "<td>{tokens}</td><td>{}</td><td>{}</td><td>{}</td>",
                number(s.count - s.reported),
                number(s.priced),
                number(s.fallbacks)
            )
            .unwrap();
        } else {
            write!(
                html,
                "<td>{}</td><td>{}</td><td>{}</td><td>{}</td>",
                m.provider,
                status(m, en),
                number(s.count),
                latency(s)
            )
            .unwrap();
        }
        let det_lbl = tr(en, "details", "상세");
        write!(html,r#"<td>{}</td><td><a class="detail" aria-label="{} {det_lbl}" href="?page=models&amp;model={index}&amp;hours={}">{}</a></td></tr>"#,price(s),m.id,d.hours,icon("right")).unwrap();
    }
    html.push_str("</tbody></table></div>");
    if d.models.is_empty() {
        let empty = tr(en, "No models configured yet.", "표시할 모델이 없습니다.");
        write!(html, "<div class=empty>{empty}</div>").unwrap();
    }
    html.push_str("</section>");
    html
}

fn detail(d: &Dashboard, index: usize, m: &Model, opt: &Options, en: bool) -> String {
    let scope = if m.local {
        tr(en, "Local", "로컬")
    } else {
        tr(en, "External", "외부")
    };
    let back = tr(en, "Back to list", "목록으로");
    let logs_lbl = tr(en, "Request logs", "요청 기록");
    format!(
        r#"<section class="card detail-card"><div class="heading"><h2>{} {}</h2><a class="more" href="{}">{back}</a></div><code>{}</code>{}
        <dl><dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{scope}</dd><dt>{}</dt><dd>{}</dd>
        <dt>{}</dt><dd>{} / {}</dd><dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd></dl>
        <a class="button" href="?page=requests&amp;hours={}&amp;model={index}">{logs_lbl} {}</a></section>"#,
        mark(m),
        m.title,
        super::catalog::link(&Options {
            model: None,
            ..opt.clone()
        }),
        m.id,
        super::catalog::specs(m),
        tr(en, "Provider", "공급자"),
        m.provider,
        tr(en, "Runtime", "런타임"),
        m.engine,
        tr(en, "Scope", "전송 범위"),
        tr(en, "Status", "상태"),
        status(m, en),
        tr(en, "Active / Limit", "실행 / 한도"),
        m.active,
        m.parallel,
        tr(en, "Queued", "대기"),
        m.waiting,
        tr(en, "Failovers", "장애 전환"),
        m.stats.fallbacks,
        tr(en, "Avg Latency", "평균 지연"),
        latency(m.stats),
        d.hours,
        icon("arrow")
    )
}

fn requests(d: &Dashboard, opt: &Options, en: bool) -> String {
    let failed = opt.status.as_deref() == Some("failed");
    let heading = tr(en, "Recent 100 Requests", "최근 100건");
    let all_models = tr(en, "All models", "전체 모델");
    let all_results = tr(en, "All results", "전체 결과");
    let failed_lbl = tr(en, "Failed", "실패");
    let apply_lbl = tr(en, "Apply", "적용");
    let mut html = format!(
        r#"<section class="card table-card"><div class="heading"><h2>{heading}</h2><form method="get"><input type="hidden" name="page" value="requests">"#,
    );
    write!(html,r#"<input type="hidden" name="hours" value="{}"><select aria-label="Model" name="model"><option value="{}">{all_models}</option>"#,d.hours,usize::MAX).unwrap();
    for (index, m) in d.models.iter().enumerate() {
        write!(
            html,
            r#"<option value="{index}" {}>{}</option>"#,
            if opt.model == Some(index) {
                "selected"
            } else {
                ""
            },
            m.id
        )
        .unwrap();
    }
    write!(html,r#"</select><select name="status" aria-label="Status"><option value="all">{all_results}</option><option value="failed" {}>{failed_lbl}</option></select><button>{apply_lbl}</button></form></div>"#,if failed{"selected"}else{""}).unwrap();
    html.push_str(tr(
        en,
        r#"<div class="table-wrap"><table><thead><tr><th>Time (KST)</th><th>Model</th><th>Result</th><th>HTTP</th><th>Latency</th><th>Trace ID</th></tr></thead><tbody>"#,
        r#"<div class="table-wrap"><table><thead><tr><th>시각 (KST)</th><th>모델</th><th>결과</th><th>HTTP</th><th>지연</th><th>트레이스 ID</th></tr></thead><tbody>"#,
    ));
    let mut count = 0;
    for row in &d.recent {
        if (failed && row.success) || opt.model.is_some_and(|i| i != usize::MAX && i != row.model) {
            continue;
        }
        count += 1;
        let result = if row.success {
            tr(en, "OK", "성공")
        } else {
            tr(en, "Failed", "실패")
        };
        let color = if row.success { "good" } else { "warn" };
        let fallback = if row.fallback {
            tr(en, " · failover", " · 전환")
        } else {
            ""
        };
        write!(html,r#"<tr><td>{}:{:02}</td><td>{}</td><td class="{color}">{result}{fallback}</td><td>{}</td><td>{} ms</td><td><code>{}</code></td></tr>"#,clock(row.at),row.at%60,d.models[row.model].id,row.http,row.ms,row.trace).unwrap();
    }
    html.push_str("</tbody></table></div>");
    if count == 0 {
        let empty = tr(
            en,
            "No matching requests yet.",
            "조건에 맞는 요청이 없습니다.",
        );
        write!(html, "<div class=empty>{empty}</div>").unwrap();
    }
    html.push_str("</section>");
    html
}

fn routes(d: &Dashboard, en: bool) -> String {
    let heading = tr(en, "Alias Routing Order", "별칭별 라우팅 순서");
    let desc = tr(
        en,
        "Tries up to two eligible candidates matching region and request policy.",
        "지역과 요청 조건에 맞는 후보 중 최대 두 곳을 시도합니다.",
    );
    let mut html = format!(
        r#"<section class="card table-card"><div class="heading"><h2>{heading}</h2></div><p class="route">{desc}</p>"#,
    );
    let no_region = tr(en, "any region", "지역 미지정");
    for (alias, targets) in &d.aliases {
        write!(html, r#"<div class="route"><code>{alias}</code>"#).unwrap();
        for id in targets {
            if let Some(i) = d.models.iter().position(|m| m.id == *id) {
                write!(
                    html,
                    r#"{}<a href="?page=models&amp;hours={}&amp;model={i}">{id} ({})</a>"#,
                    icon("arrow"),
                    d.hours,
                    d.models[i].region.as_deref().unwrap_or(no_region)
                )
                .unwrap();
            }
        }
        html.push_str("</div>");
    }
    if d.aliases.is_empty() {
        let empty = tr(
            en,
            "No aliases configured. Requests can target fixed model IDs directly.",
            "등록된 별칭이 없습니다. 고정 모델 ID로 요청할 수 있습니다.",
        );
        write!(html, "<div class=empty>{empty}</div>").unwrap();
    }
    html.push_str("</section>");
    html
}

fn connect(live: bool, denied: bool, en: bool) -> String {
    if live {
        let text = tr(
            en,
            "Console session active (7 days)",
            "콘솔 로그인됨 (7일 유지)",
        );
        let btn = tr(en, "Sign out", "로그아웃");
        return format!(
            r#"<div class="session-strip"><span>{text}</span><form method="post" action="/console/logout"><button>{btn}</button></form></div>"#
        );
    }
    let error = if denied {
        let msg = tr(
            en,
            "Invalid operator key or expired 60s link. Run `/remora` in Manta or `remora start` for a fresh link.",
            "키가 맞지 않거나 60초 링크가 만료되었습니다. Manta에서 `/remora` 또는 `remora start`로 새 링크를 열어주세요.",
        );
        format!(r#"<p class="warn" role="alert">{msg}</p>"#)
    } else {
        String::new()
    };
    let title = tr(en, "Sign in to Remora", "Remora 로그인");
    let desc = tr(
        en,
        "Your session is not active or has expired. Run <code>/remora</code> in Manta or <code>remora start</code> to open with a 1-click sign-in link.",
        "로그인이 필요하거나 세션이 만료되었습니다. Manta에서 <code>/remora</code> 또는 <code>remora start</code> 링크로 열면 자동 로그인됩니다.",
    );
    let label = tr(
        en,
        "Operator key (manual sign-in)",
        "운영자 키 (직접 입력 시)",
    );
    let ph = tr(
        en,
        "Contents of ~/.config/remora/operator.key",
        "~/.config/remora/operator.key 내용",
    );
    let btn = tr(en, "Sign in", "로그인");
    format!(
        r#"<section class="card settings"><h2>{title}</h2><p>{desc}</p>
        <form method="post" action="/console/login" autocomplete="off"><label for="token">{label}</label><input type="password" id="token" name="token" placeholder="{ph}" required autocomplete="off">{error}<button class="primary">{btn}</button></form></section>"#
    )
}

fn guide(d: &Dashboard, en: bool) -> String {
    let id = d
        .aliases
        .first()
        .map(|v| v.0.as_str())
        .or_else(|| d.models.first().map(|m| m.id.as_str()))
        .unwrap_or("remora-gate");
    if en {
        return format!(
            r#"<section class="card settings"><h2>OpenAI &amp; Anthropic Compatible API</h2><p>Point any OpenAI client to <code>/v1</code> or Claude Code to the server root with your Bearer key.</p>
      <h3>Models</h3><code>GET /v1/models</code><h3>Chat Completions</h3><code>POST /v1/chat/completions</code><h3>Anthropic Messages</h3><code>POST /v1/messages</code>
      <pre>{{
  "model": "{id}",
  "messages": [{{"role": "user", "content": "ping"}}],
  "stream": true
}}</pre><p>Add <code>X-Remora-Local-Only: true</code> for local-only routing, or <code>X-Remora-Region: kr</code> to pin a region.</p>
      <h3>Metrics</h3><code>GET /metrics</code><p>Tracks completed requests, failovers, and reported token costs across the last 48 hours (up to 50,000 requests).</p></section>"#
        );
    }
    format!(
        r#"<section class="card settings"><h2>OpenAI · Anthropic 호환 API</h2><p>현재 서버 주소 뒤에 <code>/v1</code>을 붙여 OpenAI 클라이언트에 연결하거나, 루트 주소를 Claude Code의 <code>ANTHROPIC_BASE_URL</code>로 지정하세요.</p>
      <h3>모델 목록</h3><code>GET /v1/models</code><h3>채팅 요청</h3><code>POST /v1/chat/completions</code><h3>Anthropic 호환</h3><code>POST /v1/messages</code>
      <pre>{{
  "model": "{id}",
  "messages": [{{"role": "user", "content": "연결 확인"}}],
  "stream": true
}}</pre><p>로컬 전용 요청에는 <code>X-Remora-Local-Only: true</code> 헤더를 추가하세요.</p>
      <p>처리 지역을 제한하려면 모델 목록에 표시된 지역을 <code>X-Remora-Region: kr</code>처럼 지정하세요. 장애가 발생해도 지정한 지역 안에서만 재시도합니다.</p>
      <h3>상태와 사용량</h3><code>GET /metrics</code><p>콘솔은 완료된 요청을 최종 모델 기준으로 집계합니다. 비용과 토큰은 보고된 값만 합산하며, 최근 48시간 내 최대 50,000건을 집계합니다.</p></section>"#
    )
}

pub fn render(
    d: &Dashboard,
    options: &Options,
    live: bool,
    serving: bool,
    panel: &str,
    en: bool,
) -> String {
    let (page, en_title, ko_title) = PAGES
        .iter()
        .copied()
        .find(|(key, _, _)| Some(*key) == options.page.as_deref())
        .unwrap_or(PAGES[0]);
    let title = tr(en, en_title, ko_title);
    let auto = options.auto.unwrap_or(false);
    let mut filters = String::new();
    if let Some(index) = options.model.filter(|i| *i < d.models.len()) {
        write!(filters, "&amp;model={index}").unwrap();
    }
    if options.status.as_deref() == Some("failed") {
        filters.push_str("&amp;status=failed");
    }
    let heading = if page == "overview" {
        if serving {
            tr(en, "Serving Overview", "서빙 현황")
        } else {
            tr(en, "Usage & Cost Overview", "사용 · 비용 현황")
        }
    } else if page == "connect" {
        tr(en, "Connect AI Providers", "AI 연결 설정")
    } else {
        title
    };
    let html_lang = if en { "en" } else { "ko" };
    let mut html = format!(
        r#"<!doctype html><html lang="{html_lang}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
    <title>Remora · {title}</title><link rel="stylesheet" href="/console/style.css"><script src="/console/app.js" defer></script></head><body>{}
    {}<main class="content">"#,
        include_str!("icons.html"),
        menu(page, d, live, options, en)
    );
    let mode = if auto {
        tr(en, "Auto-refresh ON · 15s", "자동 새로고침 켜짐 · 15초")
    } else {
        tr(en, "Auto-refresh OFF", "자동 새로고침 꺼짐")
    };
    let catalog = page == "models" && options.model.is_none_or(|i| i >= d.models.len());
    if !catalog {
        write!(html, "<div class=title><h1>{heading}</h1>").unwrap();
        if matches!(page, "overview" | "usage" | "requests" | "models" | "kpi") {
            html.push_str(&controls(d, page, auto, &filters, en));
        }
        html.push_str("</div>");
    }
    if d.truncated && page != "kpi" {
        let warn = tr(
            en,
            "History limit reached — showing the latest 50,000 requests.",
            "기록 한도에 도달해 최근 50,000건만 집계했습니다.",
        );
        write!(html, "<p class=warn>{warn}</p>").unwrap();
    }
    match page {
        "models" => {
            if let Some((index, m)) = options.model.and_then(|i| d.models.get(i).map(|m| (i, m))) {
                html.push_str(&detail(d, index, m, options, en));
            } else {
                html.push_str(&super::catalog::render(d, options));
            }
        }
        "usage" => {
            html.push_str(panel);
            html.push_str(&metrics(d, en));
            html.push_str(&models(d, true, false, en));
        }
        "kpi" | "keys" => html.push_str(panel),
        "requests" => html.push_str(&requests(d, options, en)),
        "routes" => {
            html.push_str(panel);
            html.push_str(&routes(d, en));
        }
        "connect" => {
            if live && !panel.is_empty() {
                html.push_str(panel);
            }
            html.push_str(&connect(live, options.denied.unwrap_or(false), en));
        }
        "guide" => html.push_str(&guide(d, en)),
        _ => {
            html.push_str(&metrics(d, en));
            html.push_str("<div class=charts>");
            html.push_str(&charts::traffic(d, en));
            html.push_str(&charts::donut(d, en));
            html.push_str("</div>");
            html.push_str(&models(d, false, true, en));
        }
    }
    if !catalog && matches!(page, "overview" | "usage" | "requests" | "models" | "kpi") {
        let stamp = tr(en, "KST", "KST 기준");
        write!(html,r#"<footer><span>{}:{:02} {stamp}</span><a href="?page={page}&amp;hours={}&amp;auto={}{filters}">{mode}</a></footer>"#,clock(d.at),d.at%60,d.hours,!auto).unwrap();
    }
    html.push_str("</main></body></html>");
    html
}
