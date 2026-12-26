//! SQLite persistence for managed SLM Teaching jobs (`/v1/teaching/jobs`) with
//! fixed-recipe validation, atomic worker claiming, transparent GPU billing, and Zero-Retention.

use super::{Store, db};
use crate::rules::Check;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) fn initialize(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS teaching_jobs(
          id TEXT PRIMARY KEY,
          customer TEXT NOT NULL,
          base_model TEXT NOT NULL,
          method TEXT NOT NULL,
          input_file_id TEXT NOT NULL,
          recipe_json TEXT NOT NULL,
          status TEXT NOT NULL,
          zero_retention INTEGER NOT NULL DEFAULT 1,
          estimated_nano_usd INTEGER NOT NULL DEFAULT 0,
          billed_nano_usd INTEGER NOT NULL DEFAULT 0,
          gpu_seconds REAL NOT NULL DEFAULT 0,
          metrics_json TEXT,
          artifact_file_id TEXT,
          worker_id TEXT,
          error TEXT,
          created INTEGER NOT NULL DEFAULT(unixepoch()),
          started_at INTEGER,
          completed_at INTEGER
        );
        CREATE INDEX IF NOT EXISTS teaching_jobs_customer_created
          ON teaching_jobs(customer, created DESC);
        CREATE INDEX IF NOT EXISTS teaching_jobs_status_created
          ON teaching_jobs(status, created ASC);
        ",
    )
}

fn row_to_json(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let id: String = r.get(0)?;
    let customer: String = r.get(1)?;
    let base_model: String = r.get(2)?;
    let method: String = r.get(3)?;
    let input_file_id: String = r.get(4)?;
    let recipe_str: String = r.get(5)?;
    let status: String = r.get(6)?;
    let zero_retention: i64 = r.get(7)?;
    let estimated_nano: i64 = r.get(8)?;
    let billed_nano: i64 = r.get(9)?;
    let gpu_seconds: f64 = r.get(10)?;
    let metrics_str: Option<String> = r.get(11)?;
    let artifact_file_id: Option<String> = r.get(12)?;
    let worker_id: Option<String> = r.get(13)?;
    let error_msg: Option<String> = r.get(14)?;
    let created: i64 = r.get(15)?;
    let started_at: Option<i64> = r.get(16)?;
    let completed_at: Option<i64> = r.get(17)?;

    let recipe = serde_json::from_str::<Value>(&recipe_str).unwrap_or_else(|_| json!({}));
    let metrics = metrics_str
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or(Value::Null);

    Ok(json!({
        "id": id,
        "object": "teaching.job",
        "customer": customer,
        "baseModel": base_model,
        "method": method,
        "inputFileId": input_file_id,
        "recipe": recipe,
        "status": status,
        "zeroRetention": zero_retention != 0,
        "estimatedNanoUsd": estimated_nano,
        "billedNanoUsd": billed_nano,
        "gpuSeconds": gpu_seconds,
        "metrics": metrics,
        "artifactFileId": artifact_file_id,
        "workerId": worker_id,
        "error": error_msg,
        "createdAt": created,
        "startedAt": started_at,
        "completedAt": completed_at,
    }))
}

const SELECT_COLS: &str = "id, customer, base_model, method, input_file_id, recipe_json, status,
    zero_retention, estimated_nano_usd, billed_nano_usd, gpu_seconds, metrics_json,
    artifact_file_id, worker_id, error, created, started_at, completed_at";

fn purge_input_if_zero_retention(conn: &Connection, file_id: &str, zero_retention: i64) {
    if zero_retention != 0 && !file_id.is_empty() {
        let _ = conn.execute("DELETE FROM files WHERE id = ?1", [file_id]);
    }
}

