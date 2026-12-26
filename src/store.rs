pub(crate) mod kpi;
pub(crate) mod platform;
pub(crate) mod teaching;
pub(crate) mod wallet;
mod writer;
use crate::{
    App,
    rules::{Check, Rates, Rules, Snapshot},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    path::Path,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};
pub(crate) use writer::Receipt;
use writer::{Operation, Settlement, Ticket, Writer};

const DB_ERROR: (u16, &str) = (503, "state_unavailable");

pub(crate) async fn confirm(receipt: Option<Receipt>) -> Check<()> {
    match receipt {
        Some(rx) => rx.await.unwrap_or(Err(DB_ERROR)),
        None => Ok(()),
    }
}

struct Ledger {
    conn: Connection,
    stats: writer::Stats,
    // One writer per state file. Rebuild from committed reservations on every open.
    accepted: HashMap<String, u64>,
}

pub(crate) struct Store {
    pub(crate) prepaid: bool,
    db: Arc<Mutex<Ledger>>,
    reader: Option<Mutex<Connection>>,
    active: RwLock<Arc<Snapshot>>,
    writer: Writer,
    _lock: Option<File>,
}

pub(crate) struct Charge {
    pub customer: String,
    store: Arc<Store>,
    ticket: Arc<Ticket>,
    finalized: AtomicBool,
    hold: Option<i64>,
    sale: Rates,
    reference: Vec<Rates>,
    margin: u16,
    pub version: i64,
}

fn db<T>(value: rusqlite::Result<T>) -> Check<T> {
    value.map_err(|_| DB_ERROR)
}

