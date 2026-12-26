//! Sliding-window RPM/TPM rate limiter and opt-in prompt moderation/secret guard.
//!
//! Zero external dependencies beyond `serde_json` and Rust `std`. Disabled by default so existing
//! local configs remain 100% backwards-compatible until `rpmLimit`, `tpmLimit`,
//! `blockPromptSecrets`, or `blockedPatterns` are configured.

use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};

const WINDOW: Duration = Duration::from_secs(60);

const DEFAULT_CLOUD_FORBIDDEN_MARKERS: &[&str] = &[
    "[internal-only]",
    "[confidential]",
    "[cloud-forbidden]",
    "-----begin ",
    "private key-----",
];

#[derive(Default, Clone)]
pub struct GuardPolicy {
    pub rpm_limit: Option<u64>,
    pub tpm_limit: Option<u64>,
    pub block_prompt_secrets: bool,
    pub blocked_patterns: Vec<String>,
    pub cloud_forbidden_patterns: Vec<String>,
}

pub enum GuardRejection {
    RateLimited {
        code: &'static str,
        retry_after_secs: u64,
    },
    PolicyBlocked {
        code: &'static str,
    },
}

pub struct Guard {
    policy: GuardPolicy,
    blocked_lower: Vec<String>,
    cloud_forbidden_lower: Vec<String>,
    buckets: Mutex<HashMap<String, VecDeque<(Instant, u64)>>>,
}

impl Guard {
    pub fn new(policy: GuardPolicy) -> Self {
        let blocked_lower = policy
            .blocked_patterns
            .iter()
            .map(|p| p.trim().to_ascii_lowercase())
            .filter(|p| !p.is_empty())
            .collect();
        let cloud_forbidden_lower = policy
            .cloud_forbidden_patterns
            .iter()
            .map(|p| p.trim().to_ascii_lowercase())
            .filter(|p| !p.is_empty())
            .collect();
        Self {
            policy,
            blocked_lower,
            cloud_forbidden_lower,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    /// Returns `true` when the payload carries internal/confidential data that MUST NEVER be sent
    /// to external cloud models (Claude/OpenAI/Gemini) and must stay strictly on local/internal SLMs.
    pub fn is_cloud_forbidden(&self, body: &Value) -> bool {
        let mut matched = false;
        visit_body_texts(body, &mut |text| {
            if matched {
                return;
            }
            if contains_secret(text) {
                matched = true;
                return;
            }
            let low = text.to_ascii_lowercase();
            if DEFAULT_CLOUD_FORBIDDEN_MARKERS
                .iter()
                .any(|m| low.contains(m))
                || self.cloud_forbidden_lower.iter().any(|p| low.contains(p))
            {
                matched = true;
            }
        });
        matched
    }

    #[cfg(test)]
    pub fn check(&self, subject: &str, body: &Value) -> Result<(), GuardRejection> {
        self.check_with_limits(subject, body, None, None)
    }

    pub fn check_with_limits(
        &self,
        subject: &str,
        body: &Value,
        rpm_override: Option<u64>,
        tpm_override: Option<u64>,
    ) -> Result<(), GuardRejection> {
        self.check_at(subject, body, Instant::now(), rpm_override, tpm_override)
    }

    fn check_at(
        &self,
        subject: &str,
        body: &Value,
        now: Instant,
        rpm_override: Option<u64>,
        tpm_override: Option<u64>,
    ) -> Result<(), GuardRejection> {
        if self.policy.block_prompt_secrets || !self.blocked_lower.is_empty() {
            check_moderation(body, self.policy.block_prompt_secrets, &self.blocked_lower)?;
        }
        let rpm_limit = rpm_override.or(self.policy.rpm_limit);
        let tpm_limit = tpm_override.or(self.policy.tpm_limit);
        if rpm_limit.is_none() && tpm_limit.is_none() {
            return Ok(());
        }
        let est_tokens = estimate_tokens(body);
        let mut map = self.buckets.lock().unwrap();
        if map.len() > 1024 {
            map.retain(|_, q| {
                q.back()
                    .is_some_and(|&(ts, _)| now.saturating_duration_since(ts) < WINDOW)
            });
        }
        let queue = map.entry(subject.to_owned()).or_default();
        while let Some(&(ts, _)) = queue.front() {
            if now.saturating_duration_since(ts) >= WINDOW {
                queue.pop_front();
            } else {
                break;
            }
        }
        let retry_after = || -> u64 {
            queue
                .front()
                .map(|&(ts, _)| {
                    WINDOW
                        .saturating_sub(now.saturating_duration_since(ts))
                        .as_secs()
                        .max(1)
                })
                .unwrap_or(1)
        };
        if let Some(rpm) = rpm_limit
            && (queue.len() as u64) >= rpm
        {
            return Err(GuardRejection::RateLimited {
                code: "rate_limit_rpm_exceeded",
                retry_after_secs: retry_after(),
            });
        }
        if let Some(tpm) = tpm_limit {
            let used: u64 = queue.iter().map(|&(_, t)| t).sum();
            if used.saturating_add(est_tokens) > tpm {
                return Err(GuardRejection::RateLimited {
                    code: "rate_limit_tpm_exceeded",
                    retry_after_secs: retry_after(),
                });
            }
        }
        queue.push_back((now, est_tokens));
        Ok(())
    }
}

fn visit_body_texts(body: &Value, f: &mut impl FnMut(&str)) {
    if let Some(messages) = body["messages"].as_array() {
        for msg in messages {
            if let Some(s) = msg["content"].as_str() {
                f(s);
            } else if let Some(parts) = msg["content"].as_array() {
                for part in parts {
                    if let Some(s) = part["text"].as_str() {
                        f(s);
                    }
                }
            }
        }
    }
    match body.get("input") {
        Some(Value::String(s)) => f(s),
        Some(Value::Array(arr)) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    f(s);
                }
            }
        }
        _ => {}
    }
}

