use super::{
    data::{Dashboard, POINTS, Stats},
    view::{clock, number},
};
use std::fmt::Write;

pub const COLORS: [&str; 6] = [
    "#9196ff", "#50c5b4", "#70aaff", "#efb773", "#d28ce6", "#87909e",
];

fn path(values: &[f64], width: f64, height: f64, low: f64, high: f64) -> String {
    let mut line = String::new();
    let mut last = 0.;
    let dx = width / (values.len() - 1) as f64;
    for (i, v) in values.iter().enumerate() {
        let x = i as f64 * dx;
        let y = height * (1. - (v - low) / (high - low).max(f64::EPSILON));
        if i == 0 {
            write!(line, "M0 {y:.2}").unwrap();
        } else {
            let bend = dx * 0.38;
            write!(
                line,
                " C{:.2} {last:.2} {:.2} {y:.2} {x:.2} {y:.2}",
                x - dx + bend,
                x - bend
            )
            .unwrap();
        }
        last = y;
    }
    line
}

fn curve(id: &str, line: &str, color: &str, w: u32, h: u32, opacity: f32) -> String {
    format!(
        r##"<defs><linearGradient id="{id}" x1="0" x2="0" y1="0" y2="1"><stop stop-color="{color}" stop-opacity="{opacity}"/><stop offset="1" stop-color="{color}" stop-opacity="0"/></linearGradient></defs>
    <path fill="url(#{id})" d="{line} L{w} {h}H0Z"/><path d="{line}" fill="none" stroke="{color}" stroke-width="2" stroke-linecap="round" vector-effect="non-scaling-stroke"/>"##
    )
}

pub fn spark(d: &Dashboard, metric: usize) -> String {
    let values: Vec<_> = d
        .series
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let (a, b) = (pair[0], pair[1]);
            let n = (a.count + b.count).max(1) as f64;
            match metric {
                0 => a.count as f64 + b.count as f64,
                1 => (a.ok + b.ok) as f64 / n,
                2 => (a.ms + b.ms) as f64 / n,
                _ => a.cost + b.cost,
            }
        })
        .collect();
    let low = values.iter().copied().fold(f64::INFINITY, f64::min);
    let high = values.iter().copied().fold(0., f64::max);
    let line = path(&values, 94., 32., low - (high - low) * 0.12, high);
    let color = COLORS[metric];
    let curve = curve(&format!("small{metric}"), &line, color, 94, 40, 0.27);
    format!(
        r#"<svg aria-hidden="true" class="spark" viewBox="-2 -3 100 46" preserveAspectRatio="none">{curve}</svg>"#
    )
}

