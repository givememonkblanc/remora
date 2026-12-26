//! SQLite persistence for multi-tenant Org/API keys and asynchronous `/v1/batches` jobs.

use super::{Store, db};
use crate::rules::Check;
use ring::{
    digest::{SHA256, digest},
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub(crate) struct AuthenticatedKey {
    pub id: String,
    pub org: String,
    pub customer: String,
    pub rpm_limit: Option<u64>,
    pub tpm_limit: Option<u64>,
}

pub(crate) fn initialize(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS api_keys(
          id TEXT PRIMARY KEY,
          org TEXT NOT NULL,
          customer TEXT NOT NULL,
          label TEXT NOT NULL,
          key_hash TEXT NOT NULL UNIQUE,
          rpm_limit INTEGER,
          tpm_limit INTEGER,
          created INTEGER NOT NULL DEFAULT(unixepoch()),
          revoked INTEGER
        );
        CREATE INDEX IF NOT EXISTS api_keys_customer ON api_keys(customer);
        CREATE TABLE IF NOT EXISTS batches(
          id TEXT PRIMARY KEY,
          customer TEXT NOT NULL,
          model TEXT NOT NULL,
          status TEXT NOT NULL,
          requests_json TEXT NOT NULL,
          results_json TEXT,
          total INTEGER NOT NULL,
          completed INTEGER NOT NULL DEFAULT 0,
          failed INTEGER NOT NULL DEFAULT 0,
          created INTEGER NOT NULL DEFAULT(unixepoch()),
          completed_at INTEGER
        );
        CREATE INDEX IF NOT EXISTS batches_customer_created ON batches(customer, created DESC);
        CREATE TABLE IF NOT EXISTS files(
          id TEXT PRIMARY KEY,
          customer TEXT NOT NULL,
          filename TEXT NOT NULL,
          purpose TEXT NOT NULL,
          bytes INTEGER NOT NULL,
          sha256 TEXT NOT NULL,
          content BLOB NOT NULL,
          created INTEGER NOT NULL DEFAULT(unixepoch())
        );
        CREATE INDEX IF NOT EXISTS files_customer_created ON files(customer, created DESC);
        CREATE TABLE IF NOT EXISTS audit_log(
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          at INTEGER NOT NULL DEFAULT(unixepoch()),
          actor TEXT NOT NULL,
          action TEXT NOT NULL,
          target TEXT NOT NULL,
          detail TEXT NOT NULL DEFAULT ''
        );
        CREATE INDEX IF NOT EXISTS audit_log_at ON audit_log(at DESC, id DESC);
        ",
    )
}

