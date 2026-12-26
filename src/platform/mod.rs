//! OpenAI-compatible commercial platform endpoints grouped by domain:
//! - `embeddings`: `/v1/embeddings`
//! - `batches`: `/v1/batches` + crash recovery
//! - `files`: `/v1/files`
//! - `billing`: `/v1/billing/webhook`
//! - `teaching`: `/v1/teaching/jobs` + `/admin/teaching/*` (SLM Teaching Cloud)

mod batches;
mod billing;
mod embeddings;
mod files;
mod teaching;

pub(crate) use batches::{handle_batches, resume_pending_batches};
pub(crate) use billing::handle_billing_webhook;
pub(crate) use embeddings::handle_embeddings;
pub(crate) use files::handle_files;
pub(crate) use teaching::{handle_admin_teaching, handle_teaching};

use crate::{App, error, guard};
use axum::response::Response;
use serde_json::Value;
use uuid::Uuid;

pub(super) fn check_guard_limits(
    app: &App,
    subject: &str,
    body: &Value,
    rpm_override: Option<u64>,
    tpm_override: Option<u64>,
    trace: Uuid,
) -> Result<(), Response> {
    if let Err(rej) = app
        .guard
        .check_with_limits(subject, body, rpm_override, tpm_override)
    {
        return Err(match rej {
            guard::GuardRejection::RateLimited {
                code,
                retry_after_secs,
            } => {
                let mut res = error(429, code, Some(trace), true);
                res.headers_mut()
                    .insert("retry-after", retry_after_secs.into());
                res
            }
            guard::GuardRejection::PolicyBlocked { code } => error(400, code, Some(trace), false),
        });
    }
    Ok(())
}