impl Store {
    pub fn open(path: Option<&Path>, initial: Rules, prepaid: bool) -> anyhow::Result<Self> {
        let (mut conn, lock) = if let Some(path) = path {
            let mut opts = OpenOptions::new();
            opts.read(true).write(true).create(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let file = opts.open(path)?;
            file.try_lock()?;
            (Connection::open(path)?, Some(file))
        } else {
            (Connection::open_in_memory()?, None)
        };
        if lock.is_some() {
            let mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
            anyhow::ensure!(mode == "wal", "WAL unavailable");
            conn.pragma_update(None, "synchronous", "FULL")?;
        }
        let tx = conn.transaction()?;
        tx.execute_batch("
            CREATE TABLE IF NOT EXISTS versions(version INTEGER PRIMARY KEY, rules TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS requests(
              id INTEGER PRIMARY KEY, customer TEXT NOT NULL, ref TEXT NOT NULL, model TEXT NOT NULL,
              version INTEGER NOT NULL, created INTEGER NOT NULL DEFAULT(unixepoch()),
              state TEXT NOT NULL DEFAULT 'pending', revenue INTEGER, UNIQUE(customer,ref));
            CREATE TABLE IF NOT EXISTS attempts(
              request INTEGER NOT NULL, seq INTEGER NOT NULL, route TEXT NOT NULL, status INTEGER NOT NULL,
              outcome TEXT NOT NULL, input INTEGER, output INTEGER, cost INTEGER, PRIMARY KEY(request,seq));
            CREATE INDEX IF NOT EXISTS requests_created ON requests(created);
            CREATE TABLE IF NOT EXISTS comparisons(
              request INTEGER PRIMARY KEY, baseline INTEGER, cheapest INTEGER, margin_breach INTEGER);")?;
        // Older entries may have a distinct idempotency key. Never invent their trace.
        if !tx.column_exists(None, c"requests", c"trace")? {
            tx.execute("ALTER TABLE requests ADD COLUMN trace TEXT", [])?;
        }
        wallet::initialize(&tx, prepaid)?;
        platform::initialize(&tx)?;
        teaching::initialize(&tx)?;
        let accepted = tx
            .prepare("SELECT customer,count(*) FROM requests GROUP BY customer")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let latest: Option<(i64, String)> = tx
            .query_row(
                "SELECT version,rules FROM versions ORDER BY version DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (version, rules) = match latest {
            Some((v, data)) => (v, serde_json::from_str(&data)?),
            None => (1, initial),
        };
        tx.commit()?;
        let db = Arc::new(Mutex::new(Ledger {
            conn,
            accepted,
            stats: Default::default(),
        }));
        let reader = path
            .map(|path| {
                Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map(Mutex::new)
            })
            .transpose()?;
        Ok(Self {
            prepaid,
            writer: Writer::start(db.clone(), reader.is_some())?,
            reader,
            db,
            active: RwLock::new(Arc::new(Snapshot { version, rules })),
            _lock: lock,
        })
    }
    // Persist the seed only after validation against the configured model catalog.
    pub fn initialize(&self, app: &App) -> anyhow::Result<()> {
        let snapshot = self.snapshot();
        app.validate_rules(&snapshot.rules)
            .map_err(|_| anyhow::anyhow!("invalid routing rules"))?;
        if snapshot.version == 1 {
            let seeded: bool = self.db.lock().unwrap().conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM versions)",
                [],
                |r| r.get(0),
            )?;
            if seeded {
                return Ok(());
            }
            anyhow::ensure!(
                app.blocked_offers(&snapshot.rules).is_empty(),
                "no eligible offer"
            );
            self.db.lock().unwrap().conn.execute(
                "INSERT OR IGNORE INTO versions VALUES(1,?)",
                [serde_json::to_string(&snapshot.rules)?],
            )?;
        }
        Ok(())
    }
    pub fn persistent(&self) -> bool {
        self._lock.is_some()
    }
    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.active.read().unwrap().clone()
    }
    pub fn version(&self, version: i64) -> Check<Rules> {
        let data: Option<String> = db(self
            .db
            .lock()
            .unwrap()
            .conn
            .query_row(
                "SELECT rules FROM versions WHERE version=?",
                [version],
                |r| r.get(0),
            )
            .optional())?;
        serde_json::from_str(&data.ok_or((404, "unknown_version"))?).map_err(|_| DB_ERROR)
    }
    pub fn publish(&self, app: &App, expected: i64, rules: Rules) -> Check<i64> {
        app.validate_rules(&rules)?;
        if !app.blocked_offers(&rules).is_empty() {
            return Err((422, "no_eligible_offer"));
        }
        let data = serde_json::to_string(&rules).map_err(|_| DB_ERROR)?;
        let mut active = self.active.write().unwrap();
        if expected != active.version {
            return Err((409, "stale_version"));
        }
        let version = expected + 1;
        db(self
            .db
            .lock()
            .unwrap()
            .conn
            .execute("INSERT INTO versions VALUES(?,?)", params![version, data]))?;
        *active = Arc::new(Snapshot { version, rules });
        Ok(version)
    }
    pub fn used(&self, customer: &str) -> u64 {
        self.db
            .lock()
            .unwrap()
            .accepted
            .get(customer)
            .copied()
            .unwrap_or(0)
    }
    #[allow(clippy::too_many_arguments)]
    pub async fn reserve(
        self: &Arc<Self>,
        s: &Snapshot,
        customer: &str,
        model: &str,
        key: uuid::Uuid,
        trace: uuid::Uuid,
        reference: Vec<Rates>,
        hold: Option<i64>,
    ) -> Check<Arc<Charge>> {
        let account = &s.rules[customer];
        let offer = &account.models[model];
        let charge = Arc::new(Charge {
            customer: customer.to_owned(),
            store: self.clone(),
            ticket: self.writer.ticket()?,
            finalized: AtomicBool::new(false),
            hold,
            sale: offer.sale(),
            reference,
            margin: offer.min_margin_bps,
            version: s.version,
        });
        let receipt = self.writer.enqueue(
            &charge.ticket,
            Operation::Reserve {
                customer: customer.to_owned(),
                model: model.to_owned(),
                version: s.version,
                key,
                trace,
                hold,
                limit: account.request_limit,
            },
        );
        if let Err(err) = confirm(Some(receipt)).await {
            charge.finalized.store(true, Ordering::Release);
            return Err(err);
        }
        Ok(charge)
    }
    pub(crate) fn writable(&self) -> bool {
        !self.writer.failed.load(Ordering::Acquire)
    }
    pub(crate) fn writer_stats(&self) -> writer::Stats {
        *self.writer.stats.lock().unwrap()
    }

