//! HMAC-SHA256 authenticated `/v1/billing/webhook` for prepaid wallet topup and refund events.

use crate::{
    App, error, response,
    store::wallet::{Action, Payment},
};
use axum::{
    body::{Body, to_bytes},
    extract::Request,
    response::Response,
};
use ring::hmac;
use serde::Deserialize;
use std::sync::Arc;

fn decode_hex(raw: &str) -> Option<Vec<u8>> {
    let s = raw.trim();
    if !s.len().is_multiple_of(2) || s.is_empty() {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

pub(crate) async fn handle_billing_webhook(app: &Arc<App>, req: Request) -> Response {
    if req.method() != "POST" {
        return error(405, "method_not_allowed", None, false);
    }
    let Some(secret) = app.billing_webhook_secret.as_deref() else {
        return error(404, "billing_webhook_disabled", None, false);
    };
    if !app.store.prepaid {
        return error(404, "wallet_disabled", None, false);
    }
    let sig_header = req
        .headers()
        .get("x-remora-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let Some(sig_bytes) = decode_hex(sig_header.strip_prefix("sha256=").unwrap_or(&sig_header))
    else {
        return error(401, "invalid_signature", None, false);
    };
    let Ok(raw_body) = to_bytes(req.into_body(), 256 * 1024).await else {
        return error(413, "body_too_large", None, false);
    };
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    if hmac::verify(&key, &raw_body, &sig_bytes).is_err() {
        return error(401, "invalid_signature", None, false);
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct BillingEvent {
        event_id: String,
        customer: String,
        amount_krw: i64,
        #[serde(rename = "type")]
        kind: String,
        #[serde(default)]
        refund_id: Option<String>,
    }
    let Ok(ev) = serde_json::from_slice::<BillingEvent>(&raw_body) else {
        return error(400, "invalid_webhook_payload", None, false);
    };
    if !app.customers.contains_key(&ev.customer) {
        return error(404, "unknown_customer", None, false);
    }
    let audit_kind = ev.kind.clone();
    let audit_cust = ev.customer.clone();
    let audit_event = ev.event_id.clone();
    let audit_amt = ev.amount_krw;

    let result = match ev.kind.as_str() {
        "topup" => {
            if let Err((s, c)) = app.store.payment(
                Action::Order,
                Payment {
                    customer: ev.customer.clone(),
                    order_id: ev.event_id.clone(),
                    amount_krw: ev.amount_krw,
                    refund_id: None,
                },
            ) && c != "duplicate_order"
            {
                return error(s, c, None, false);
            }
            app.store.payment(
                Action::Confirm,
                Payment {
                    customer: ev.customer,
                    order_id: ev.event_id,
                    amount_krw: ev.amount_krw,
                    refund_id: None,
                },
            )
        }
        "refund" => app.store.payment(
            Action::Refund,
            Payment {
                customer: ev.customer,
                order_id: ev.event_id,
                amount_krw: ev.amount_krw,
                refund_id: ev.refund_id,
            },
        ),
        _ => Err((400, "unsupported_webhook_type")),
    };
    match result {
        Ok(data) => {
            app.store.record_audit(
                "billing_webhook",
                &format!("billing.{audit_kind}"),
                &audit_event,
                &format!("customer={audit_cust} amount_krw={audit_amt}"),
            );
            response(200, Body::from(data.to_string()), "application/json", None)
        }
        Err((s, c)) => error(s, c, None, false),
    }
}