impl Store {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_teaching_job(
        &self,
        customer: &str,
        base_model: &str,
        method: &str,
        input_file_id: &str,
        recipe_json: &str,
        zero_retention: bool,
        estimated_nano_usd: i64,
    ) -> Check<Value> {
        let id = format!("teach_{}", Uuid::new_v4().simple());
        let ledger = self.db.lock().unwrap();
        db(ledger.conn.execute(
            "INSERT INTO teaching_jobs(
                id, customer, base_model, method, input_file_id, recipe_json,
                status, zero_retention, estimated_nano_usd
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, 'queued', ?7, ?8)",
            params![
                &id,
                customer,
                base_model,
                method,
                input_file_id,
                recipe_json,
                i64::from(zero_retention),
                estimated_nano_usd,
            ],
        ))?;
        let _ = ledger.conn.execute(
            "INSERT INTO audit_log(actor, action, target, detail) VALUES(?1, ?2, ?3, ?4)",
            params![
                customer,
                "teaching.create",
                &id,
                format!("base={base_model} method={method} zero_retention={zero_retention}")
            ],
        );
        db(ledger.conn.query_row(
            &format!("SELECT {SELECT_COLS} FROM teaching_jobs WHERE id = ?1"),
            [&id],
            row_to_json,
        ))
    }

    pub(crate) fn list_teaching_jobs(&self, customer: Option<&str>) -> Check<Value> {
        self.read(|conn| {
            let rows = if let Some(c) = customer {
                let mut stmt = db(conn.prepare(&format!(
                    "SELECT {SELECT_COLS} FROM teaching_jobs WHERE customer = ?1
                     ORDER BY created DESC, id DESC LIMIT 100"
                )))?;
                let mapped = db(stmt.query_map([c], row_to_json))?;
                db(mapped.collect::<rusqlite::Result<Vec<_>>>())?
            } else {
                let mut stmt = db(conn.prepare(&format!(
                    "SELECT {SELECT_COLS} FROM teaching_jobs
                     ORDER BY created DESC, id DESC LIMIT 100"
                )))?;
                let mapped = db(stmt.query_map([], row_to_json))?;
                db(mapped.collect::<rusqlite::Result<Vec<_>>>())?
            };
            Ok(json!({"object": "list", "data": rows}))
        })
    }

    pub(crate) fn get_teaching_job(&self, id: &str, customer: Option<&str>) -> Check<Value> {
        self.read(|conn| {
            let row = if let Some(c) = customer {
                db(conn
                    .query_row(
                        &format!(
                            "SELECT {SELECT_COLS} FROM teaching_jobs WHERE id = ?1 AND customer = ?2"
                        ),
                        params![id, c],
                        row_to_json,
                    )
                    .optional())?
            } else {
                db(conn
                    .query_row(
                        &format!("SELECT {SELECT_COLS} FROM teaching_jobs WHERE id = ?1"),
                        [id],
                        row_to_json,
                    )
                    .optional())?
            };
            row.ok_or((404, "unknown_teaching_job"))
        })
    }

    pub(crate) fn cancel_teaching_job(&self, id: &str, customer: Option<&str>) -> Check<Value> {
        let ledger = self.db.lock().unwrap();
        let found: Option<(String, String, i64)> = if let Some(c) = customer {
            db(ledger
                .conn
                .query_row(
                    "SELECT status, input_file_id, zero_retention FROM teaching_jobs
                     WHERE id = ?1 AND customer = ?2",
                    params![id, c],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional())?
        } else {
            db(ledger
                .conn
                .query_row(
                    "SELECT status, input_file_id, zero_retention FROM teaching_jobs WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional())?
        };
        let Some((status, input_file_id, zero_retention)) = found else {
            return Err((404, "unknown_teaching_job"));
        };
        if status != "queued" {
            return Err((409, "teaching_job_not_cancellable"));
        }
        db(ledger.conn.execute(
            "UPDATE teaching_jobs SET status = 'cancelled', completed_at = unixepoch() WHERE id = ?1",
            [id],
        ))?;
        purge_input_if_zero_retention(&ledger.conn, &input_file_id, zero_retention);
        let _ = ledger.conn.execute(
            "INSERT INTO audit_log(actor, action, target, detail) VALUES(?1, ?2, ?3, ?4)",
            params![
                customer.unwrap_or("operator"),
                "teaching.cancel",
                id,
                format!("purged_input={}", zero_retention != 0)
            ],
        );
        db(ledger.conn.query_row(
            &format!("SELECT {SELECT_COLS} FROM teaching_jobs WHERE id = ?1"),
            [id],
            row_to_json,
        ))
    }

    pub(crate) fn claim_next_teaching_job(&self, worker_id: &str) -> Check<Value> {
        let mut ledger = self.db.lock().unwrap();
        let tx = db(ledger.conn.transaction())?;
        let next_id: Option<String> = db(tx
            .query_row(
                "SELECT id FROM teaching_jobs WHERE status = 'queued' ORDER BY created ASC, id ASC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional())?;
        let Some(id) = next_id else {
            return Ok(json!({"job": Value::Null}));
        };
        db(tx.execute(
            "UPDATE teaching_jobs SET status = 'running', worker_id = ?2, started_at = unixepoch()
             WHERE id = ?1 AND status = 'queued'",
            params![&id, worker_id],
        ))?;
        let job = db(tx.query_row(
            &format!("SELECT {SELECT_COLS} FROM teaching_jobs WHERE id = ?1"),
            [&id],
            row_to_json,
        ))?;
        let _ = tx.execute(
            "INSERT INTO audit_log(actor, action, target, detail) VALUES(?1, ?2, ?3, ?4)",
            params![worker_id, "teaching.claim", &id, ""],
        );
        db(tx.commit())?;
        Ok(json!({"job": job}))
    }

    pub(crate) fn complete_teaching_job(
        &self,
        id: &str,
        gpu_seconds: f64,
        billed_nano_usd: i64,
        metrics: &Value,
        artifact_file_id: Option<&str>,
    ) -> Check<Value> {
        let mut ledger = self.db.lock().unwrap();
        let tx = db(ledger.conn.transaction())?;
        let existing: Option<(String, String, i64)> = db(tx
            .query_row(
                "SELECT status, input_file_id, zero_retention FROM teaching_jobs WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional())?;
        let Some((status, input_file_id, zero_retention)) = existing else {
            return Err((404, "unknown_teaching_job"));
        };
        if status != "running" {
            return Err((409, "teaching_job_not_running"));
        }
        let metrics_str = serde_json::to_string(metrics).unwrap_or_else(|_| "{}".into());
        db(tx.execute(
            "UPDATE teaching_jobs
             SET status = 'completed',
                 gpu_seconds = ?2,
                 billed_nano_usd = ?3,
                 metrics_json = ?4,
                 artifact_file_id = ?5,
                 completed_at = unixepoch()
             WHERE id = ?1",
            params![
                id,
                gpu_seconds,
                billed_nano_usd,
                &metrics_str,
                artifact_file_id
            ],
        ))?;
        purge_input_if_zero_retention(&tx, &input_file_id, zero_retention);
        let _ = tx.execute(
            "INSERT INTO audit_log(actor, action, target, detail) VALUES(?1, ?2, ?3, ?4)",
            params![
                "operator",
                "teaching.complete",
                id,
                format!(
                    "gpu_s={gpu_seconds:.2} billed_nano={billed_nano_usd} purged_input={}",
                    zero_retention != 0
                )
            ],
        );
        let job = db(tx.query_row(
            &format!("SELECT {SELECT_COLS} FROM teaching_jobs WHERE id = ?1"),
            [id],
            row_to_json,
        ))?;
        db(tx.commit())?;
        Ok(job)
    }

    pub(crate) fn fail_teaching_job(
        &self,
        id: &str,
        error_msg: &str,
        gpu_seconds: f64,
    ) -> Check<Value> {
        let mut ledger = self.db.lock().unwrap();
        let tx = db(ledger.conn.transaction())?;
        let existing: Option<(String, String, i64)> = db(tx
            .query_row(
                "SELECT status, input_file_id, zero_retention FROM teaching_jobs WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional())?;
        let Some((status, input_file_id, zero_retention)) = existing else {
            return Err((404, "unknown_teaching_job"));
        };
        if !matches!(status.as_str(), "queued" | "running") {
            return Err((409, "teaching_job_already_finished"));
        }
        let clipped: String = error_msg.chars().take(400).collect();
        db(tx.execute(
            "UPDATE teaching_jobs
             SET status = 'failed',
                 gpu_seconds = ?2,
                 billed_nano_usd = 0,
                 error = ?3,
                 completed_at = unixepoch()
             WHERE id = ?1",
            params![id, gpu_seconds, &clipped],
        ))?;
        purge_input_if_zero_retention(&tx, &input_file_id, zero_retention);
        let _ = tx.execute(
            "INSERT INTO audit_log(actor, action, target, detail) VALUES(?1, ?2, ?3, ?4)",
            params![
                "operator",
                "teaching.fail",
                id,
                format!("purged_input={}", zero_retention != 0)
            ],
        );
        let job = db(tx.query_row(
            &format!("SELECT {SELECT_COLS} FROM teaching_jobs WHERE id = ?1"),
            [id],
            row_to_json,
        ))?;
        db(tx.commit())?;
        Ok(job)
    }
}
