use super::{DB_ERROR, Ledger};
use crate::rules::Check;
use rusqlite::{Transaction, params};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};
use uuid::Uuid;

const BATCH: usize = 32;
const WAL_BATCH: usize = 256;
const MAX_GATHER: Duration = Duration::from_millis(4);
const CAPACITY: usize = 1024;
pub(crate) type Receipt = oneshot::Receiver<Check<()>>;

pub(super) struct Ticket {
    id: AtomicI64,
    _permit: OwnedSemaphorePermit,
}

pub(super) enum Operation {
    Reserve {
        customer: String,
        key: Uuid,
        trace: Uuid,
        model: String,
        version: i64,
        limit: u64,
        hold: Option<i64>,
    },
    Record(Settlement),
    Abandon,
}

pub(super) struct Settlement {
    pub number: usize,
    pub route: String,
    pub supplier: Option<String>,
    pub status: u16,
    pub outcome: &'static str,
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cost: Option<i64>,
    pub state: Option<&'static str>,
    pub revenue: Option<i64>,
    pub uncapped: Option<i64>,
    pub audit: Option<(Option<(i64, i64)>, bool)>,
}
impl Settlement {
    fn write(&self, tx: &Transaction<'_>, row: i64) -> rusqlite::Result<()> {
        tx.prepare_cached("INSERT INTO attempts VALUES(?,?,?,?,?,?,?,?)")?
            .insert(params![
                row,
                self.number,
                self.route,
                self.status,
                self.outcome,
                self.input,
                self.output,
                self.cost
            ])?;
        if let Some(provider) = &self.supplier {
            tx.execute(
                "INSERT INTO mock_suppliers VALUES(?,?,?)",
                params![row, self.number, provider],
            )?;
        }
        if let Some(state) = self.state {
            let updated = tx
                .prepare_cached(
                    "UPDATE requests SET state=?,revenue=? WHERE id=? AND state='pending'",
                )?
                .execute(params![state, self.revenue, row])?;
            if updated != 1 {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            if let Some(uncapped) = self.uncapped
                && tx.execute(
                    "UPDATE mock_holds SET uncapped=? WHERE request=?",
                    params![uncapped, row],
                )? != 1
            {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            if let Some((comparison, breach)) = self.audit {
                tx.prepare_cached("INSERT INTO comparisons VALUES(?,?,?,?)")?
                    .insert(params![
                        row,
                        comparison.map(|v| v.0),
                        comparison.map(|v| v.1),
                        breach
                    ])?;
            }
        }
        Ok(())
    }
}
struct Job {
    queued: Instant,
    ticket: Arc<Ticket>,
    op: Operation,
    reply: oneshot::Sender<Check<()>>,
}
#[derive(Default, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Stats {
    pub(crate) transactions: u64,
    pub(crate) operations: u64,
    pub(crate) max_batch: usize,
    pub(crate) queue_us: u64,
    pub(crate) sql_us: u64,
    pub(crate) commit_us: u64,
    pub(crate) max_commit_us: u64,
    gather_us: u64,
    lock_us: u64,
}

// Only coalesce bursts after a slow durable commit. The deadline never slides.
fn gather_window(previous: Duration, burst: bool) -> Duration {
    if !burst || previous < Duration::from_millis(5) {
        return Duration::ZERO;
    }
    (previous / 10).min(MAX_GATHER)
}

fn gather(rx: &mpsc::Receiver<Job>, jobs: &mut Vec<Job>, limit: usize, budget: Duration) {
    if jobs.len() >= limit || budget.is_zero() {
        return;
    }
    let deadline = Instant::now() + budget;
    while jobs.len() < limit {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        let Ok(job) = rx.recv_timeout(left) else {
            break;
        };
        jobs.push(job);
    }
}

pub(super) struct Writer {
    sender: Option<mpsc::Sender<Job>>,
    worker: Option<thread::JoinHandle<()>>,
    slots: Arc<Semaphore>,
    pub failed: Arc<AtomicBool>,
    pub stats: Arc<Mutex<Stats>>,
}

impl Writer {
    pub fn start(db: Arc<Mutex<Ledger>>, wal: bool) -> std::io::Result<Self> {
        let (sender, rx) = mpsc::channel::<Job>();
        let failed = Arc::new(AtomicBool::new(false));
        let stop = failed.clone();
        let stats = Arc::new(Mutex::new(Stats::default()));
        let published = stats.clone();
        let worker = thread::Builder::new()
            .name("remora-ledger".into())
            .spawn(move || {
                let limit = if wal { WAL_BATCH } else { BATCH };
                let mut jobs = Vec::with_capacity(limit);
                let mut previous = Duration::ZERO;
                let mut last_burst = None::<Instant>;
                while let Ok(job) = rx.recv() {
                    jobs.push(job);
                    jobs.extend(rx.try_iter().take(limit - 1));
                    let started = Instant::now();
                    let burst =
                        jobs.len() > 1 || last_burst.is_some_and(|t| t.elapsed() < MAX_GATHER);
                    let window = gather_window(previous, burst);
                    gather(&rx, &mut jobs, limit, window);
                    let collected = Instant::now();
                    let mut ledger = db.lock().unwrap();
                    let locked = Instant::now();
                    let Ok((results, elapsed)) = commit(&mut ledger, &jobs) else {
                        stop.store(true, Ordering::Release);
                        eprintln!("Remora ledger write failed. Customer traffic suspended.");
                        break;
                    };
                    let metrics = &mut ledger.stats;
                    if !window.is_zero() {
                        metrics.gather_us += collected.duration_since(started).as_micros() as u64;
                    }
                    metrics.lock_us += locked.duration_since(collected).as_micros() as u64;
                    if wal {
                        previous = elapsed;
                        last_burst = (jobs.len() > 1).then(Instant::now);
                    }
                    *published.lock().unwrap() = *metrics;
                    drop(ledger);
                    for (job, result) in jobs.drain(..).zip(results) {
                        let _ = job.reply.send(result);
                    }
                }
            })?;
        Ok(Self {
            sender: Some(sender),
            worker: Some(worker),
            stats,
            slots: Arc::new(Semaphore::new(CAPACITY)),
            failed,
        })
    }
    pub fn ticket(&self) -> Check<Arc<Ticket>> {
        if self.failed.load(Ordering::Acquire) {
            return Err(DB_ERROR);
        }
        // A ticket stays with queued work even when its HTTP request disappears.
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| (503, "ledger_busy"))?;
        Ok(Arc::new(Ticket {
            id: AtomicI64::new(0),
            _permit: permit,
        }))
    }
    pub fn enqueue(&self, ticket: &Arc<Ticket>, op: Operation) -> Receipt {
        let (reply, receipt) = oneshot::channel();
        if self
            .sender
            .as_ref()
            .unwrap()
            .send(Job {
                queued: Instant::now(),
                ticket: ticket.clone(),
                op,
                reply,
            })
            .is_err()
        {
            self.failed.store(true, Ordering::Release);
        }
        receipt
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        // Drain accepted writes before releasing the exclusive state-file lock.
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn commit(ledger: &mut Ledger, jobs: &[Job]) -> rusqlite::Result<(Vec<Check<()>>, Duration)> {
    let start = Instant::now();
    let tx = ledger.conn.transaction()?;
    let mut results = Vec::with_capacity(jobs.len());
    let mut increments = HashMap::<&str, u64>::new();
    for job in jobs {
        let row = job.ticket.id.load(Ordering::Acquire);
        match &job.op {
            Operation::Reserve {
                customer,
                key,
                trace,
                model,
                version,
                hold,
                limit,
            } => {
                if job.reply.is_closed() {
                    results.push(Err(DB_ERROR));
                    continue;
                }
                let mut buf = Uuid::encode_buffer();
                let key: &str = key.as_hyphenated().encode_lower(&mut buf);
                let used = ledger.accepted.get(customer).copied().unwrap_or(0)
                    + increments.get(customer.as_str()).copied().unwrap_or(0);
                let insufficient = match hold {
                    Some(n) => !super::wallet::sufficient(&tx, customer, *n)?,
                    None => false,
                };
                if used >= *limit || insufficient {
                    let duplicate: bool = tx
                        .prepare_cached(
                            "SELECT EXISTS(SELECT 1 FROM requests WHERE customer=? AND ref=?)",
                        )?
                        .query_row(params![customer, key], |r| r.get(0))?;
                    results.push(Err(if duplicate {
                        (409, "duplicate_request")
                    } else if used >= *limit {
                        (429, "customer_limit")
                    } else {
                        (402, "insufficient_credit")
                    }));
                    continue;
                }
                let changed = tx
                    .prepare_cached(
                        "INSERT INTO requests(customer,ref,model,version,trace) VALUES(?,?,?,?,?)
                    ON CONFLICT(customer,ref) DO NOTHING",
                    )?
                    .execute(params![customer, key, model, version, trace.to_string()])?;
                if changed == 0 {
                    results.push(Err((409, "duplicate_request")));
                    continue;
                }
                *increments.entry(customer).or_default() += 1;
                // An abandon may follow its reservation in the same transaction.
                let row = tx.last_insert_rowid();
                if let Some(n) = hold {
                    tx.execute(
                        "INSERT INTO mock_holds(request,amount) VALUES(?,?)",
                        params![row, n],
                    )?;
                }
                job.ticket.id.store(row, Ordering::Release);
                results.push(Ok(()));
            }
            Operation::Record(entry) => {
                entry.write(&tx, row)?;
                results.push(Ok(()));
            }
            Operation::Abandon => {
                if row != 0 {
                    tx.prepare_cached(
                        "UPDATE requests SET state='failed' WHERE id=? AND state='pending'",
                    )?
                    .execute([row])?;
                }
                results.push(Ok(()));
            }
        }
    }
    let commit_at = Instant::now();
    tx.commit()?;
    let elapsed = commit_at.elapsed();
    let commit_us = elapsed.as_micros() as u64;
    ledger.stats.sql_us += commit_at.duration_since(start).as_micros() as u64;
    ledger.stats.commit_us += commit_us;
    ledger.stats.max_commit_us = ledger.stats.max_commit_us.max(commit_us);
    ledger.stats.queue_us += jobs
        .iter()
        .map(|job| start.duration_since(job.queued).as_micros() as u64)
        .sum::<u64>();
    for (customer, delta) in increments {
        if let Some(total) = ledger.accepted.get_mut(customer) {
            *total += delta;
        } else {
            ledger.accepted.insert(customer.to_owned(), delta);
        }
    }
    ledger.stats.transactions += 1;
    ledger.stats.operations += jobs.len() as u64;
    ledger.stats.max_batch = ledger.stats.max_batch.max(jobs.len());
    Ok((results, elapsed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn reserve(key: Uuid, limit: u64) -> Operation {
        Operation::Reserve {
            customer: "buyer".into(),
            key,
            trace: key,
            model: "chat".into(),
            version: 1,
            limit,
            hold: None,
        }
    }

    #[test]
    fn failed_commit_rolls_back_every_row_and_quota() {
        let store = Store::open(None, Default::default(), false).unwrap();
        let mut db = store.db.lock().unwrap();
        db.conn
            .execute_batch(
                "
            PRAGMA foreign_keys=ON;
            CREATE TABLE parents(id INTEGER PRIMARY KEY);
            CREATE TABLE children(id INTEGER REFERENCES parents(id) DEFERRABLE INITIALLY DEFERRED);
            CREATE TRIGGER fail_commit AFTER INSERT ON requests BEGIN
                INSERT INTO children VALUES(NEW.id);
            END;",
            )
            .unwrap();
        let mut jobs = vec![];
        let mut receivers = vec![];
        let key = Uuid::new_v4();
        for id in [key, key, Uuid::new_v4(), Uuid::new_v4()] {
            let (reply, rx) = oneshot::channel();
            receivers.push(rx);
            jobs.push(Job {
                queued: Instant::now(),
                ticket: store.writer.ticket().unwrap(),
                op: reserve(id, 2),
                reply,
            });
        }
        assert!(commit(&mut db, &jobs).is_err());
        assert_eq!(
            db.conn
                .query_row("SELECT count(*) FROM requests", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert!(db.accepted.is_empty());
        assert_eq!(db.stats.transactions, 0);
        db.conn.execute_batch("DROP TRIGGER fail_commit").unwrap();
        assert_eq!(
            commit(&mut db, &jobs).unwrap().0,
            [
                Ok(()),
                Err((409, "duplicate_request")),
                Ok(()),
                Err((429, "customer_limit"))
            ]
        );
        assert_eq!(db.accepted["buyer"], 2);
        assert_eq!(db.stats.transactions, 1);
        assert_eq!(db.stats.max_batch, 4);
    }

    #[test]
    fn queued_cancellation_cannot_abandon_an_existing_duplicate() {
        let store = Store::open(None, Default::default(), false).unwrap();
        let key = Uuid::new_v4();
        let mut jobs = vec![];
        let mut receipts = vec![];
        let mut queue = |ticket: Arc<Ticket>, op| {
            let (reply, rx) = oneshot::channel();
            receipts.push(rx);
            jobs.push(Job {
                queued: Instant::now(),
                ticket,
                op,
                reply,
            });
        };
        queue(store.writer.ticket().unwrap(), reserve(key, 5));
        for id in [key, Uuid::new_v4()] {
            let ticket = store.writer.ticket().unwrap();
            queue(ticket.clone(), reserve(id, 5));
            queue(ticket, Operation::Abandon);
        }
        let mut db = store.db.lock().unwrap();
        let results = commit(&mut db, &jobs).unwrap().0;
        assert_eq!(results[1], Err((409, "duplicate_request")));
        assert_eq!(db.accepted["buyer"], 2);
        let states = db
            .conn
            .prepare("SELECT state FROM requests ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(states, ["pending", "failed"]);
    }

    #[test]
    fn capacity_stays_reserved_through_commit_and_offline_shutdown_drains() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite");
        let store = Store::open(Some(&path), Default::default(), false).unwrap();
        let held = (0..CAPACITY)
            .map(|_| store.writer.ticket().unwrap())
            .collect::<Vec<_>>();
        assert!(matches!(store.writer.ticket(), Err((503, "ledger_busy"))));
        let db = store.db.lock().unwrap();
        assert_eq!(
            db.conn
                .query_row("PRAGMA synchronous", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        let mut receipts = held
            .iter()
            .take(65)
            .map(|t| store.writer.enqueue(t, reserve(Uuid::new_v4(), 100)))
            .collect::<Vec<_>>();
        assert!(
            receipts
                .iter_mut()
                .all(|r| matches!(r.try_recv(), Err(oneshot::error::TryRecvError::Empty)))
        );
        drop(db);
        drop(held);
        drop(store);
        for r in receipts {
            assert_eq!(r.blocking_recv().unwrap(), Ok(()));
        }
        let reopened = Store::open(Some(&path), Default::default(), false).unwrap();
        assert_eq!(reopened.used("buyer"), 65);
    }

    #[test]
    fn gather_window_only_for_slow_bursts_and_never_above_budget() {
        let ms = Duration::from_millis;
        assert_eq!(gather_window(ms(50), false), Duration::ZERO);
        assert_eq!(gather_window(ms(4), true), Duration::ZERO);
        assert_eq!(gather_window(ms(10), true), ms(1));
        assert_eq!(gather_window(ms(400), true), ms(4));
    }

    #[test]
    fn wal_reader_sees_one_snapshot_while_writer_commits() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            Some(&dir.path().join("reader.sqlite")),
            Default::default(),
            false,
        )
        .unwrap();
        let ticket = store.writer.ticket().unwrap();
        store
            .read(|conn| {
                assert!(conn.is_readonly(rusqlite::MAIN_DB).unwrap());
                let count = || {
                    conn.query_row("SELECT count(*) FROM requests", [], |r| r.get::<_, i64>(0))
                        .unwrap()
                };
                assert_eq!(count(), 0);
                let ack = store.writer.enqueue(&ticket, reserve(Uuid::new_v4(), 2));
                assert_eq!(ack.blocking_recv().unwrap(), Ok(()));
                assert_eq!(count(), 0);
                Ok(())
            })
            .unwrap();
        assert_eq!(store.kpis(1).unwrap().requests, 1);
        let output = store.ledger().unwrap();
        assert_eq!(output["customers"][0]["requests"], 1);
        assert_eq!(output["writer"]["transactions"], 1);
        assert_eq!(output["writer"]["operations"], 1);
        assert_eq!(
            output["writer"]["commitUs"],
            output["writer"]["maxCommitUs"]
        );
    }

    #[test]
    fn full_wal_batch_preserves_request_limit_and_duplicate_precedence() {
        let store = Store::open(None, Default::default(), false).unwrap();
        let repeated = Uuid::new_v4();
        let mut jobs = vec![];
        let mut acks = vec![];
        for n in 0..WAL_BATCH {
            let key = if n == 0 || n == WAL_BATCH - 1 {
                repeated
            } else {
                Uuid::new_v4()
            };
            let (reply, rx) = oneshot::channel();
            acks.push(rx);
            jobs.push(Job {
                queued: Instant::now(),
                ticket: store.writer.ticket().unwrap(),
                op: reserve(key, 64),
                reply,
            });
        }
        let mut db = store.db.lock().unwrap();
        let (results, _) = commit(&mut db, &jobs).unwrap();
        assert!(results[..64].iter().all(Result::is_ok));
        assert!(
            results[64..WAL_BATCH - 1]
                .iter()
                .all(|v| *v == Err((429, "customer_limit")))
        );
        assert_eq!(results[WAL_BATCH - 1], Err((409, "duplicate_request")));
        assert_eq!(db.accepted["buyer"], 64);
        assert_eq!(db.stats.max_batch, WAL_BATCH);
        assert_eq!(db.stats.transactions, 1);
    }
}