fn sha256_hex(raw: &[u8]) -> String {
    let d = digest(&SHA256, raw);
    let mut out = String::with_capacity(64);
    for b in d.as_ref() {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn generate_secret_key() -> Check<String> {
    let rng = SystemRandom::new();
    let mut bytes = [0u8; 24];
    rng.fill(&mut bytes).map_err(|_| (500, "rng_unavailable"))?;
    let mut key = String::with_capacity(4 + 48);
    key.push_str("rmk_");
    for b in bytes {
        key.push_str(&format!("{b:02x}"));
    }
    Ok(key)
}

fn valid_ident(raw: &str) -> bool {
    let s = raw.trim();
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

impl Store {
    pub(crate) fn create_api_key(
        &self,
        org: &str,
        customer: &str,
        label: &str,
        rpm_limit: Option<u64>,
        tpm_limit: Option<u64>,
    ) -> Check<Value> {
        let org = org.trim();
        let customer = customer.trim();
        let label = label.trim();
        if !valid_ident(org) || !valid_ident(customer) || label.is_empty() || label.len() > 120 {
            return Err((400, "invalid_api_key_request"));
        }
        if rpm_limit == Some(0) || tpm_limit == Some(0) {
            return Err((400, "invalid_rate_limit"));
        }
        let id = format!("key_{}", Uuid::new_v4().simple());
        let plaintext = generate_secret_key()?;
        let hash = sha256_hex(plaintext.as_bytes());
        let ledger = self.db.lock().unwrap();
        db(ledger.conn.execute(
            "INSERT INTO api_keys(id, org, customer, label, key_hash, rpm_limit, tpm_limit)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                &id,
                org,
                customer,
                label,
                &hash,
                rpm_limit.map(|v| v as i64),
                tpm_limit.map(|v| v as i64),
            ],
        ))?;
        let _ = ledger.conn.execute(
            "INSERT INTO audit_log(actor, action, target, detail) VALUES(?1, ?2, ?3, ?4)",
            params![
                "operator",
                "api_key.create",
                &id,
                format!("org={org} customer={customer} label={label}")
            ],
        );
        Ok(json!({
            "id": id,
            "org": org,
            "customer": customer,
            "label": label,
            "key": plaintext,
            "rpmLimit": rpm_limit,
            "tpmLimit": tpm_limit,
        }))
    }

    pub(crate) fn list_api_keys(&self) -> Check<Value> {
        let ledger = self.db.lock().unwrap();
        let mut stmt = db(ledger.conn.prepare(
            "SELECT id, org, customer, label, rpm_limit, tpm_limit, created, revoked
             FROM api_keys ORDER BY created DESC, id DESC",
        ))?;
        let mapped = db(stmt.query_map([], |r| {
            let id: String = r.get(0)?;
            let org: String = r.get(1)?;
            let customer: String = r.get(2)?;
            let label: String = r.get(3)?;
            let rpm: Option<i64> = r.get(4)?;
            let tpm: Option<i64> = r.get(5)?;
            let created: i64 = r.get(6)?;
            let revoked: Option<i64> = r.get(7)?;
            Ok(json!({
                "id": id,
                "org": org,
                "customer": customer,
                "label": label,
                "rpmLimit": rpm,
                "tpmLimit": tpm,
                "createdAt": created,
                "revokedAt": revoked,
                "active": revoked.is_none(),
            }))
        }))?;
        let rows = db(mapped.collect::<rusqlite::Result<Vec<_>>>())?;
        Ok(json!({"keys": rows}))
    }

    pub(crate) fn revoke_api_key(&self, id: &str) -> Check<Value> {
        let ledger = self.db.lock().unwrap();
        let updated = db(ledger.conn.execute(
            "UPDATE api_keys SET revoked = unixepoch() WHERE id = ?1 AND revoked IS NULL",
            [id],
        ))?;
        if updated == 0 {
            let exists: bool = db(ledger.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM api_keys WHERE id = ?1)",
                [id],
                |r| r.get(0),
            ))?;
            if !exists {
                return Err((404, "unknown_api_key"));
            }
        }
        Ok(json!({"id": id, "revoked": true}))
    }

    pub(crate) fn authenticate_api_key(&self, bearer_value: &[u8]) -> Option<AuthenticatedKey> {
        let token = bearer_value.strip_prefix(b"Bearer ")?;
        if !token.starts_with(b"rmk_") || token.len() < 16 {
            return None;
        }
        let hash = sha256_hex(token);
        self.read(|conn| {
            let row = db(conn
                .query_row(
                    "SELECT id, org, customer, rpm_limit, tpm_limit
                     FROM api_keys WHERE key_hash = ?1 AND revoked IS NULL",
                    [hash],
                    |r| {
                        let rpm: Option<i64> = r.get(3)?;
                        let tpm: Option<i64> = r.get(4)?;
                        Ok(AuthenticatedKey {
                            id: r.get(0)?,
                            org: r.get(1)?,
                            customer: r.get(2)?,
                            rpm_limit: rpm.and_then(|v| u64::try_from(v).ok()),
                            tpm_limit: tpm.and_then(|v| u64::try_from(v).ok()),
                        })
                    },
                )
                .optional())?;
            Ok(row)
        })
        .ok()
        .flatten()
    }

    pub(crate) fn create_batch(
        &self,
        customer: &str,
        model: &str,
        requests_json: &str,
        total: usize,
    ) -> Check<Value> {
        let id = format!("batch_{}", Uuid::new_v4().simple());
        let ledger = self.db.lock().unwrap();
        db(ledger.conn.execute(
            "INSERT INTO batches(id, customer, model, status, requests_json, total)
             VALUES(?1, ?2, ?3, 'in_progress', ?4, ?5)",
            params![&id, customer, model, requests_json, total as i64],
        ))?;
        let created: i64 =
            db(ledger
                .conn
                .query_row("SELECT created FROM batches WHERE id = ?1", [&id], |r| {
                    r.get(0)
                }))?;
        Ok(json!({
            "id": id,
            "object": "batch",
            "model": model,
            "status": "in_progress",
            "request_counts": {
                "total": total,
                "completed": 0,
                "failed": 0,
            },
            "created_at": created,
            "completed_at": Value::Null,
        }))
    }

    pub(crate) fn batch_is_cancelled(&self, id: &str) -> bool {
        let ledger = self.db.lock().unwrap();
        ledger
            .conn
            .query_row("SELECT status FROM batches WHERE id = ?1", [id], |r| {
                r.get::<_, String>(0)
            })
            .ok()
            .is_some_and(|s| s == "cancelling" || s == "cancelled")
    }

    pub(crate) fn update_batch_progress(
        &self,
        id: &str,
        status: &str,
        completed: usize,
        failed: usize,
        results_json: Option<&str>,
        done: bool,
    ) {
        let ledger = self.db.lock().unwrap();
        if done {
            let _ = ledger.conn.execute(
                "UPDATE batches
                 SET status = ?2, completed = ?3, failed = ?4, results_json = ?5, completed_at = unixepoch()
                 WHERE id = ?1",
                params![id, status, completed as i64, failed as i64, results_json],
            );
        } else {
            let _ = ledger.conn.execute(
                "UPDATE batches SET completed = ?2, failed = ?3, results_json = ?4 WHERE id = ?1",
                params![id, completed as i64, failed as i64, results_json],
            );
        }
    }

    pub(crate) fn get_batch(&self, id: &str, scope_customer: Option<&str>) -> Check<Value> {
        struct BatchRow {
            id: String,
            owner: String,
            model: String,
            status: String,
            total: i64,
            completed: i64,
            failed: i64,
            created: i64,
            completed_at: Option<i64>,
            results_raw: Option<String>,
        }
        let ledger = self.db.lock().unwrap();
        let row = db(ledger
            .conn
            .query_row(
                "SELECT id, customer, model, status, total, completed, failed, created, completed_at, results_json
                 FROM batches WHERE id = ?1",
                [id],
                |r| {
                    Ok(BatchRow {
                        id: r.get(0)?,
                        owner: r.get(1)?,
                        model: r.get(2)?,
                        status: r.get(3)?,
                        total: r.get(4)?,
                        completed: r.get(5)?,
                        failed: r.get(6)?,
                        created: r.get(7)?,
                        completed_at: r.get(8)?,
                        results_raw: r.get(9)?,
                    })
                },
            )
            .optional())?;
        let Some(b) = row else {
            return Err((404, "unknown_batch"));
        };
        if let Some(cust) = scope_customer
            && b.owner != cust
        {
            return Err((404, "unknown_batch"));
        }
        let results: Value = b
            .results_raw
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_else(|| json!([]));
        Ok(json!({
            "id": b.id,
            "object": "batch",
            "customer": b.owner,
            "model": b.model,
            "status": b.status,
            "request_counts": {
                "total": b.total,
                "completed": b.completed,
                "failed": b.failed,
            },
            "created_at": b.created,
            "completed_at": b.completed_at,
            "results": results,
        }))
    }

    pub(crate) fn list_batches(&self, scope_customer: Option<&str>) -> Check<Value> {
        let ledger = self.db.lock().unwrap();
        let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "object": "batch",
                "customer": r.get::<_, String>(1)?,
                "model": r.get::<_, String>(2)?,
                "status": r.get::<_, String>(3)?,
                "request_counts": {
                    "total": r.get::<_, i64>(4)?,
                    "completed": r.get::<_, i64>(5)?,
                    "failed": r.get::<_, i64>(6)?,
                },
                "created_at": r.get::<_, i64>(7)?,
                "completed_at": r.get::<_, Option<i64>>(8)?,
            }))
        };
        let rows = if let Some(cust) = scope_customer {
            let mut stmt = db(ledger.conn.prepare(
                "SELECT id, customer, model, status, total, completed, failed, created, completed_at
                 FROM batches WHERE customer = ?1 ORDER BY created DESC LIMIT 100",
            ))?;
            let mapped = db(stmt.query_map([cust], map_row))?;
            db(mapped.collect::<rusqlite::Result<Vec<_>>>())?
        } else {
            let mut stmt = db(ledger.conn.prepare(
                "SELECT id, customer, model, status, total, completed, failed, created, completed_at
                 FROM batches ORDER BY created DESC LIMIT 100",
            ))?;
            let mapped = db(stmt.query_map([], map_row))?;
            db(mapped.collect::<rusqlite::Result<Vec<_>>>())?
        };
        Ok(json!({"object": "list", "data": rows}))
    }

    pub(crate) fn cancel_batch(&self, id: &str, scope_customer: Option<&str>) -> Check<Value> {
        // Verify ownership first.
        let current = self.get_batch(id, scope_customer)?;
        let status = current["status"].as_str().unwrap_or("");
        if matches!(status, "completed" | "failed" | "cancelled") {
            return Ok(current);
        }
        {
            let ledger = self.db.lock().unwrap();
            db(ledger.conn.execute(
                "UPDATE batches SET status = 'cancelling' WHERE id = ?1 AND status = 'in_progress'",
                [id],
            ))?;
        }
        self.get_batch(id, scope_customer)
    }

    pub(crate) fn pending_batches_for_recovery(
        &self,
    ) -> Vec<(String, String, String, String, Option<String>)> {
        let ledger = self.db.lock().unwrap();
        let _ = ledger.conn.execute(
            "UPDATE batches SET status = 'cancelled', completed_at = unixepoch() WHERE status = 'cancelling'",
            [],
        );
        let Ok(mut stmt) = ledger.conn.prepare(
            "SELECT id, customer, model, requests_json, results_json FROM batches WHERE status = 'in_progress'",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
            ))
        }) else {
            return Vec::new();
        };
        rows.filter_map(Result::ok).collect()
    }

    pub(crate) fn create_file(
        &self,
        customer: &str,
        filename: &str,
        purpose: &str,
        content: &[u8],
    ) -> Check<Value> {
        let filename = filename.trim();
        let purpose = purpose.trim();
        if filename.is_empty()
            || filename.len() > 160
            || filename.contains(['/', '\\', '\0'])
            || !matches!(
                purpose,
                "batch" | "fine-tune" | "assistants" | "evals" | "teaching" | "teaching-artifact"
            )
            || content.is_empty()
        {
            return Err((400, "invalid_file_upload"));
        }
        let id = format!("file_{}", Uuid::new_v4().simple());
        let hash = sha256_hex(content);
        let ledger = self.db.lock().unwrap();
        db(ledger.conn.execute(
            "INSERT INTO files(id, customer, filename, purpose, bytes, sha256, content)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                &id,
                customer,
                filename,
                purpose,
                content.len() as i64,
                &hash,
                content
            ],
        ))?;
        let created: i64 =
            db(ledger
                .conn
                .query_row("SELECT created FROM files WHERE id = ?1", [&id], |r| {
                    r.get(0)
                }))?;
        Ok(json!({
            "id": id,
            "object": "file",
            "bytes": content.len(),
            "created_at": created,
            "filename": filename,
            "purpose": purpose,
            "sha256": hash,
            "status": "processed",
        }))
    }

    pub(crate) fn list_files(&self, scope_customer: Option<&str>) -> Check<Value> {
        let ledger = self.db.lock().unwrap();
        let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "object": "file",
                "filename": r.get::<_, String>(1)?,
                "purpose": r.get::<_, String>(2)?,
                "bytes": r.get::<_, i64>(3)?,
                "sha256": r.get::<_, String>(4)?,
                "created_at": r.get::<_, i64>(5)?,
                "status": "processed",
            }))
        };
        let rows = if let Some(cust) = scope_customer {
            let mut stmt = db(ledger.conn.prepare(
                "SELECT id, filename, purpose, bytes, sha256, created
                 FROM files WHERE customer = ?1 ORDER BY created DESC LIMIT 200",
            ))?;
            let mapped = db(stmt.query_map([cust], map_row))?;
            db(mapped.collect::<rusqlite::Result<Vec<_>>>())?
        } else {
            let mut stmt = db(ledger.conn.prepare(
                "SELECT id, filename, purpose, bytes, sha256, created
                 FROM files ORDER BY created DESC LIMIT 200",
            ))?;
            let mapped = db(stmt.query_map([], map_row))?;
            db(mapped.collect::<rusqlite::Result<Vec<_>>>())?
        };
        Ok(json!({"object": "list", "data": rows}))
    }

    pub(crate) fn get_file(&self, id: &str, scope_customer: Option<&str>) -> Check<Value> {
        let ledger = self.db.lock().unwrap();
        let row = db(ledger
            .conn
            .query_row(
                "SELECT id, customer, filename, purpose, bytes, sha256, created FROM files WHERE id = ?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, i64>(6)?,
                    ))
                },
            )
            .optional())?;
        let Some((fid, owner, filename, purpose, bytes, hash, created)) = row else {
            return Err((404, "unknown_file"));
        };
        if let Some(cust) = scope_customer
            && owner != cust
        {
            return Err((404, "unknown_file"));
        }
        Ok(json!({
            "id": fid,
            "object": "file",
            "filename": filename,
            "purpose": purpose,
            "bytes": bytes,
            "sha256": hash,
            "created_at": created,
            "status": "processed",
        }))
    }

    pub(crate) fn get_file_content(
        &self,
        id: &str,
        scope_customer: Option<&str>,
    ) -> Check<Vec<u8>> {
        let ledger = self.db.lock().unwrap();
        let row = db(ledger
            .conn
            .query_row(
                "SELECT customer, content FROM files WHERE id = ?1",
                [id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)),
            )
            .optional())?;
        let Some((owner, content)) = row else {
            return Err((404, "unknown_file"));
        };
        if let Some(cust) = scope_customer
            && owner != cust
        {
            return Err((404, "unknown_file"));
        }
        Ok(content)
    }

    pub(crate) fn delete_file(&self, id: &str, scope_customer: Option<&str>) -> Check<Value> {
        // Verify ownership first.
        let _ = self.get_file(id, scope_customer)?;
        let ledger = self.db.lock().unwrap();
        db(ledger.conn.execute("DELETE FROM files WHERE id = ?1", [id]))?;
        Ok(json!({"id": id, "object": "file", "deleted": true}))
    }

    pub(crate) fn customer_usage(&self, customer: &str, hours: u64) -> Check<Value> {
        let clamped_hours = hours.clamp(1, 24 * 365);
        let since = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
            - (clamped_hours as i64 * 3600);
        self.read(|conn| {
            let mut stmt = db(conn.prepare(
                "SELECT r.model, count(*), sum(r.state='charged'),
                        coalesce(sum(a.input), 0), coalesce(sum(a.output), 0),
                        coalesce(sum(r.revenue), 0)
                 FROM requests r
                 LEFT JOIN (
                   SELECT request, sum(input) AS input, sum(output) AS output
                   FROM attempts GROUP BY request
                 ) a ON r.id = a.request
                 WHERE r.customer = ?1 AND r.created >= ?2
                 GROUP BY r.model ORDER BY r.model",
            ))?;
            let mapped = db(stmt.query_map(params![customer, since], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            }))?;
            let rows = db(mapped.collect::<rusqlite::Result<Vec<_>>>())?;
            let mut total_reqs = 0i64;
            let mut total_charged = 0i64;
            let mut total_in = 0i64;
            let mut total_out = 0i64;
            let mut total_rev = 0i64;
            let mut by_model = Vec::with_capacity(rows.len());
            for (model, reqs, charged, inp, out, rev) in rows {
                total_reqs += reqs;
                total_charged += charged;
                total_in += inp;
                total_out += out;
                total_rev += rev;
                by_model.push(json!({
                    "model": model,
                    "requests": reqs,
                    "charged": charged,
                    "inputTokens": inp,
                    "outputTokens": out,
                    "revenueNanoUsd": rev,
                }));
            }
            Ok(json!({
                "customer": customer,
                "windowHours": clamped_hours,
                "totals": {
                    "requests": total_reqs,
                    "charged": total_charged,
                    "inputTokens": total_in,
                    "outputTokens": total_out,
                    "revenueNanoUsd": total_rev,
                },
                "byModel": by_model,
            }))
        })
    }

    pub(crate) fn org_summary(&self) -> Check<Value> {
        self.read(|conn| {
            let mut stmt = db(conn.prepare(
                "SELECT k.org, k.customer,
                        count(*) AS total_keys,
                        sum(k.revoked IS NULL) AS active_keys,
                        coalesce((SELECT count(*) FROM requests r WHERE r.customer = k.customer), 0) AS requests,
                        coalesce((SELECT sum(coalesce(r.revenue, 0)) FROM requests r WHERE r.customer = k.customer), 0) AS revenue
                 FROM api_keys k
                 GROUP BY k.org, k.customer
                 ORDER BY k.org, k.customer",
            ))?;
            let mapped = db(stmt.query_map([], |r| {
                Ok(json!({
                    "org": r.get::<_, String>(0)?,
                    "customer": r.get::<_, String>(1)?,
                    "totalKeys": r.get::<_, i64>(2)?,
                    "activeKeys": r.get::<_, i64>(3)?,
                    "requests": r.get::<_, i64>(4)?,
                    "revenueNanoUsd": r.get::<_, i64>(5)?,
                }))
            }))?;
            let orgs = db(mapped.collect::<rusqlite::Result<Vec<_>>>())?;
            Ok(json!({"orgs": orgs}))
        })
    }

    pub(crate) fn record_audit(&self, actor: &str, action: &str, target: &str, detail: &str) {
        if let Ok(ledger) = self.db.lock() {
            let _ = ledger.conn.execute(
                "INSERT INTO audit_log(actor, action, target, detail) VALUES(?1, ?2, ?3, ?4)",
                params![actor, action, target, detail],
            );
        }
    }

    pub(crate) fn list_audit_log(&self, limit: usize) -> Check<Value> {
        let cap = limit.clamp(1, 200) as i64;
        self.read(|conn| {
            let mut stmt = db(conn.prepare(
                "SELECT id, at, actor, action, target, detail
                 FROM audit_log ORDER BY at DESC, id DESC LIMIT ?1",
            ))?;
            let mapped = db(stmt.query_map([cap], |r| {
                Ok(json!({
                    "id": r.get::<_, i64>(0)?,
                    "at": r.get::<_, i64>(1)?,
                    "actor": r.get::<_, String>(2)?,
                    "action": r.get::<_, String>(3)?,
                    "target": r.get::<_, String>(4)?,
                    "detail": r.get::<_, String>(5)?,
                }))
            }))?;
            let entries = db(mapped.collect::<rusqlite::Result<Vec<_>>>())?;
            Ok(json!({"entries": entries}))
        })
    }

    pub(crate) fn list_recent_batches(&self, limit: usize) -> Check<Value> {
        let cap = limit.clamp(1, 50) as i64;
        self.read(|conn| {
            let mut stmt = db(conn.prepare(
                "SELECT id, customer, model, status, total, completed, failed, created
                 FROM batches ORDER BY created DESC, id DESC LIMIT ?1",
            ))?;
            let mapped = db(stmt.query_map([cap], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "customer": r.get::<_, String>(1)?,
                    "model": r.get::<_, String>(2)?,
                    "status": r.get::<_, String>(3)?,
                    "total": r.get::<_, i64>(4)?,
                    "completed": r.get::<_, i64>(5)?,
                    "failed": r.get::<_, i64>(6)?,
                    "created": r.get::<_, i64>(7)?,
                }))
            }))?;
            let batches = db(mapped.collect::<rusqlite::Result<Vec<_>>>())?;
            Ok(json!({"batches": batches}))
        })
    }
}
