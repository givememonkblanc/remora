use super::{
    now,
    view::{icon, number},
};
use crate::{App, bench::Report, store::kpi::Stats};
use std::fmt::Write;

fn pct(v: Option<f64>) -> String {
    v.map(|n| format!("{n:.2}%")).unwrap_or_else(|| "—".into())
}
fn ms(v: Option<u64>) -> String {
    v.map(|n| format!("{:.3} ms", n as f64 / 1000.))
        .unwrap_or_else(|| "—".into())
}

fn benchmark(r: &Report) -> String {
    let mut out = String::new();
    let status = if r.matched_load {
        "부하 조건 일치"
    } else {
        "요청률 미달 또는 오류 · 지연 비교 보류"
    };
    write!(out,r#"<p>최근 실행 · {}초 전 · {} · 각 {}건 · 목표 {} RPS · 동시 {}개 · {status}</p>
    <div class="table-wrap"><table><thead><tr><th>호출 경로</th><th>성공</th><th>성공 RPS</th><th>P50</th><th>P95</th><th>P99</th></tr></thead><tbody>"#,
        now().saturating_sub(r.at),r.profile,r.options.requests,r.options.rps,r.options.concurrency).unwrap();
    for (name, s) in [("모의 공급처 직결", &r.direct), ("Remora 경유", &r.routed)] {
        write!(
            out,
            "<tr><td>{name}</td><td>{}</td><td>{:.1}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            s.succeeded,
            s.successful_rps,
            ms(s.p50_us),
            ms(s.p95_us),
            ms(s.p99_us)
        )
        .unwrap();
    }
    let delta = r
        .p95_delta_us
        .filter(|_| r.matched_load)
        .map(|n| format!("{:+.3} ms", n as f64 / 1000.))
        .unwrap_or_else(|| "—".into());
    write!(out,"</tbody></table></div><p>P95 차이 <b>{delta}</b> · 모의 원가 절감률 {} · 모의 매출총이익률 {}</p><div class=checks>",pct(r.savings_pct),pct(r.margin_pct)).unwrap();
    for (name, ok) in [
        ("503 장애 전환", r.failover_ok),
        ("지역 차단", r.region_blocked),
        ("중복 차단", r.duplicate_blocked),
    ] {
        let (color, text) = if ok {
            ("good", "통과")
        } else {
            ("warn", "실패")
        };
        write!(out, "<span class={color}>{name} · {text}</span>").unwrap();
    }
    out.push_str("</div>");
    out
}

