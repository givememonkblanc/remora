use super::{
    Options, charts,
    data::{Dashboard, Model, Stats},
};
use std::fmt::Write;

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

const PAGES: [(&str, &str); 8] = [
    ("models", "모델"),
    ("overview", "개요"),
    ("requests", "요청 기록"),
    ("usage", "사용량"),
    ("routes", "라우팅"),
    ("kpi", "KPI"),
    ("guide", "API 가이드"),
    ("connect", "연결 설정"),
];

fn menu(page: &str, d: &Dashboard, live: bool, options: &Options) -> String {
    let mut html = format!(
        r#"<header><div class="top"><a class="logo" href="/console">{}Remora</a>
        <form class="search" method="get" action="/console" role="search">{}</form>
        <input class="toggle" id="toggle" type="checkbox" aria-label="메뉴 열기"><label for="toggle">{}</label><nav aria-label="메인">"#,
        icon("fish"),
        super::catalog::search(options),
        icon("menu")
    );
    for (key, name) in PAGES.iter().take(7) {
        let current = if *key == page {
            "aria-current=page"
        } else {
            ""
        };
        write!(
            html,
            r#"<a href="?page={key}&amp;hours={}" {current}>{name}</a>"#,
            d.hours
        )
        .unwrap();
    }
    let source = if live {
        "실시간 데이터"
    } else {
        "데모 데이터"
    };
    let action = if live {
        "연결 설정"
    } else {
        "게이트웨이 연결"
    };
    write!(html,r#"</nav><div class="actions"><span class="source">{source}</span><a class="button" href="?page=connect">{action}</a></div></div></header>"#).unwrap();
    html
}

fn controls(d: &Dashboard, page: &str, auto: bool, filters: &str) -> String {
    let mut out = format!(
        r#"<div class="controls"><details><summary>{}최근 {}시간 {}</summary><div class="options">"#,
        icon("calendar"),
        d.hours,
        icon("down")
    );
    for hours in [1, 6, 24] {
        write!(
            out,
            r#"<a href="?page={page}&amp;hours={hours}&amp;auto={auto}{filters}">최근 {hours}시간</a>"#
        )
        .unwrap();
    }
    write!(out,r#"</div></details><a class="button" aria-label="새로고침" title="새로고침" href="?page={page}&amp;hours={}&amp;auto={auto}{filters}">{}</a></div>"#,d.hours,icon("refresh")).unwrap();
    out
}

fn metrics(d: &Dashboard) -> String {
    let t = d.total;
    let values = [
        (
            "activity",
            "총 요청 수",
            number(t.count),
            t.count as f64,
            d.prior.count as f64,
        ),
        (
            "success",
            "성공률",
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
            "평균 지연 시간",
            latency(t),
            t.latency(),
            d.prior.latency(),
        ),
        ("cost", "추정 비용", price(t), t.cost, d.prior.cost),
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
            format!(
                r#"<span class="{color}">{arrow} {:.1}{unit}</span> 이전 {}시간 대비"#,
                diff.abs(),
                d.hours
            )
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

fn status(model: &Model) -> String {
    if let Some(seconds) = model.retry_after {
        format!(r#"<span class="status warn">재시도 대기 {seconds}초</span>"#)
    } else if model.ready {
        r#"<span class="status good">정상</span>"#.into()
    } else {
        r#"<span class="status warn">확인 필요</span>"#.into()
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

fn models(d: &Dashboard, usage: bool, short: bool) -> String {
    let kind = if usage { "usage" } else { "models" };
    let mut html = format!(r#"<section class="card table-card {kind}"><div class="heading">"#);
    let title = if usage {
        "모델별 사용량"
    } else {
        "모델 상태"
    };
    write!(html, "<h2>{title}</h2>").unwrap();
    if short {
        write!(
            html,
            r#"<a class="more" href="?page=models&amp;hours={}">전체 보기 {}</a>"#,
            d.hours,
            icon("arrow")
        )
        .unwrap();
    }
    html.push_str(r#"</div><div class="table-wrap"><table><thead><tr><th>모델</th>"#);
    if usage {
        html.push_str(
            "<th>토큰 합계</th><th>사용량 미보고</th><th>비용 확인</th><th>장애 전환</th>",
        );
    } else {
        html.push_str("<th>공급자</th><th>상태</th><th>요청 수</th><th>평균 지연</th>");
    }
    html.push_str("<th>추정 비용</th><th></th></tr></thead><tbody>");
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
                status(m),
                number(s.count),
                latency(s)
            )
            .unwrap();
        }
        write!(html,r#"<td>{}</td><td><a class="detail" aria-label="{} 상세" href="?page=models&amp;model={index}&amp;hours={}">{}</a></td></tr>"#,price(s),m.id,d.hours,icon("right")).unwrap();
    }
    html.push_str("</tbody></table></div>");
    if d.models.is_empty() {
        html.push_str("<div class=empty>표시할 모델이 없습니다.</div>");
    }
    html.push_str("</section>");
    html
}

fn detail(d: &Dashboard, index: usize, m: &Model, opt: &Options) -> String {
    let scope = if m.local { "로컬" } else { "외부" };
    format!(
        r#"<section class="card detail-card"><div class="heading"><h2>{} {}</h2><a class="more" href="{}">목록으로</a></div><code>{}</code>{}
        <dl><dt>공급자</dt><dd>{}</dd><dt>런타임</dt><dd>{}</dd><dt>전송 범위</dt><dd>{scope}</dd><dt>상태</dt><dd>{}</dd>
        <dt>실행 / 한도</dt><dd>{} / {}</dd><dt>대기</dt><dd>{}</dd><dt>장애 전환</dt><dd>{}</dd><dt>평균 지연</dt><dd>{}</dd></dl>
        <a class="button" href="?page=requests&amp;hours={}&amp;model={index}">요청 기록 {}</a></section>"#,
        mark(m),
        m.title,
        super::catalog::link(&Options {
            model: None,
            ..opt.clone()
        }),
        m.id,
        super::catalog::specs(m),
        m.provider,
        m.engine,
        status(m),
        m.active,
        m.parallel,
        m.waiting,
        m.stats.fallbacks,
        latency(m.stats),
        d.hours,
        icon("arrow")
    )
}

fn requests(d: &Dashboard, opt: &Options) -> String {
    let failed = opt.status.as_deref() == Some("failed");
    let mut html = String::from(
        r#"<section class="card table-card"><div class="heading"><h2>최근 100건</h2><form method="get"><input type="hidden" name="page" value="requests">"#,
    );
    write!(html,r#"<input type="hidden" name="hours" value="{}"><select aria-label="모델" name="model"><option value="{}">전체 모델</option>"#,d.hours,usize::MAX).unwrap();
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
    write!(html,r#"</select><select name="status" aria-label="결과"><option value="all">전체 결과</option><option value="failed" {}>실패</option></select><button>적용</button></form></div>"#,if failed{"selected"}else{""}).unwrap();
    html.push_str(r#"<div class="table-wrap"><table><thead><tr><th>시각 (KST)</th><th>모델</th><th>결과</th><th>HTTP</th><th>지연</th><th>트레이스 ID</th></tr></thead><tbody>"#);
    let mut count = 0;
    for row in &d.recent {
        if (failed && row.success) || opt.model.is_some_and(|i| i != usize::MAX && i != row.model) {
            continue;
        }
        count += 1;
        let result = if row.success { "성공" } else { "실패" };
        let color = if row.success { "good" } else { "warn" };
        let fallback = if row.fallback { " · 전환" } else { "" };
        write!(html,r#"<tr><td>{}:{:02}</td><td>{}</td><td class="{color}">{result}{fallback}</td><td>{}</td><td>{} ms</td><td><code>{}</code></td></tr>"#,clock(row.at),row.at%60,d.models[row.model].id,row.http,row.ms,row.trace).unwrap();
    }
    html.push_str("</tbody></table></div>");
    if count == 0 {
        html.push_str("<div class=empty>조건에 맞는 요청이 없습니다.</div>");
    }
    html.push_str("</section>");
    html
}

fn routes(d: &Dashboard) -> String {
    let mut html = String::from(
        r#"<section class="card table-card"><div class="heading"><h2>별칭별 라우팅 순서</h2></div><p class="route">지역과 요청 조건에 맞는 후보 중 최대 두 곳을 시도합니다.</p>"#,
    );
    for (alias, targets) in &d.aliases {
        write!(html, r#"<div class="route"><code>{alias}</code>"#).unwrap();
        for id in targets {
            if let Some(i) = d.models.iter().position(|m| m.id == *id) {
                write!(
                    html,
                    r#"{}<a href="?page=models&amp;hours={}&amp;model={i}">{id} ({})</a>"#,
                    icon("arrow"),
                    d.hours,
                    d.models[i].region.as_deref().unwrap_or("지역 미지정")
                )
                .unwrap();
            }
        }
        html.push_str("</div>");
    }
    if d.aliases.is_empty() {
        html.push_str(
            "<div class=empty>등록된 별칭이 없습니다. 고정 모델 ID로 요청할 수 있습니다.</div>",
        );
    }
    html.push_str("</section>");
    html
}

fn connect(live: bool, denied: bool) -> String {
    if live {
        return r#"<section class="card settings"><h2>게이트웨이 연결됨</h2><p>이 브라우저의 콘솔 세션은 로그인 후 30분간 유효합니다.</p><form method="post" action="/console/logout"><button>연결 해제</button></form></section>"#.into();
    }
    let error = if denied {
        r#"<p class="warn" role="alert">인증에 실패했습니다. 게이트웨이 키를 확인하세요.</p>"#
    } else {
        ""
    };
    format!(
        r#"<section class="card settings"><h2>게이트웨이 연결</h2><p>현재 화면은 데모 데이터입니다. 이 서버의 운영자 키로 로그인하면 실제 요청과 모델 상태를 확인할 수 있습니다.</p>
        <form method="post" action="/console/login" autocomplete="off"><label for="token">운영자 키</label><input type="password" id="token" name="token" placeholder="운영자 키 입력" required autocomplete="off">{error}<button class="primary">연결</button></form></section>"#
    )
}

fn guide(d: &Dashboard) -> String {
    let id = d
        .aliases
        .first()
        .map(|v| v.0.as_str())
        .or_else(|| d.models.first().map(|m| m.id.as_str()))
        .unwrap_or("chat");
    format!(
        r#"<section class="card settings"><h2>OpenAI 호환 API</h2><p>현재 서버 주소 뒤에 <code>/v1</code>을 붙여 클라이언트의 기본 URL로 지정하세요. API 인증에는 Bearer 키가 필요합니다.</p>
      <h3>모델 목록</h3><code>GET /v1/models</code><h3>채팅 요청</h3><code>POST /v1/chat/completions</code>
      <pre>{{
  "model": "{id}",
  "messages": [{{"role": "user", "content": "연결 확인"}}],
  "stream": true
}}</pre><p>로컬 전용 요청에는 <code>X-Remora-Local-Only: true</code> 헤더를 추가하세요.</p>
      <p>처리 지역을 제한하려면 모델 목록에 표시된 지역을 <code>X-Remora-Region: kr</code>처럼 지정하세요. 장애가 발생해도 지정한 지역 안에서만 재시도합니다.</p>
      <h3>상태와 사용량</h3><code>GET /metrics</code><p>콘솔은 완료된 요청을 최종 모델 기준으로 집계합니다. 비용과 토큰은 보고된 값만 합산하며, 최근 48시간 내 최대 50,000건을 집계합니다.</p></section>"#
    )
}

pub fn render(d: &Dashboard, options: &Options, live: bool, serving: bool, panel: &str) -> String {
    let (page, title) = PAGES
        .iter()
        .copied()
        .find(|(key, _)| Some(*key) == options.page.as_deref())
        .unwrap_or(PAGES[0]);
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
            "서빙 개요"
        } else {
            "게이트웨이 개요"
        }
    } else {
        title
    };
    let mut html = format!(
        r#"<!doctype html><html lang="ko"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
    <title>Remora · {title}</title><link rel="stylesheet" href="/console/style.css"></head><body>{}
    {}<main class="content">"#,
        include_str!("icons.html"),
        menu(page, d, live, options)
    );
    let mode = if auto {
        "자동 새로고침 켜짐 · 15초"
    } else {
        "자동 새로고침 꺼짐"
    };
    let catalog = page == "models" && options.model.is_none_or(|i| i >= d.models.len());
    if !catalog {
        write!(html, "<div class=title><h1>{heading}</h1>").unwrap();
        if matches!(page, "overview" | "usage" | "requests" | "models" | "kpi") {
            html.push_str(&controls(d, page, auto, &filters));
        }
        html.push_str("</div>");
    }
    if d.truncated && page != "kpi" {
        html.push_str("<p class=warn>기록 한도에 도달해 최근 50,000건만 집계했습니다.</p>");
    }
    match page {
        "models" => {
            if let Some((index, m)) = options.model.and_then(|i| d.models.get(i).map(|m| (i, m))) {
                html.push_str(&detail(d, index, m, options));
            } else {
                html.push_str(&super::catalog::render(d, options));
            }
        }
        "usage" => {
            html.push_str(panel);
            html.push_str(&metrics(d));
            html.push_str(&models(d, true, false));
        }
        "kpi" => html.push_str(panel),
        "requests" => html.push_str(&requests(d, options)),
        "routes" => {
            html.push_str(panel);
            html.push_str(&routes(d));
        }
        "connect" => {
            if live && !panel.is_empty() {
                html.push_str(panel);
            }
            html.push_str(&connect(live, options.denied.unwrap_or(false)));
        }
        "guide" => html.push_str(&guide(d)),
        _ => {
            html.push_str(&metrics(d));
            html.push_str("<div class=charts>");
            html.push_str(&charts::traffic(d));
            html.push_str(&charts::donut(d));
            html.push_str("</div>");
            html.push_str(&models(d, false, true));
        }
    }
    if !catalog && matches!(page, "overview" | "usage" | "requests" | "models" | "kpi") {
        write!(html,r#"<footer><span>{}:{:02} KST 기준</span><a href="?page={page}&amp;hours={}&amp;auto={}{filters}">{mode}</a></footer>"#,clock(d.at),d.at%60,d.hours,!auto).unwrap();
    }
    html.push_str("</main></body></html>");
    html
}
