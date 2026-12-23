use super::{catalog::escape, control::usd, view::number};
use crate::{
    App, admin,
    rules::Check,
    store::wallet::{Action, Payment, Purchase},
};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeSet, fmt::Write};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Input {
    action: String,
    owner: String,
    id: String,
    krw: i64,
    refund: Option<String>,
}

pub(super) fn submit(app: &App, f: Input) -> Check<Value> {
    let action = match f.action.as_str() {
        "order" => Action::Order,
        "confirm" => Action::Confirm,
        "refund" => Action::Refund,
        "purchase" => {
            return admin::purchase(
                app,
                Purchase {
                    provider: f.owner,
                    purchase_id: f.id,
                    amount_krw: f.krw,
                },
            );
        }
        _ => return Err((400, "invalid_payment")),
    };
    admin::payment(
        app,
        action,
        Payment {
            customer: f.owner,
            order_id: f.id,
            amount_krw: f.krw,
            refund_id: f.refund,
        },
    )
}

fn form(owner: &str, action: &str, id: &str, amount: u64) -> String {
    let (button,field)=match action {
        "confirm"=>("모의 승인",format!(r#"<input type="hidden" name="krw" value="{amount}">"#)),
        "refund"=>("환불",format!(r#"<input type="hidden" name="refund" value="{}"><input type="number" aria-label="환불 금액" name="krw" min="1" max="{amount}" placeholder="최대 {}원" required>"#,Uuid::new_v4(),number(amount))),
        "purchase"=>("모의 매입",r#"<input type="number" aria-label="매입 금액" name="krw" min="1" max="1000000" value="10000" required>"#.into()),
        _=>("충전 주문 만들기",r#"<input type="number" aria-label="충전 금액" name="krw" min="1" max="1000000" value="100000" required>"#.into()),
    };
    format!(
        r#"<form class="wallet-form" action="/console/wallet" method="post"><input type="hidden" name="id" value="{}"><input type="hidden" name="owner" value="{}">{field}<button name="action" value="{action}">{button}</button></form>"#,
        escape(id),
        escape(owner)
    )
}

pub(super) fn render(app: &App) -> Check<String> {
    let mut html = String::from(
        r#"<section class="card kpi-box" id="wallet"><div class="heading"><h2>선불 지갑</h2><span class="warn">모의 결제 · 실제 자금 이동 없음</span></div><p>시험 환산 기준은 1달러당 1,250원입니다. 주문을 승인하면 잔액이 늘고, 요청이 끝나면 사용액만 차감됩니다. 금액 입력 단위는 원입니다.</p>"#,
    );
    for customer in app.customers.keys() {
        let w = app.store.wallet(customer)?;
        write!(
            html,
            r#"<div class="heading wallet-head"><h3>{}</h3>{}</div><div class="wallet-summary">"#,
            escape(customer),
            form(customer, "order", &Uuid::new_v4().to_string(), 0)
        )
        .unwrap();
        for (name, key) in [
            ("사용 가능", "availableNanoUsd"),
            ("요청 진행 중", "heldNanoUsd"),
            ("누적 사용액", "chargedNanoUsd"),
            ("총 잔액", "balanceNanoUsd"),
        ] {
            write!(
                html,
                "<div><span>{name}</span><strong>{}</strong></div>",
                usd(&w[key])
            )
            .unwrap();
        }
        write!(
            html,
            "</div><p>승인 {}원 · 환불 {}원 · 청구 상한 적용 {}건</p>",
            number(w["paidKrw"].as_u64().unwrap()),
            number(w["refundedKrw"].as_u64().unwrap()),
            w["cappedRequests"]
        )
        .unwrap();
        let rows = w["orders"].as_array().unwrap();
        if rows.is_empty() {
            continue;
        }
        html.push_str(r#"<div class="table-wrap wallet-list"><table><thead><tr><th>주문 번호</th><th>상태</th><th>충전 주문</th><th>환불 누계</th><th>처리</th></tr></thead><tbody>"#);
        for row in rows {
            let id = row["orderId"].as_str().unwrap();
            let amount = row["amountKrw"].as_u64().unwrap();
            let refund = row["refundedKrw"].as_u64().unwrap();
            let max = row["refundableKrw"].as_u64().unwrap();
            let (status, button) = if row["paidAt"].is_null() {
                ("승인 대기", form(customer, "confirm", id, amount))
            } else if refund == amount {
                ("환불 완료", String::new())
            } else {
                (
                    if refund == 0 {
                        "승인 완료"
                    } else {
                        "부분 환불"
                    },
                    if max > 0 {
                        form(customer, "refund", id, max)
                    } else {
                        String::new()
                    },
                )
            };
            write!(html,r#"<tr><td data-label="주문 번호" title="{id}">{}</td><td data-label="상태">{status}</td><td data-label="충전 주문">{}원</td><td data-label="환불 누계">{}원</td><td>{button}</td></tr>"#,&id[..8],number(amount),number(refund)).unwrap();
        }
        html.push_str("</tbody></table></div>");
    }
    html.push_str(r#"</section><section class="card kpi-box"><h2>공급자별 매입</h2><p>모의 매입액에서 보고된 원가를 차감합니다. 음수는 미지급액이며, 원가가 누락되면 잔액을 확정하지 않습니다.</p><div class="table-wrap wallet-list"><table><thead><tr><th>공급자</th><th>누적 매입</th><th>보고된 원가</th><th>원가 미확인</th><th>잔액</th><th>매입 금액</th></tr></thead><tbody>"#);
    let suppliers = app.store.suppliers()?;
    let cat = app.catalog();
    let active = cat
        .routes
        .iter()
        .map(|r| r.model.provider_id())
        .collect::<BTreeSet<_>>();
    let mut names = active.clone();
    names.extend(suppliers.iter().filter_map(|s| s["provider"].as_str()));
    for name in names {
        let r = suppliers.iter().find(|s| s["provider"] == name);
        let buy = if active.contains(name) {
            form(name, "purchase", &Uuid::new_v4().to_string(), 0)
        } else {
            String::new()
        };
        write!(
            html,
            r#"<tr><td data-label="공급자">{}</td><td data-label="누적 매입">{}원</td><td data-label="보고된 원가">{}</td><td data-label="원가 미확인">{}건</td><td data-label="잔액">{}</td><td>{buy}</td></tr>"#,
            escape(name),
            number(r.and_then(|v| v["purchasedKrw"].as_u64()).unwrap_or(0)),
            r.map_or_else(|| "$0.00".into(), |v| usd(&v["reportedCostNanoUsd"])),
            r.and_then(|v| v["unknownCosts"].as_u64()).unwrap_or(0),
            r.map_or_else(|| "$0.00".into(), |v| usd(&v["balanceNanoUsd"]))
        )
        .unwrap();
    }
    html.push_str("</tbody></table></div></section>");
    Ok(html)
}
