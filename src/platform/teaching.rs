//! Managed SLM Teaching Cloud API (`/v1/teaching/jobs` & `/admin/teaching/*`).
//!
//! Enforces strict fixed-recipe parameters (zero arbitrary code execution), fail-closed JSONL
//! validation, secret scanning via `guard`, transparent GPU cost estimation, and Zero-Retention.

use super::check_guard_limits;
use crate::{App, error, response, rules::Check};
use axum::{
    body::{Body, to_bytes},
    extract::Request,
    response::Response,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

// Transparent baseline estimate: $0.005/step (= 5,000,000 nano-USD/step) for SLM LoRA/DPO.
const ESTIMATE_NANO_USD_PER_STEP: i64 = 5_000_000;
const MIN_TEACHING_EXAMPLES: usize = 3;
const MAX_TEACHING_EXAMPLES: usize = 50_000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateTeachingRequest {
    base_model: String,
    #[serde(default = "default_method")]
    method: String,
    input_file_id: String,
    #[serde(default = "default_steps")]
    steps: u32,
    #[serde(default = "default_rank")]
    rank: u32,
    #[serde(default = "default_lr")]
    lr: f64,
    #[serde(default = "default_beta")]
    beta: f64,
    #[serde(default = "default_seed")]
    seed: u32,
    #[serde(default = "default_zero_retention")]
    zero_retention: bool,
}

fn default_method() -> String {
    "dpo".into()
}
fn default_steps() -> u32 {
    30
}
fn default_rank() -> u32 {
    8
}
fn default_lr() -> f64 {
    5e-5
}
fn default_beta() -> f64 {
    0.1
}
fn default_seed() -> u32 {
    42
}
fn default_zero_retention() -> bool {
    true
}

fn valid_model_slug(raw: &str) -> bool {
    let s = raw.trim();
    (2..=64).contains(&s.len())
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn validate_dataset_jsonl(bytes: &[u8], method: &str) -> Check<usize> {
    let text = std::str::from_utf8(bytes).map_err(|_| (400, "invalid_teaching_dataset"))?;
    let mut count = 0usize;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let row: Value =
            serde_json::from_str(line).map_err(|_| (400, "invalid_teaching_dataset"))?;
        if !row.is_object() {
            return Err((400, "invalid_teaching_dataset"));
        }
        let prompt = row["prompt"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or((400, "invalid_teaching_dataset"))?;
        if method == "dpo" {
            let chosen = row["chosen"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or((400, "invalid_teaching_dataset"))?;
            let rejected = row["rejected"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or((400, "invalid_teaching_dataset"))?;
            if chosen == rejected {
                return Err((400, "invalid_teaching_dataset"));
            }
        } else {
            let completion = row["completion"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or((400, "invalid_teaching_dataset"))?;
            if prompt.is_empty() || completion.is_empty() {
                return Err((400, "invalid_teaching_dataset"));
            }
        }
        count += 1;
        if count > MAX_TEACHING_EXAMPLES {
            return Err((400, "teaching_dataset_too_large"));
        }
    }
    if count < MIN_TEACHING_EXAMPLES {
        return Err((400, "teaching_dataset_too_small"));
    }
    Ok(count)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_teaching(
    app: &Arc<App>,
    req: Request,
    customer: Option<&str>,
    guard_subject: &str,
    rpm_override: Option<u64>,
    tpm_override: Option<u64>,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    let owner = customer.unwrap_or("__operator__");
    let scope = customer;

    if method == "GET" && path == "/v1/teaching/jobs" {
        return match app.store.list_teaching_jobs(scope) {
            Ok(data) => response(200, Body::from(data.to_string()), "application/json", None),
            Err((s, c)) => error(s, c, None, false),
        };
    }

    if let Some(rest) = path.strip_prefix("/v1/teaching/jobs/") {
        if method == "GET" && !rest.contains('/') {
            return match app.store.get_teaching_job(rest, scope) {
                Ok(data) => response(200, Body::from(data.to_string()), "application/json", None),
                Err((s, c)) => error(s, c, None, false),
            };
        }
        if method == "POST"
            && let Some(id) = rest.strip_suffix("/cancel")
            && !id.contains('/')
        {
            return match app.store.cancel_teaching_job(id, scope) {
                Ok(data) => response(200, Body::from(data.to_string()), "application/json", None),
                Err((s, c)) => error(s, c, None, false),
            };
        }
        if method == "GET"
            && let Some(id) = rest.strip_suffix("/artifact")
            && !id.contains('/')
        {
            let job = match app.store.get_teaching_job(id, scope) {
                Ok(j) => j,
                Err((s, c)) => return error(s, c, None, false),
            };
            let Some(art_id) = job["artifactFileId"].as_str().filter(|s| !s.is_empty()) else {
                return error(404, "artifact_not_ready", None, false);
            };
            return match app.store.get_file_content(art_id, None) {
                Ok(bytes) => response(200, Body::from(bytes), "application/gzip", None),
                Err((s, c)) => error(s, c, None, false),
            };
        }
        return error(404, "unknown_route", None, false);
    }

    if method != "POST" || path != "/v1/teaching/jobs" {
        return error(405, "method_not_allowed", None, false);
    }

    let trace = Uuid::new_v4();
    let Ok(bytes) = to_bytes(req.into_body(), 1024 * 1024).await else {
        return error(413, "body_too_large", Some(trace), false);
    };
    let Ok(input) = serde_json::from_slice::<CreateTeachingRequest>(&bytes) else {
        return error(400, "invalid_teaching_request", Some(trace), false);
    };
    if !valid_model_slug(&input.base_model)
        || !matches!(input.method.as_str(), "dpo" | "sft")
        || !(1..=2000).contains(&input.steps)
        || !(4..=64).contains(&input.rank)
        || !input.lr.is_finite()
        || !(1e-6..=1e-2).contains(&input.lr)
        || !input.beta.is_finite()
        || !(0.01..=1.0).contains(&input.beta)
    {
        return error(400, "invalid_teaching_recipe", Some(trace), false);
    }

    let raw_dataset = match app.store.get_file_content(&input.input_file_id, scope) {
        Ok(b) => b,
        Err((s, c)) => return error(s, c, Some(trace), false),
    };
    let example_count = match validate_dataset_jsonl(&raw_dataset, &input.method) {
        Ok(n) => n,
        Err((s, c)) => return error(s, c, Some(trace), false),
    };

    // Screen dataset sample through guard so unredacted secrets fail closed before GPU scheduling.
    let sample_text = String::from_utf8_lossy(&raw_dataset);
    let guard_probe = json!({"input": sample_text.as_ref()});
    if let Err(res) = check_guard_limits(
        app,
        guard_subject,
        &guard_probe,
        rpm_override,
        tpm_override,
        trace,
    ) {
        return res;
    }

    let estimated_nano_usd = (input.steps as i64).saturating_mul(ESTIMATE_NANO_USD_PER_STEP);
    let recipe = json!({
        "steps": input.steps,
        "rank": input.rank,
        "lr": input.lr,
        "beta": input.beta,
        "seed": input.seed,
        "examples": example_count,
    });
    let recipe_json = serde_json::to_string(&recipe).unwrap_or_else(|_| "{}".into());

    match app.store.create_teaching_job(
        owner,
        input.base_model.trim(),
        &input.method,
        &input.input_file_id,
        &recipe_json,
        input.zero_retention,
        estimated_nano_usd,
    ) {
        Ok(job) => response(
            201,
            Body::from(job.to_string()),
            "application/json",
            Some(trace),
        ),
        Err((s, c)) => error(s, c, Some(trace), false),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClaimRequest {
    #[serde(default = "default_worker")]
    worker_id: String,
}

fn default_worker() -> String {
    "gpu-worker-0".into()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CompleteRequest {
    gpu_seconds: f64,
    #[serde(default)]
    billed_nano_usd: Option<i64>,
    #[serde(default)]
    metrics: Value,
    #[serde(default)]
    artifact_file_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FailRequest {
    error: String,
    #[serde(default)]
    gpu_seconds: f64,
}

pub(crate) fn handle_admin_teaching(
    app: &App,
    method: &str,
    path: &str,
    bytes: &[u8],
) -> Check<Value> {
    if method == "GET" && path == "/admin/teaching/jobs" {
        return app.store.list_teaching_jobs(None);
    }
    if method != "POST" {
        return Err((405, "method_not_allowed"));
    }
    if path == "/admin/teaching/claim" {
        let input: ClaimRequest = if bytes.is_empty() {
            ClaimRequest {
                worker_id: default_worker(),
            }
        } else {
            serde_json::from_slice(bytes).map_err(|_| (400, "invalid_admin_request"))?
        };
        return app.store.claim_next_teaching_job(input.worker_id.trim());
    }
    if let Some(rest) = path.strip_prefix("/admin/teaching/jobs/") {
        if let Some(id) = rest.strip_suffix("/complete")
            && !id.contains('/')
        {
            let input: CompleteRequest =
                serde_json::from_slice(bytes).map_err(|_| (400, "invalid_admin_request"))?;
            if !input.gpu_seconds.is_finite() || input.gpu_seconds < 0.0 {
                return Err((400, "invalid_admin_request"));
            }
            // Transparent default GPU billing: $0.0005 / GPU-sec (= 500,000 nano-USD / sec).
            let billed = input
                .billed_nano_usd
                .unwrap_or_else(|| (input.gpu_seconds * 500_000.0).round() as i64)
                .max(0);
            return app.store.complete_teaching_job(
                id,
                input.gpu_seconds,
                billed,
                &input.metrics,
                input.artifact_file_id.as_deref(),
            );
        }
        if let Some(id) = rest.strip_suffix("/fail")
            && !id.contains('/')
        {
            let input: FailRequest =
                serde_json::from_slice(bytes).map_err(|_| (400, "invalid_admin_request"))?;
            if !input.gpu_seconds.is_finite() || input.gpu_seconds < 0.0 {
                return Err((400, "invalid_admin_request"));
            }
            return app
                .store
                .fail_teaching_job(id, &input.error, input.gpu_seconds);
        }
    }
    Err((404, "unknown_route"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{rules::Rules, store::Store};

    #[test]
    fn teaching_recipe_and_zero_retention_lifecycle() {
        assert!(valid_model_slug("qwen2.5-0.5b-instruct"));
        assert!(!valid_model_slug("../escape"));
        assert!(!valid_model_slug("a/b"));

        let good_jsonl = concat!(
            "{\"prompt\":\"p1\",\"chosen\":\"c1\",\"rejected\":\"r1\"}\n",
            "{\"prompt\":\"p2\",\"chosen\":\"c2\",\"rejected\":\"r2\"}\n",
            "{\"prompt\":\"p3\",\"chosen\":\"c3\",\"rejected\":\"r3\"}\n"
        );
        assert_eq!(
            validate_dataset_jsonl(good_jsonl.as_bytes(), "dpo").unwrap(),
            3
        );
        assert!(
            validate_dataset_jsonl(
                b"{\"prompt\":\"p1\",\"chosen\":\"x\",\"rejected\":\"x\"}\n",
                "dpo"
            )
            .is_err()
        );

        let store = Store::open(None, Rules::default(), false).unwrap();
        let input_file = store
            .create_file("acme", "pairs.jsonl", "teaching", good_jsonl.as_bytes())
            .unwrap();
        let file_id = input_file["id"].as_str().unwrap().to_owned();

        let job = store
            .create_teaching_job(
                "acme",
                "qwen2.5-0.5b-instruct",
                "dpo",
                &file_id,
                r#"{"steps":30,"rank":8}"#,
                true,
                150_000_000,
            )
            .unwrap();
        let job_id = job["id"].as_str().unwrap().to_owned();
        assert_eq!(job["status"], "queued");

        let claimed = store.claim_next_teaching_job("precision-gpu2").unwrap();
        assert_eq!(claimed["job"]["id"], job_id);
        assert_eq!(claimed["job"]["status"], "running");

        let art_file = store
            .create_file(
                "__operator__",
                "adapter.tar.gz",
                "teaching-artifact",
                b"fake-tar-gz",
            )
            .unwrap();
        let art_id = art_file["id"].as_str().unwrap();

        let done = store
            .complete_teaching_job(
                &job_id,
                12.5,
                6_250_000,
                &json!({"valid_base_accuracy": 0.65, "valid_raw_accuracy": 0.95}),
                Some(art_id),
            )
            .unwrap();
        assert_eq!(done["status"], "completed");
        assert_eq!(done["billedNanoUsd"], 6_250_000);
        assert_eq!(done["metrics"]["valid_raw_accuracy"], 0.95);

        // Zero-Retention: customer input dataset blob MUST be purged after completion.
        assert!(store.get_file_content(&file_id, Some("acme")).is_err());
        // Artifact remains downloadable.
        assert_eq!(
            store.get_file_content(art_id, None).unwrap(),
            b"fake-tar-gz"
        );
    }
}