    // One snapshot for customer totals and recent entries, independent of WAL commits.
    fn read<T>(&self, query: impl FnOnce(&Connection) -> Check<T>) -> Check<T> {
        if let Some(reader) = &self.reader {
            let mut conn = reader.lock().unwrap();
            let tx = db(conn.transaction())?;
            let result = query(&tx)?;
            db(tx.commit())?;
            Ok(result)
        } else {
            query(&self.db.lock().unwrap().conn)
        }
    }
    pub fn ledger(&self) -> Check<Value> {
        self.read(|conn| self.ledger_rows(conn))
    }
    fn ledger_rows(&self, conn: &Connection) -> Check<Value> {
        let mut statement = db(conn.prepare(
            "SELECT customer,count(*),sum(state='charged'),sum(state='unmetered'),
         sum(state='pending'),sum(coalesce(revenue,0)),sum(coalesce(cost,0)),sum(missing),
         sum(reported_input),sum(reported_output)
         FROM requests r LEFT JOIN (SELECT request,sum(cost) cost,sum(cost IS NULL) missing,
         sum(input) reported_input,sum(output) reported_output FROM attempts GROUP BY request)
         ON r.id=request GROUP BY customer ORDER BY customer",
        ))?;
        let rows = db(statement.query_map([], |r| {
            let revenue: i64 = r.get(5)?;
            let cost: i64 = r.get(6)?;
            let missing: i64 = r.get::<_, Option<i64>>(7)?.unwrap_or_default();
            let pending: i64 = r.get(4)?;
            Ok(
                json!({"customer":r.get::<_,String>(0)?,"requests":r.get::<_,i64>(1)?,
                "charged":r.get::<_,i64>(2)?,"unmetered":r.get::<_,i64>(3)?,"pending":pending,
                "reportedInputTokens":r.get::<_,Option<i64>>(8)?,"reportedOutputTokens":r.get::<_,Option<i64>>(9)?,
                "revenueNanoUsd":revenue,"reportedCostNanoUsd":cost,"unknownCosts":missing,
                "profitNanoUsd":(pending==0 && missing==0 && r.get::<_,i64>(3)?==0).then_some(revenue-cost)}),
            )
        }))?;
        let customers = db(rows.collect::<rusqlite::Result<Vec<_>>>())?;
        let mut statement=db(conn.prepare("SELECT customer,ref,model,version,created,state,CASE WHEN seq=(SELECT max(seq) FROM attempts WHERE request=r.id) THEN revenue END,seq,route,status,outcome,input,output,cost,r.trace
            FROM requests r LEFT JOIN attempts a ON r.id=a.request ORDER BY r.id DESC,seq LIMIT 100"))?;
        let rows=db(statement.query_map([],|r|{
            Ok(json!({"customer":r.get::<_,String>(0)?,"request":r.get::<_,String>(1)?,"model":r.get::<_,String>(2)?,
                "version":r.get::<_,i64>(3)?,"created":r.get::<_,i64>(4)?,"state":r.get::<_,String>(5)?,
                "revenueNanoUsd":r.get::<_,Option<i64>>(6)?,"attempt":r.get::<_,Option<i64>>(7)?,"route":r.get::<_,Option<String>>(8)?,
                "http":r.get::<_,Option<i64>>(9)?,"result":r.get::<_,Option<String>>(10)?,
                "input":r.get::<_,Option<i64>>(11)?,"output":r.get::<_,Option<i64>>(12)?,"costNanoUsd":r.get::<_,Option<i64>>(13)?,"trace":r.get::<_,Option<String>>(14)?}))
        }))?;
        Ok(
            json!({"customers":customers,"recent":db(rows.collect::<rusqlite::Result<Vec<_>>>())?,
            "writer":self.writer_stats(),"writable":self.writable()}),
        )
    }
}

pub(crate) struct Entry<'a> {
    pub number: usize,
    pub route: &'a str,
    pub supplier: &'a str,
    pub status: u16,
    pub outcome: &'static str,
    pub billable: bool,
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub buy: Option<Rates>,
    pub retry: bool,
}

impl Charge {
    fn comparison(&self, input: u64, output: u64) -> Option<(i64, i64)> {
        if self.reference.len() < 2 {
            return None;
        }
        let mut prices = self.reference.iter().map(|v| v.amount(input, output));
        let first = prices.next()??;
        let cheapest = prices.try_fold(first, |min, price| Some(min.min(price?)))?;
        Some((first, cheapest))
    }

    pub fn record(&self, e: Entry<'_>) -> Receipt {
        let input = e.input.filter(|v| i64::try_from(*v).is_ok());
        let output = e.output.filter(|v| i64::try_from(*v).is_ok());
        let usage = input.zip(output);
        let cost = usage.and_then(|(i, o)| e.buy?.amount(i, o));
        let revenue = usage.and_then(|(i, o)| self.sale.amount(i, o));
        let (state, amount) = if !e.billable || e.retry {
            ("failed", None)
        } else if revenue.is_none() || cost.is_none() {
            ("unmetered", None)
        } else {
            ("charged", revenue)
        };
        let uncapped = amount.filter(|n| self.hold.is_some_and(|limit| *n > limit));
        let amount = amount.map(|n| self.hold.map_or(n, |limit| limit.min(n)));
        let audit = amount
            .zip(cost)
            .zip(usage)
            .map(|((sale, cost), (input, output))| {
                let breach =
                    i128::from(cost) * 10000 > i128::from(sale) * (10000 - i128::from(self.margin));
                let comparison = if e.number == 1 {
                    self.comparison(input, output)
                } else {
                    None
                };
                (comparison, breach)
            });
        let receipt = self.store.writer.enqueue(
            &self.ticket,
            Operation::Record(Settlement {
                number: e.number,
                route: e.route.to_owned(),
                supplier: self.hold.map(|_| e.supplier.to_owned()),
                status: e.status,
                outcome: e.outcome,
                input,
                output,
                cost,
                state: (!e.retry).then_some(state),
                uncapped,
                revenue: amount,
                audit,
            }),
        );
        if !e.retry {
            self.finalized.store(true, Ordering::Release);
        }
        receipt
    }
}
impl Drop for Charge {
    fn drop(&mut self) {
        // Cancellation while waiting for reservation or between two provider attempts.
        if !self.finalized.load(Ordering::Acquire) {
            drop(self.store.writer.enqueue(&self.ticket, Operation::Abandon));
        }
    }
}
