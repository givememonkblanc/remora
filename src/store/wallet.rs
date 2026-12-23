//! Local mock payments. A request's durable state determines its hold or debit.
use super::{Check, DB_ERROR, Store, db};
use crate::rules::Rates;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

// Fixed test fixture, not a market exchange rate. All amounts are integers.
const PER_WON: i64 = 800_000;
const MAX_PAID_KRW: i64 = 1_000_000_000_000;
const INVALID: (u16, &str) = (400, "invalid_payment");
const CONFLICT: (u16, &str) = (409, "payment_conflict");
const INSUFFICIENT: (u16, &str) = (402, "insufficient_credit");

pub(crate) fn quote(sale: Rates, body: &mut Value) -> Check<i64> {
    let invalid = (400, "invalid_token_limit");
    if body.get("n").is_some_and(|n| n.as_u64() != Some(1)) {
        return Err(invalid);
    }
    let output = match (body.get("max_tokens"), body.get("max_completion_tokens")) {
        (None, None) => {
            body["max_tokens"] = json!(1024);
            1024
        }
        (Some(v), None) | (None, Some(v)) => v
            .as_u64()
            .filter(|v| (1..=4096).contains(v))
            .ok_or(invalid)?,
        _ => return Err(invalid),
    };
    // The mock has no trusted tokenizer. Reserve an input allowance and cap the sale.
    sale.amount(8192, output).ok_or(invalid)
}

pub(super) fn initialize(conn: &Connection, enabled: bool) -> anyhow::Result<()> {
    let existing: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='mock_orders')",
        [],
        |r| r.get(0),
    )?;
    anyhow::ensure!(!existing || enabled, "mock wallet requires mockPrepaid");
    if !enabled {
        return Ok(());
    }
    if !existing {
        let used: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM versions) OR EXISTS(SELECT 1 FROM requests)",
            [],
            |r| r.get(0),
        )?;
        anyhow::ensure!(!used, "mock wallet requires a separate state file");
    }
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS mock_orders(
          id TEXT PRIMARY KEY, customer TEXT NOT NULL, krw INTEGER NOT NULL CHECK(krw>0),
          created INTEGER NOT NULL DEFAULT(unixepoch()), paid INTEGER);
        CREATE TABLE IF NOT EXISTS mock_refunds(
          id TEXT PRIMARY KEY, payment TEXT NOT NULL REFERENCES mock_orders(id),
          krw INTEGER NOT NULL CHECK(krw>0), created INTEGER NOT NULL DEFAULT(unixepoch()));
        CREATE TABLE IF NOT EXISTS mock_purchases(
          id TEXT PRIMARY KEY, provider TEXT NOT NULL, krw INTEGER NOT NULL CHECK(krw>0),
          created INTEGER NOT NULL DEFAULT(unixepoch()));
        CREATE TABLE IF NOT EXISTS mock_suppliers(
          request INTEGER NOT NULL, seq INTEGER NOT NULL, provider TEXT NOT NULL,
          PRIMARY KEY(request,seq), FOREIGN KEY(request,seq) REFERENCES attempts(request,seq));
        CREATE TABLE IF NOT EXISTS mock_holds(
          request INTEGER PRIMARY KEY REFERENCES requests(id),
          amount INTEGER NOT NULL CHECK(amount>=0), uncapped INTEGER);",
    )?;
    Ok(())
}

struct Balance {
    paid: i64,
    refunded: i64,
    held: i64,
    charged: i64,
    capped: i64,
}

impl Balance {
    fn read(conn: &Connection, customer: &str) -> rusqlite::Result<Self> {
        conn.query_row("SELECT
            (SELECT coalesce(sum(krw),0) FROM mock_orders WHERE customer=?1 AND paid IS NOT NULL),
            (SELECT coalesce(sum(f.krw),0) FROM mock_refunds f JOIN mock_orders o ON o.id=f.payment WHERE o.customer=?1),
            coalesce(sum(CASE WHEN state='pending' THEN amount ELSE 0 END),0),
            coalesce(sum(revenue),0),count(uncapped)
            FROM mock_holds h JOIN requests r ON r.id=h.request WHERE r.customer=?1",
            [customer],|r|Ok(Self{paid:r.get(0)?,refunded:r.get(1)?,held:r.get(2)?,charged:r.get(3)?,capped:r.get(4)?}))
    }
    fn balance(&self) -> i64 {
        (self.paid - self.refunded) * PER_WON - self.charged
    }
    fn available(&self) -> i64 {
        self.balance() - self.held
    }
}