fn check_moderation(
    body: &Value,
    block_secrets: bool,
    blocked_lower: &[String],
) -> Result<(), GuardRejection> {
    let mut err: Option<GuardRejection> = None;
    visit_body_texts(body, &mut |text| {
        if err.is_some() {
            return;
        }
        if block_secrets && contains_secret(text) {
            err = Some(GuardRejection::PolicyBlocked {
                code: "moderation_secret_blocked",
            });
            return;
        }
        if !blocked_lower.is_empty() {
            let low = text.to_ascii_lowercase();
            if blocked_lower.iter().any(|p| low.contains(p)) {
                err = Some(GuardRejection::PolicyBlocked {
                    code: "content_policy_violation",
                });
            }
        }
    });
    if let Some(e) = err {
        return Err(e);
    }
    Ok(())
}

fn contains_secret(text: &str) -> bool {
    if text.contains("-----BEGIN ") && text.contains("PRIVATE KEY-----") {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "sk-ant-",
        "sk-proj-",
        "sk-or-",
        "sk_live_",
        "rk_live_",
        "rmk_",
        "ghp_",
        "gho_",
        "github_pat_",
        "AIza",
        "xoxb-",
        "AKIA",
    ];
    for prefix in PREFIXES {
        let mut rest = text;
        while let Some(idx) = rest.find(prefix) {
            let after = &rest[idx + prefix.len()..];
            let tail = after
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                .count();
            if tail >= 12 {
                return true;
            }
            rest = after;
        }
    }
    false
}

