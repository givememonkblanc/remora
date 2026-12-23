use super::{
    Options,
    data::{Dashboard, Model},
    view::{icon, latency, mark, number},
};
use std::{collections::BTreeSet, fmt::Write};

const ORDERS: [(&str, &str); 5] = [
    ("tokens", "토큰 사용량순"),
    ("requests", "요청 많은 순"),
    ("price", "입력 가격 낮은 순"),
    ("window", "컨텍스트 긴 순"),
    ("latency", "지연 시간 짧은 순"),
];

pub(super) fn link(options: &Options) -> String {
    let query = serde_urlencoded::to_string(options).expect("flat console query");
    format!("?{}", query.replace('&', "&amp;"))
}

pub(super) fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(super) fn search(opt: &Options) -> String {
    let mut html = String::from(r#"<input type="hidden" name="page" value="models">"#);
    for (name, value) in [
        ("vendor", &opt.vendor),
        ("region", &opt.region),
        ("scope", &opt.scope),
        ("order", &opt.order),
        ("layout", &opt.layout),
    ] {
        if let Some(value) = value {
            write!(
                html,
                r#"<input type="hidden" name="{name}" value="{}">"#,
                escape(value)
            )
            .unwrap();
        }
    }
    for (name, on) in [
        ("free", opt.free),
        ("tools", opt.tools),
        ("streaming", opt.streaming),
    ] {
        if on == Some(true) {
            write!(html, r#"<input type="hidden" name="{name}" value="true">"#).unwrap();
        }
    }
    for (name, number) in [("hours", opt.hours), ("window", opt.window)] {
        if let Some(value) = number {
            write!(
                html,
                r#"<input type="hidden" name="{name}" value="{value}">"#
            )
            .unwrap();
        }
    }
    write!(html,r#"<button aria-label="검색">{}</button><input type="search" name="q" placeholder="모델 또는 공급자 검색" aria-label="모델 또는 공급자 검색" maxlength="120" value="{}">"#,
        icon("search"),escape(opt.q.as_deref().unwrap_or_default())).unwrap();
    html
}

fn matches(model: &Model, opt: &Options) -> bool {
    let query = opt.q.as_deref().unwrap_or_default().trim().to_lowercase();
    let matches_name = [&model.id, &model.title, &model.provider, &model.engine]
        .iter()
        .any(|v| v.to_lowercase().contains(&query));
    matches_name
        && opt.vendor.as_ref().is_none_or(|s| s == &model.provider)
        && opt
            .region
            .as_ref()
            .is_none_or(|r| model.region.as_ref() == Some(r))
        && opt
            .scope
            .as_deref()
            .is_none_or(|s| s == if model.local { "local" } else { "external" })
        && (opt.tools != Some(true) || model.tools)
        && (opt.streaming != Some(true) || model.streaming)
        && (opt.free != Some(true) || (model.input == Some(0.) && model.output == Some(0.)))
        && opt
            .window
            .is_none_or(|min| model.window.is_some_and(|w| w >= min))
}

fn group(out: &mut String, title: &str, symbol: &str) {
    write!(
        out,
        r#"<details open><summary>{}{title}{}</summary>"#,
        icon(symbol),
        icon("down")
    )
    .unwrap();
}

fn option(out: &mut String, label: &str, selected: bool, options: Options) {
    let active = if selected {
        r#"aria-current="true""#
    } else {
        ""
    };
    write!(
        out,
        r#"<a {active} href="{}"><span>{}</span>{label}</a>"#,
        link(&options),
        icon("check")
    )
    .unwrap();
}

fn filters(d: &Dashboard, opt: &Options) -> String {
    let mut s = format!(
        r#"<div class="filters"><div class="heading"><h2>{}필터</h2><a href="?page=models">{}초기화</a></div>"#,
        icon("settings"),
        icon("reset")
    );
    group(&mut s, "실행 환경", "server");
    for (scope, label) in [("local", "로컬"), ("external", "외부 API")] {
        let active = opt.scope.as_deref() == Some(scope);
        option(
            &mut s,
            label,
            active,
            Options {
                scope: (!active).then(|| scope.into()),
                ..opt.clone()
            },
        );
    }
    s.push_str("</details>");
    let regions: BTreeSet<_> = d
        .models
        .iter()
        .filter_map(|m| m.region.as_deref())
        .collect();
    if !regions.is_empty() {
        group(&mut s, "처리 지역", "globe");
        for region in regions {
            let active = opt.region.as_deref() == Some(region);
            option(
                &mut s,
                region,
                active,
                Options {
                    region: (!active).then(|| region.into()),
                    ..opt.clone()
                },
            );
        }
        s.push_str("</details>");
    }
    group(&mut s, "지원 기능", "tool");
    for (key, label, flag) in [
        ("tools", "도구 호출", opt.tools),
        ("stream", "스트리밍", opt.streaming),
    ] {
        let mut next = opt.clone();
        let toggled = (flag != Some(true)).then_some(true);
        if key == "tools" {
            next.tools = toggled;
        } else {
            next.streaming = toggled;
        }
        option(&mut s, label, flag == Some(true), next);
    }
    s.push_str("</details>");
    group(&mut s, "컨텍스트 길이", "layers");
    for (min, label) in [
        (32000, "32K 이상"),
        (128000, "128K 이상"),
        (1000000, "1M 이상"),
    ] {
        let active = opt.window == Some(min);
        option(
            &mut s,
            label,
            active,
            Options {
                window: (!active).then_some(min),
                ..opt.clone()
            },
        );
    }
    s.push_str("</details>");
    group(&mut s, "가격", "cost");
    let free = opt.free == Some(true);
    option(
        &mut s,
        "무료 모델",
        free,
        Options {
            free: (!free).then_some(true),
            ..opt.clone()
        },
    );
    s.push_str("</details>");
    group(&mut s, "공급자", "globe");
    let providers: BTreeSet<_> = d.models.iter().map(|m| m.provider.as_str()).collect();
    for provider in providers {
        let active = opt.vendor.as_deref() == Some(provider);
        option(
            &mut s,
            provider,
            active,
            Options {
                vendor: (!active).then(|| provider.into()),
                ..opt.clone()
            },
        );
    }
    s.push_str("</details></div>");
    s
}

fn scale(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.)
    } else if n >= 1000 {
        format!("{:.1}K", n as f64 / 1000.)
    } else {
        number(n)
    }
}