pub fn traffic(d: &Dashboard, en: bool) -> String {
    let peak = d
        .series
        .iter()
        .map(|s| s.count)
        .max()
        .unwrap_or_default()
        .max(4);
    let base = 10_u64.pow((peak / 4).ilog10());
    let step = [1, 2, 3, 4, 5, 6, 8, 10, 15]
        .into_iter()
        .map(|n| n * base)
        .find(|v| v * 4 >= peak)
        .unwrap();
    let high = step * 4;
    let (heading, total_lbl, local_lbl, empty_lbl, aria_lbl, tip_total, tip_local) = if en {
        (
            "Request Volume",
            "Total",
            "Local",
            "No completed requests in the selected period.",
            "Total and local request counts",
            "Total",
            "Local",
        )
    } else {
        (
            "요청 추이",
            "전체 요청",
            "로컬 요청",
            "선택한 기간에 완료된 요청이 없습니다.",
            "전체 및 로컬 요청 수",
            "전체",
            "로컬",
        )
    };
    let mut html = format!(
        r#"<section class="card traffic"><div class="heading"><h2>{heading}</h2><div class="legend"><span>{total_lbl}</span><span>{local_lbl}</span></div></div>"#
    );
    if d.total.count == 0 {
        write!(html, r#"<div class="empty">{empty_lbl}</div></section>"#).unwrap();
        return html;
    }
    html.push_str(r#"<div class="plot"><div class="axis-y">"#);
    for i in (0..5).rev() {
        write!(html, "<span>{}</span>", number(step * i)).unwrap();
    }
    write!(
        html,
        r#"</div><svg role="img" aria-label="{aria_lbl}" viewBox="0 0 640 200" preserveAspectRatio="none">"#
    )
    .unwrap();
    for y in [0, 50, 100, 150, 200] {
        write!(html, r#"<path class="grid" d="M0 {y}H640"/>"#).unwrap();
    }
    let lines: [fn(&Stats) -> u64; 2] = [|s| s.count, |s| s.local];
    for (index, measure) in lines.iter().enumerate() {
        let values: Vec<_> = d.series.iter().map(|s| measure(s) as f64).collect();
        let line = path(&values, 640., 200., 0., high as f64);
        html.push_str(&curve(
            &format!("line{index}"),
            &line,
            COLORS[index],
            640,
            200,
            if index == 0 { 0.24 } else { 0.12 },
        ));
    }
    for (i, item) in d.series.iter().enumerate() {
        let x = 640. * i as f64 / (POINTS - 1) as f64;
        let tip = (x - 60.).clamp(0., 520.);
        let stamp = clock(d.start + d.hours * 3600 * i as u64 / POINTS as u64);
        let y = 200. - 200. * item.count as f64 / high as f64;
        write!(
            html,
            r#"<g class="point"><rect x="{}" y="0" width="14" height="200" fill="transparent"/><g class="tip"><path d="M{x} 0V200" stroke="currentColor" stroke-dasharray="4 4"/><circle cx="{x}" cy="{y}" r="4"/><g transform="translate({tip},4)"><rect width="120" height="63" rx="6"/><text x="10" y="17">{stamp}</text><text x="10" y="35">{tip_total} {}</text><text x="10" y="52">{tip_local} {}</text></g></g></g>"#,
            x - 7.,
            number(item.count),
            number(item.local)
        )
        .unwrap();
    }
    html.push_str(r#"</svg><div class="axis-x">"#);
    for i in 0..7 {
        write!(
            html,
            "<span>{}</span>",
            clock(d.start + d.hours * 3600 * i / 6)
        )
        .unwrap();
    }
    html.push_str("</div></div></section>");
    html
}

pub fn donut(d: &Dashboard, en: bool) -> String {
    let mut sorted: Vec<_> = d
        .models
        .iter()
        .filter(|m| m.stats.count > 0)
        .map(|m| (m.title.as_str(), m.stats.count))
        .collect();
    sorted.sort_by_key(|v| std::cmp::Reverse(v.1));
    let count = sorted.len();
    if count > 6 {
        let rest = sorted.split_off(5).iter().map(|s| s.1).sum();
        sorted.push((if en { "Other" } else { "기타" }, rest));
    }
    let (heading, empty_lbl, unit_lbl, models_lbl) = if en {
        (
            "Share by Model",
            "No models have served requests yet.",
            " reqs",
            "models",
        )
    } else {
        (
            "모델별 요청 비중",
            "요청을 처리한 모델이 없습니다.",
            "건",
            "모델",
        )
    };
    let mut html = format!(r#"<section class="card share"><h2>{heading}</h2>"#);
    if count == 0 {
        write!(html, r#"<div class="empty">{empty_lbl}</div></section>"#).unwrap();
        return html;
    }
    html.push_str(
        r#"<div class="split"><div class="ring"><svg viewBox="0 0 180 180" aria-hidden="true">"#,
    );
    let mut legend = String::new();
    let mut offset = 0.;
    for (i, (name, n)) in sorted.iter().enumerate() {
        let color = COLORS[i];
        let pct = *n as f64 / d.total.count as f64 * 100.;
        let gap = if count == 1 {
            0.
        } else {
            0.46_f64.min(pct / 3.)
        };
        write!(
            html,
            r#"<circle cx="90" cy="90" r="74" transform="rotate(-90 90 90)" pathLength="100" stroke="{color}" stroke-width="19" fill="none" stroke-dasharray="{:.4} 100" stroke-dashoffset="-{offset:.4}"><title>{name} · {}{unit_lbl}</title></circle>"#,
            pct - gap,
            number(*n)
        )
        .unwrap();
        write!(
            legend,
            r#"<li><svg viewBox="0 0 10 10"><circle cx="5" cy="5" r="5" fill="{color}"/></svg><span title="{name}">{name}</span><b>{pct:.1}%</b></li>"#
        )
        .unwrap();
        offset += pct;
    }
    write!(
        html,
        r#"</svg><div><strong>{count}</strong>{models_lbl}</div></div><ul>{legend}</ul></div></section>"#
    )
    .unwrap();
    html
}