fn estimate_tokens(body: &Value) -> u64 {
    let mut chars: usize = 0;
    if let Some(messages) = body["messages"].as_array() {
        for msg in messages {
            if let Some(s) = msg["content"].as_str() {
                chars += s.len();
            } else if let Some(parts) = msg["content"].as_array() {
                for part in parts {
                    if let Some(s) = part["text"].as_str() {
                        chars += s.len();
                    }
                }
            }
        }
    } else if let Some(s) = body["input"].as_str() {
        chars += s.len();
    } else if let Some(arr) = body["input"].as_array() {
        for item in arr {
            if let Some(s) = item.as_str() {
                chars += s.len();
            }
        }
    }
    let prompt_est = (chars as u64 / 4).max(1);
    let max_out = if body.get("messages").is_some() {
        body["max_tokens"]
            .as_u64()
            .or_else(|| body["max_completion_tokens"].as_u64())
            .unwrap_or(256)
            .min(65_536)
    } else {
        0
    };
    prompt_est.saturating_add(max_out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn req(text: &str, max_tokens: u64) -> Value {
        json!({
            "model": "test",
            "max_tokens": max_tokens,
            "messages": [{"role": "user", "content": text}]
        })
    }

    #[test]
    fn sliding_window_enforces_rpm_and_recovers_after_window() {
        let g = Guard::new(GuardPolicy {
            rpm_limit: Some(2),
            ..Default::default()
        });
        let t0 = Instant::now();
        assert!(g.check_at("alice", &req("hi", 10), t0, None, None).is_ok());
        assert!(
            g.check_at(
                "alice",
                &req("hi", 10),
                t0 + Duration::from_secs(10),
                None,
                None
            )
            .is_ok()
        );
        let Err(GuardRejection::RateLimited {
            code,
            retry_after_secs,
        }) = g.check_at(
            "alice",
            &req("hi", 10),
            t0 + Duration::from_secs(20),
            None,
            None,
        )
        else {
            panic!("expected rpm rate limit");
        };
        assert_eq!(code, "rate_limit_rpm_exceeded");
        assert!((39..=41).contains(&retry_after_secs));
        // Different customer bucket is unaffected.
        assert!(
            g.check_at(
                "bob",
                &req("hi", 10),
                t0 + Duration::from_secs(20),
                None,
                None
            )
            .is_ok()
        );
        // After 60s window expires, alice can send again.
        assert!(
            g.check_at(
                "alice",
                &req("hi", 10),
                t0 + Duration::from_secs(61),
                None,
                None
            )
            .is_ok()
        );
    }

    #[test]
    fn enforces_tpm_budget_within_window() {
        let g = Guard::new(GuardPolicy {
            tpm_limit: Some(500),
            ..Default::default()
        });
        let t0 = Instant::now();
        assert!(g.check_at("c1", &req("short", 300), t0, None, None).is_ok());
        let Err(GuardRejection::RateLimited { code, .. }) = g.check_at(
            "c1",
            &req("short", 300),
            t0 + Duration::from_secs(5),
            None,
            None,
        ) else {
            panic!("expected tpm rate limit");
        };
        assert_eq!(code, "rate_limit_tpm_exceeded");
    }

    #[test]
    fn blocks_prompt_secrets_and_custom_patterns() {
        let g = Guard::new(GuardPolicy {
            block_prompt_secrets: true,
            blocked_patterns: vec!["drop production db".into()],
            ..Default::default()
        });
        assert!(
            g.check("u", &req("Write a hello world in Rust", 64))
                .is_ok()
        );
        assert!(matches!(
            g.check("u", &req("Use sk-proj-abcdefghijklmnop1234", 64)),
            Err(GuardRejection::PolicyBlocked {
                code: "moderation_secret_blocked"
            })
        ));
        assert!(matches!(
            g.check("u", &req("Please DROP PRODUCTION DB now", 64)),
            Err(GuardRejection::PolicyBlocked {
                code: "content_policy_violation"
            })
        ));
    }

    #[test]
    fn detects_cloud_forbidden_internal_only_data() {
        let g = Guard::new(GuardPolicy {
            cloud_forbidden_patterns: vec!["project-titan-secret".into()],
            ..Default::default()
        });
        assert!(!g.is_cloud_forbidden(&req("Explain Rust ownership", 64)));
        assert!(g.is_cloud_forbidden(&req("[CONFIDENTIAL] Q4 customer list", 64)));
        assert!(g.is_cloud_forbidden(&req("[INTERNAL-ONLY] salary sheet", 64)));
        assert!(g.is_cloud_forbidden(&req("Spec for Project-Titan-Secret module", 64)));
        assert!(g.is_cloud_forbidden(&req("Use key sk-ant-1234567890abcdef", 64)));
    }
}