fn context(model: &Model) -> String {
    match model.window {
        Some(n) if n.is_multiple_of(1048576) => format!("{}M", n / 1048576),
        Some(n) if n.is_multiple_of(1000) => format!("{}K", n / 1000),
        Some(n) if n.is_multiple_of(1024) => format!("{}K", n / 1024),
        Some(n) => number(n),
        None => "—".into(),
    }
}

// One microdollar per token equals one dollar per million tokens.
fn unit(price: Option<f64>) -> String {
    match price {
        None => "—".into(),
        Some(0.) => "$0".into(),
        Some(n) => format!("${n}"),
    }
}

fn volume(model: &Model) -> String {
    if model.stats.reported == 0 {
        return String::new();
    }
    let peak = model
        .traffic
        .iter()
        .max()
        .copied()
        .unwrap_or_default()
        .max(1);
    let mut out =
        String::from(r#"<div class="volume"><svg viewBox="0 0 119 28" aria-hidden="true">"#);
    for (i, n) in model.traffic.iter().enumerate() {
        let h = (*n as f64 / peak as f64 * 27.).max(1.);
        write!(
            out,
            r#"<rect x="{}" y="{:.1}" width="3.6" height="{h:.1}" rx="1.2"/>"#,
            i * 5,
            28. - h
        )
        .unwrap();
    }
    write!(
        out,
        "</svg><span>{} 토큰</span></div>",
        scale(model.stats.tokens)
    )
    .unwrap();
    out
}

pub(super) fn specs(model: &Model) -> String {
    format!(
        r#"<div class="specs"><span>컨텍스트 <b>{}</b></span><span>입력 <b>{}</b> / 1M</span><span>출력 <b>{}</b> / 1M</span><span>평균 지연 <b>{}</b></span><span class="region">지역 <b>{}</b></span></div>"#,
        context(model),
        unit(model.input),
        unit(model.output),
        latency(model.stats),
        model.region.as_deref().unwrap_or("—")
    )
}

fn list_item(m: &Model, href: &str) -> String {
    let mut badges = String::new();
    if m.local {
        badges.push_str("<small>로컬</small>");
    }
    if let Some(seconds) = m.retry_after {
        write!(
            badges,
            r#"<small class="warn">재시도 대기 {seconds}초</small>"#
        )
        .unwrap();
    } else if !m.ready {
        badges.push_str(r#"<small class="warn">확인 필요</small>"#);
    }
    let description = if m.description.is_empty() {
        let mut features = vec![m.engine.as_str()];
        if m.tools {
            features.push("도구 호출");
        }
        if m.streaming {
            features.push("스트리밍");
        }
        features.join(" · ")
    } else {
        m.description.clone()
    };
    let name = if m.provider == m.title {
        m.title.clone()
    } else {
        format!("{}: {}", m.provider, m.title)
    };
    let id = if m.id == m.title {
        String::new()
    } else {
        format!("<code>{}</code>", m.id)
    };
    format!(
        r#"<a class="result" href="{href}"><div class="emblem">{}</div><div class="result-body"><div class="result-name"><h2>{name}</h2>{badges}</div>{id}<p>{description}</p>{}</div>{}</a>"#,
        mark(m),
        specs(m),
        volume(m)
    )
}

fn toolbar(d: &Dashboard, opt: &Options, count: usize) -> String {
    let order = ORDERS
        .iter()
        .find(|v| Some(v.0) == opt.order.as_deref())
        .unwrap_or(&ORDERS[0]);
    let applied = [
        opt.vendor.is_some(),
        opt.region.is_some(),
        opt.scope.is_some(),
        opt.window.is_some(),
        opt.free == Some(true),
        opt.tools == Some(true),
        opt.streaming == Some(true),
    ]
    .into_iter()
    .filter(|on| *on)
    .count();
    let suffix = if applied == 0 {
        String::new()
    } else {
        format!(" {applied}")
    };
    let mut s = format!(
        r#"<div class="catalog-head"><h1>모델 <span>{count}</span></h1>
        <label for="filter-toggle" class="filter-toggle button">{}필터{suffix}</label>
        <div class="controls"><details><summary>{}{} {}</summary><div class="options">"#,
        icon("settings"),
        icon("sort"),
        order.1,
        icon("down")
    );
    for (code, label) in ORDERS {
        let next = Options {
            order: Some(code.into()),
            ..opt.clone()
        };
        write!(s, r#"<a href="{}">{label}</a>"#, link(&next)).unwrap();
    }
    s.push_str(r#"</div></details><div class="layouts">"#);
    for (style, label) in [("list", "목록 보기"), ("table", "표로 비교")] {
        let active = if opt.layout.as_deref().unwrap_or("list") == style {
            "aria-current=true"
        } else {
            ""
        };
        let next = Options {
            layout: Some(style.into()),
            ..opt.clone()
        };
        write!(
            s,
            r#"<a {active} title="{label}" aria-label="{label}" href="{}">{}</a>"#,
            link(&next),
            icon(style)
        )
        .unwrap();
    }
    write!(s,r#"</div></div></div><div class="catalog-note">최근 {}시간 기준 · 가격은 토큰 100만 개당 USD</div>"#,d.hours).unwrap();
    s
}

pub(super) fn render(d: &Dashboard, opt: &Options) -> String {
    let mut models: Vec<_> = d
        .models
        .iter()
        .enumerate()
        .filter(|(_, m)| matches(m, opt))
        .collect();
    match opt.order.as_deref() {
        Some("price") => models.sort_by(|a, b| {
            a.1.input
                .unwrap_or(f64::INFINITY)
                .total_cmp(&b.1.input.unwrap_or(f64::INFINITY))
        }),
        Some("window") => models.sort_by_key(|(_, m)| std::cmp::Reverse(m.window)),
        Some("latency") => models.sort_by_key(|(_, m)| {
            if m.stats.count == 0 {
                u64::MAX
            } else {
                m.stats.latency().round() as u64
            }
        }),
        Some("requests") => models.sort_by_key(|(_, m)| std::cmp::Reverse(m.stats.count)),
        _ => models.sort_by_key(|(_, m)| std::cmp::Reverse(m.stats.tokens)),
    }
    let mut html = format!(
        r#"<div class="catalog"><input id="filter-toggle" type="checkbox" aria-label="필터 열기">{}<section class="results">{}"#,
        filters(d, opt),
        toolbar(d, opt, models.len())
    );
    let table = opt.layout.as_deref() == Some("table");
    let empty = models.is_empty();
    if empty {
        html.push_str(r#"<div class="empty">조건에 맞는 모델이 없습니다.<a class="more" href="?page=models">모든 모델 보기</a></div>"#);
    } else if table {
        html.push_str(r#"<div class="table-wrap"><table><thead><tr><th>모델</th><th>지역</th><th>컨텍스트</th><th>입력 / 1M</th><th>출력 / 1M</th><th>평균 지연</th><th>토큰 사용량</th></tr></thead><tbody>"#);
    }
    for (i, m) in models {
        let href = link(&Options {
            model: Some(i),
            ..opt.clone()
        });
        if table {
            let tokens = if m.stats.reported == 0 {
                "—".into()
            } else {
                number(m.stats.tokens)
            };
            write!(html,r#"<tr><td><a class="model" href="{href}">{}<strong>{}</strong></a></td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{tokens}</td></tr>"#,mark(m),m.title,m.region.as_deref().unwrap_or("—"),context(m),unit(m.input),unit(m.output),latency(m.stats)).unwrap();
        } else {
            html.push_str(&list_item(m, &href));
        }
    }
    if table && !empty {
        html.push_str("</tbody></table></div>");
    }
    html.push_str("</section></div>");
    html
}