pub(super) fn sufficient(
    tx: &Transaction<'_>,
    customer: &str,
    amount: i64,
) -> rusqlite::Result<bool> {
    Ok(Balance::read(tx, customer)?.available() >= amount)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Order {
    pub order_id: String,
    pub amount_krw: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Payment {
    pub customer: String,
    pub order_id: String,
    pub amount_krw: i64,
    pub refund_id: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Action {
    Order,
    Confirm,
    Refund,
}

fn id(value: &str) -> Check<String> {
    Uuid::try_parse(value)
        .map(|v| v.to_string())
        .map_err(|_| INVALID)
}

impl Store {
    pub(crate) fn wallet(&self, customer: &str) -> Check<Value> {
        if !self.prepaid {
            return Err((404, "wallet_disabled"));
        }
        self.read(|conn|{
            let b=db(Balance::read(conn,customer))?;
            let mut q=db(conn.prepare("SELECT id,krw,created,paid,
                (SELECT coalesce(sum(krw),0) FROM mock_refunds WHERE payment=o.id)
                FROM mock_orders o WHERE customer=? ORDER BY paid IS NULL DESC,rowid DESC LIMIT 50"))?;
            let rows=db(q.query_map([customer],|r|{
                let krw:i64=r.get(1)?;
                let paid:Option<i64>=r.get(3)?;
                let refunded:i64=r.get(4)?;
                let refundable=if paid.is_some(){(krw-refunded).min(b.available()/PER_WON)}else{0};
                Ok(json!({"orderId":r.get::<_,String>(0)?,"amountKrw":krw,"created":r.get::<_,i64>(2)?,
                    "paidAt":paid,"refundedKrw":refunded,"refundableKrw":refundable}))
            }))?;
            let orders=db(rows.collect::<rusqlite::Result<Vec<_>>>())?;
            Ok(json!({"mock":true,"customer":customer,"nanoUsdPerKrw":PER_WON,
                "paidKrw":b.paid,"refundedKrw":b.refunded,"heldNanoUsd":b.held,
                "chargedNanoUsd":b.charged,"balanceNanoUsd":b.balance(),"availableNanoUsd":b.available(),
                "cappedRequests":b.capped,"orders":orders}))
        })
    }

    pub(crate) fn payment(&self, action: Action, p: Payment) -> Check<Value> {
        if !self.prepaid {
            return Err((404, "wallet_disabled"));
        }
        let customer = &p.customer;
        let order = id(&p.order_id)?;
        let krw = p.amount_krw;
        if !(1..=1_000_000).contains(&krw) || (action == Action::Refund) != p.refund_id.is_some() {
            return Err(INVALID);
        }
        let mut ledger = self.db.lock().unwrap();
        if !self.writable() {
            return Err(DB_ERROR);
        }
        let tx = db(ledger.conn.transaction())?;
        let existing = db(tx
            .query_row(
                "SELECT customer,krw,paid IS NOT NULL FROM mock_orders WHERE id=?",
                [&order],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, bool>(2)?,
                    ))
                },
            )
            .optional())?;
        let mut applied = false;
        match action {
            Action::Order if existing.is_none() => {
                let pending: i64 = db(tx.query_row(
                    "SELECT count(*) FROM mock_orders WHERE customer=? AND paid IS NULL",
                    [customer],
                    |r| r.get(0),
                ))?;
                if pending >= 20 {
                    return Err((429, "pending_order_limit"));
                }
                db(tx.execute(
                    "INSERT INTO mock_orders(id,customer,krw) VALUES(?,?,?)",
                    params![order, customer, krw],
                ))?;
                applied = true;
            }
            _ => {
                let (owner, amount, paid) = existing.ok_or((404, "unknown_order"))?;
                if &owner != customer || (action != Action::Refund && krw != amount) {
                    return Err(CONFLICT);
                }
                if action == Action::Confirm && !paid {
                    if db(Balance::read(&tx, customer))?.paid > MAX_PAID_KRW - krw {
                        return Err((409, "wallet_limit"));
                    }
                    db(tx.execute(
                        "UPDATE mock_orders SET paid=unixepoch() WHERE id=?",
                        [&order],
                    ))?;
                    applied = true;
                }
                if let Some(refund) = p.refund_id.as_deref() {
                    if !paid {
                        return Err((409, "unpaid_order"));
                    }
                    let refund = id(refund)?;
                    let prior = db(tx
                        .query_row(
                            "SELECT payment,krw FROM mock_refunds WHERE id=?",
                            [&refund],
                            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                        )
                        .optional())?;
                    if let Some((prev, n)) = prior {
                        if prev != order || n != krw {
                            return Err(CONFLICT);
                        }
                    } else {
                        let total: i64 = db(tx.query_row(
                            "SELECT coalesce(sum(krw),0) FROM mock_refunds WHERE payment=?",
                            [&order],
                            |r| r.get(0),
                        ))?;
                        if krw > amount - total {
                            return Err((409, "refund_exceeds_payment"));
                        }
                        if !db(sufficient(&tx, customer, krw * PER_WON))? {
                            return Err(INSUFFICIENT);
                        }
                        db(tx.execute(
                            "INSERT INTO mock_refunds(id,payment,krw) VALUES(?,?,?)",
                            params![refund, order, krw],
                        ))?;
                        applied = true;
                    }
                }
            }
        }
        db(tx.commit())?;
        Ok(
            json!({"mock":true,"applied":applied,"orderId":order,"amountKrw":krw,"refundId":p.refund_id}),
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Purchase {
    pub provider: String,
    pub purchase_id: String,
    pub amount_krw: i64,
}

impl Store {
    pub(crate) fn purchase(&self, p: Purchase) -> Check<Value> {
        if !self.prepaid {
            return Err((404, "wallet_disabled"));
        }
        let key = id(&p.purchase_id)?;
        if !(1..=1_000_000).contains(&p.amount_krw) {
            return Err(INVALID);
        }
        let mut ledger = self.db.lock().unwrap();
        if !self.writable() {
            return Err(DB_ERROR);
        }
        let tx = db(ledger.conn.transaction())?;
        let prior = db(tx
            .query_row(
                "SELECT provider,krw FROM mock_purchases WHERE id=?",
                [&key],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional())?;
        if let Some((provider, amount)) = prior {
            if provider != p.provider || amount != p.amount_krw {
                return Err(CONFLICT);
            }
            return Ok(json!({"mock":true,"purchaseId":key,"applied":false}));
        }
        let total: i64 = db(tx.query_row(
            "SELECT coalesce(sum(krw),0) FROM mock_purchases WHERE provider=?",
            [&p.provider],
            |r| r.get(0),
        ))?;
        if total > MAX_PAID_KRW - p.amount_krw {
            return Err((409, "wallet_limit"));
        }
        db(tx.execute(
            "INSERT INTO mock_purchases(id,provider,krw) VALUES(?,?,?)",
            params![key, p.provider, p.amount_krw],
        ))?;
        db(tx.commit())?;
        Ok(json!({"mock":true,"purchaseId":key,"applied":true}))
    }

    pub(crate) fn suppliers(&self) -> Check<Vec<Value>> {
        if !self.prepaid {
            return Err((404, "wallet_disabled"));
        }
        self.read(|conn|{
            let mut query=db(conn.prepare(
                "WITH costs AS (SELECT provider, count(*) calls, coalesce(sum(cost),0) cost,
                    sum(cost IS NULL) missing FROM mock_suppliers JOIN attempts USING(request,seq) GROUP BY provider),
                 funds AS (SELECT provider,sum(krw) paid FROM mock_purchases GROUP BY provider)
                 SELECT provider,coalesce(calls,0),coalesce(cost,0),coalesce(missing,0),coalesce(paid,0)
                 FROM (SELECT provider FROM costs UNION SELECT provider FROM funds)
                 LEFT JOIN costs USING(provider) LEFT JOIN funds USING(provider) ORDER BY provider"))?;
            let rows=db(query.query_map([], |r|{
                let cost:i64=r.get(2)?;
                let missing:i64=r.get(3)?;
                let paid:i64=r.get(4)?;
                Ok(json!({"provider":r.get::<_,String>(0)?,"attempts":r.get::<_,i64>(1)?,
                    "reportedCostNanoUsd":cost,"unknownCosts":missing,"purchasedKrw":paid,
                    "balanceNanoUsd":(missing==0).then_some(paid*PER_WON-cost)}))
            }))?;
            db(rows.collect())
        })
    }
}