pub(super) fn render(app: &App, live: bool, hours: u64) -> String {
    if app.serving {
        return "<p>고객 원장과 벤치마크는 Remora 라우터에서 확인하세요.</p>".into();
    }
    let s = if live {
        match app.store.kpis(hours) {
            Ok(stats) => stats,
            Err(_) => return "<p class=warn>고객 원장 집계에 실패했습니다.</p>".into(),
        }
    } else {
        Stats::default()
    };
    let mut out = String::new();
    let scope = if !live {
        "운영자 키로 연결하면 고객 원장과 로컬 시험 결과를 볼 수 있습니다.".to_string()
    } else {
        format!(
            "{} · 고객 요청 {}건 · 미완료 {}건 · 미계측 {}건 · 원가 미확인 시도 {}건",
            if app.store.persistent() {
                "고객 원장"
            } else {
                "메모리 원장 · 임시 데이터"
            },
            number(s.requests as u64),
            s.requests - s.completed,
            s.unmetered,
            s.missing_costs
        )
    };
    write!(
        out,
        "<p class=subtle>{scope}</p><div class=\"metrics kpi-metrics\">"
    )
    .unwrap();
    for (symbol, name, actual, early, goal, samples) in [
        (
            "cost",
            "매입 원가 절감률",
            s.savings_pct,
            15.,
            30.,
            format!("동일 모델 단가 비교 {}건", s.compared),
        ),
        (
            "usage",
            "매출총이익률",
            s.margin_pct,
            15.,
            25.,
            format!("청구 {}건", s.charged),
        ),
        (
            "success",
            "요청 성공률",
            s.success_pct,
            99.9,
            99.99,
            format!("성공 {} / {}건", s.successful, s.completed),
        ),
        (
            "routes",
            "장애 전환 성공률",
            s.recovery_pct,
            95.,
            99.9,
            format!("복구 {} / {}건", s.recovered, s.fallbacks),
        ),
    ] {
        let bar=actual.map(|v|format!(r#"<progress aria-label="{name} 연간 목표 대비" value="{}" max="{goal}"></progress>"#,v.clamp(0.,goal))).unwrap_or_else(||"<div class=empty-bar></div>".into());
        write!(out,r#"<article class="card metric"><div class="metric-name">{}{name}</div><div class=value><strong>{}</strong></div>{bar}<p>{samples}</p><small>3개월 {early}% · 1년 {goal}%</small></article>"#,icon(symbol),pct(actual)).unwrap();
    }
    let breach = if s.audited > 0 {
        format!("{}건 / {}건", s.breaches, s.audited)
    } else {
        "—".into()
    };
    write!(out,r#"</div><section class="card kpi-box"><h2>라우팅 효율</h2><div class="kpi-line"><span>절감 가능액 중 실제 절감 비율</span><b>{}</b><span>목표 95%</span></div>
    <div class="kpi-line"><span>최저 원가 선택률</span><b>{}</b><span>목표 99%</span></div>
    <div class="kpi-line"><span>최소 마진 위반 / 검사</span><b>{breach}</b><span>목표 0건</span></div>
    <p>동일 모델 ID와 처리 지역에서 두 곳 이상을 선택할 수 있었던 단일 시도 청구 건을 비교합니다. 기준 원가는 자동 정렬 전 첫 공급처의 단가로 계산합니다. 원가나 매출이 미확정이면 전체 이익률을 표시하지 않습니다.</p></section>"#,pct(s.capture_pct),pct(s.cheapest_pct)).unwrap();
    if live {
        write!(out, r#"<section class="card kpi-box"><h2>전체 호출 사용량</h2>
          <div class="kpi-line"><span>보고된 매입 원가</span><b>{}</b><span>검토·재시도 포함</span></div>
          <div class="kpi-line"><span>입력 토큰</span><b>{}</b><span>출력 {}개</span></div>
          <div class="kpi-line"><span>공급자 시도</span><b>{}건</b><span>검토 {}건 포함</span></div>
          <p>사용량이 누락된 호출은 합계에서 빠집니다. 같은 과제의 기준 실행과 비교한 비용·토큰 절감률은 Arena에서 확인합니다.</p></section>"#,
          super::control::usd(&serde_json::json!(s.reported_cost_nano_usd)),
          number(s.reported_input_tokens as u64),number(s.reported_output_tokens as u64),
          number(s.attempts as u64),number(s.reviews as u64)).unwrap();
        let w = app.store.writer_stats();
        let storage = if app.store.persistent() {
            "WAL · FULL"
        } else {
            "메모리"
        };
        write!(out,r#"<section class="card kpi-box" id="ledger-performance"><div class="heading"><h2>SQLite 원장</h2><span class="subtle">{storage} · 시작 후 누적</span></div>"#).unwrap();
        if !app.store.writable() {
            out.push_str(
                r#"<p class="warn">기록 중단 · 미완료 거래와 저장 장치를 확인하세요.</p>"#,
            );
        }
        if w.transactions == 0 {
            out.push_str("<p>아직 완료된 원장 작업이 없습니다.</p>");
        } else {
            let avg = |us: u64, n: u64| us as f64 / n as f64 / 1000.;
            for (label, value, unit) in [
                ("기록 전 평균 대기", avg(w.queue_us, w.operations), "작업당"),
                ("평균 SQL 실행", avg(w.sql_us, w.transactions), "묶음당"),
                ("평균 커밋", avg(w.commit_us, w.transactions), "묶음당"),
                ("최장 커밋", w.max_commit_us as f64 / 1000., "최댓값"),
            ] {
                write!(out,r#"<div class="kpi-line"><span>{label}</span><b>{value:.3} ms</b><span>{unit}</span></div>"#).unwrap();
            }
            write!(
                out,
                "<p>작업 {}개 · 트랜잭션 {}개 · 최대 묶음 {}개</p>",
                number(w.operations),
                number(w.transactions),
                w.max_batch
            )
            .unwrap();
        }
        out.push_str("</section>");
    }
    out.push_str(
        r#"<section class="card kpi-box" id="benchmark"><div class=heading><h2>로컬 벤치마크</h2>"#,
    );
    if live {
        let Ok(last) = app.benchmark.try_lock() else {
            out.push_str("</div><p>모의 시험 실행 중입니다. 잠시 후 새로고침하세요.</p></section>");
            return out;
        };
        let elapsed = last
            .as_ref()
            .map(|r| now().saturating_sub(r.at))
            .unwrap_or(60);
        if elapsed >= 60 {
            out.push_str(r#"<form action="/console/benchmark" method="post"><button class="primary">모의 시험 실행</button></form>"#);
        } else {
            write!(out,r#"<a class="button" href="/console?page=kpi&amp;hours={hours}#benchmark">결과 새로고침</a>"#).unwrap();
        }
        out.push_str("</div><p>모의 공급처 직결과 라우터 경유를 각각 200 RPS로 400건씩 비교합니다. 별도 메모리 원장을 사용합니다. 1분마다 한 번 실행할 수 있습니다.</p>");
        if let Some(r) = last.as_ref() {
            out.push_str(&benchmark(r));
        }
    } else {
        out.push_str("</div><p>게이트웨이 연결 후 별도 모의 공급처로 시험할 수 있습니다.</p>");
    }
    out.push_str("<p>3개월 목표 · P95 추가 지연 5 ms 이하, 1,000 RPS &nbsp; / &nbsp; 1년 목표 · 1 ms 이하, 10,000 RPS</p></section>");
    out.push_str(r#"<details class="kpi-notes"><summary>별도 검증이 필요한 목표</summary><p>초기 구축 5분, 운영자 1인당 월 거래액 10억 원, 무개입 처리율 99.99%는 운영 실험과 비용 대조가 필요합니다. 짧은 모의 시험의 성공률은 운영 가용성을 보증하지 않습니다.</p></details>"#);
    out
}
