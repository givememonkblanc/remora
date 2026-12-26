//! Multi-tenant Organization rollup & API key management panel for the Remora operator console.

use crate::App;
use serde::Deserialize;
use std::fmt::Write;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CreateForm {
    pub org: String,
    pub customer: String,
    pub label: String,
    #[serde(default)]
    pub rpm_limit: String,
    #[serde(default)]
    pub tpm_limit: String,
}

#[derive(Deserialize)]
pub(super) struct RevokeForm {
    pub id: String,
}

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn parse_opt_u64(raw: &str) -> Result<Option<u64>, &'static str> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(None);
    }
    t.parse::<u64>()
        .ok()
        .filter(|v| *v > 0)
        .map(Some)
        .ok_or("invalid_rate_limit")
}

pub(super) fn create_key(app: &App, form: CreateForm) -> Result<String, &'static str> {
    let rpm = parse_opt_u64(&form.rpm_limit)?;
    let tpm = parse_opt_u64(&form.tpm_limit)?;
    let created = app
        .store
        .create_api_key(&form.org, &form.customer, &form.label, rpm, tpm)
        .map_err(|(_, code)| code)?;
    Ok(created["key"].as_str().unwrap_or("").to_string())
}

pub(super) fn revoke_key(app: &App, form: RevokeForm) -> Result<(), &'static str> {
    app.store
        .revoke_api_key(form.id.trim())
        .map(|_| ())
        .map_err(|(_, code)| code)
}

pub(super) fn render(app: &App, newly_issued: Option<&str>, err: Option<&str>, en: bool) -> String {
    let mut html = String::new();

    if let Some(secret) = newly_issued.filter(|s| !s.is_empty()) {
        let heading = if en {
            "New API Key Issued (shown once)"
        } else {
            "새 API 키가 발급되었습니다 (1회만 표시)"
        };
        let copy_lbl = if en { "Copy" } else { "복사" };
        let done_lbl = if en { "Copied" } else { "복사됨" };
        let safe = esc(secret);
        write!(
            html,
            r#"<section class="card"><h2>{heading}</h2><p><code>{safe}</code> <button type="button" class="copy-btn" data-copy="{safe}" data-done="{done_lbl}">{copy_lbl}</button></p></section>"#
        )
        .unwrap();
    }
    if let Some(code) = err {
        let safe = esc(code);
        let msg = if en {
            format!("Action failed: {safe}")
        } else {
            format!("요청을 처리하지 못했습니다: {safe}")
        };
        write!(html, r#"<p class="warn">{msg}</p>"#).unwrap();
    }

    // 1. Issue new org API key form
    let issue_title = if en {
        "Issue Scoped Org API Key"
    } else {
        "조직 API 키 발급"
    };
    let submit_lbl = if en { "Create Key" } else { "키 발급" };
    let mut customer_opts = String::new();
    for cust in app.customers.keys() {
        let c = esc(cust);
        write!(customer_opts, r#"<option value="{c}">{c}</option>"#).unwrap();
    }
    write!(
        html,
        r#"<section class="card settings"><h2>{issue_title}</h2>
        <form method="post" action="/console/keys/create">
          <label>Org <input name="org" placeholder="acme" required maxlength="64"></label>
          <label>Customer <select name="customer">{customer_opts}</select></label>
          <label>Label <input name="label" placeholder="prod-backend" required maxlength="120"></label>
          <label>RPM Limit <input name="rpmLimit" type="number" min="1" placeholder="optional"></label>
          <label>TPM Limit <input name="tpmLimit" type="number" min="1" placeholder="optional"></label>
          <button type="submit">{submit_lbl}</button>
        </form></section>"#
    )
    .unwrap();

    // 2. Organization rollup table
    let org_title = if en {
        "Organizations"
    } else {
        "조직별 사용 현황"
    };
    write!(
        html,
        r#"<section class="card"><h2>{org_title}</h2><table><thead><tr><th>Org</th><th>Active Keys</th><th>Total Keys</th><th>Requests</th><th>Revenue (nUSD)</th></tr></thead><tbody>"#
    )
    .unwrap();
    if let Ok(summary) = app.store.org_summary()
        && let Some(orgs) = summary["orgs"].as_array()
    {
        if orgs.is_empty() {
            write!(html, r#"<tr><td colspan="5">—</td></tr>"#).unwrap();
        } else {
            for row in orgs {
                let org = esc(row["org"].as_str().unwrap_or(""));
                let active = row["activeKeys"].as_u64().unwrap_or(0);
                let total = row["totalKeys"].as_u64().unwrap_or(0);
                let reqs = row["requests"].as_u64().unwrap_or(0);
                let rev = row["revenueNanoUsd"].as_i64().unwrap_or(0);
                write!(
                    html,
                    "<tr><td><code>{org}</code></td><td>{active}</td><td>{total}</td><td>{reqs}</td><td>{rev}</td></tr>"
                )
                .unwrap();
            }
        }
    }
    html.push_str("</tbody></table></section>");

    // 3. Issued keys table with one-click revoke
    let keys_title = if en { "API Keys" } else { "발급된 API 키" };
    let revoke_lbl = if en { "Revoke" } else { "폐기" };
    write!(
        html,
        r#"<section class="card"><h2>{keys_title}</h2><table><thead><tr><th>ID</th><th>Org</th><th>Customer</th><th>Label</th><th>Limits</th><th>Status</th><th>Action</th></tr></thead><tbody>"#
    )
    .unwrap();
    if let Ok(list) = app.store.list_api_keys()
        && let Some(keys) = list["keys"].as_array()
    {
        if keys.is_empty() {
            write!(html, r#"<tr><td colspan="7">—</td></tr>"#).unwrap();
        } else {
            for row in keys {
                let id = esc(row["id"].as_str().unwrap_or(""));
                let org = esc(row["org"].as_str().unwrap_or(""));
                let cust = esc(row["customer"].as_str().unwrap_or(""));
                let label = esc(row["label"].as_str().unwrap_or(""));
                let rpm = row["rpmLimit"]
                    .as_u64()
                    .map(|v| format!("{v} rpm"))
                    .unwrap_or_else(|| "—".into());
                let tpm = row["tpmLimit"]
                    .as_u64()
                    .map(|v| format!("{v} tpm"))
                    .unwrap_or_else(|| "—".into());
                let revoked = !row["revokedAt"].is_null() || row["active"].as_bool() == Some(false);
                let status = if revoked {
                    if en { "Revoked" } else { "폐기됨" }
                } else if en {
                    "Active"
                } else {
                    "활성"
                };
                let action = if revoked {
                    "—".to_string()
                } else {
                    format!(
                        r#"<form method="post" action="/console/keys/revoke"><input type="hidden" name="id" value="{id}"><button type="submit">{revoke_lbl}</button></form>"#
                    )
                };
                write!(
                    html,
                    "<tr><td><code>{id}</code></td><td>{org}</td><td>{cust}</td><td>{label}</td><td>{rpm} / {tpm}</td><td>{status}</td><td>{action}</td></tr>"
                )
                .unwrap();
            }
        }
    }
    html.push_str("</tbody></table></section>");

    // 4. Recent async batch jobs
    let batch_title = if en {
        "Recent Batch Jobs"
    } else {
        "최근 배치 작업"
    };
    write!(
        html,
        r#"<section class="card"><h2>{batch_title}</h2><table><thead><tr><th>ID</th><th>Customer</th><th>Model</th><th>Status</th><th>Progress</th></tr></thead><tbody>"#
    )
    .unwrap();
    if let Ok(list) = app.store.list_recent_batches(20)
        && let Some(batches) = list["batches"].as_array()
    {
        if batches.is_empty() {
            write!(html, r#"<tr><td colspan="5">—</td></tr>"#).unwrap();
        } else {
            for row in batches {
                let id = esc(row["id"].as_str().unwrap_or(""));
                let cust = esc(row["customer"].as_str().unwrap_or(""));
                let model = esc(row["model"].as_str().unwrap_or(""));
                let status = esc(row["status"].as_str().unwrap_or(""));
                let completed = row["completed"].as_i64().unwrap_or(0);
                let total = row["total"].as_i64().unwrap_or(0);
                let failed = row["failed"].as_i64().unwrap_or(0);
                write!(
                    html,
                    "<tr><td><code>{id}</code></td><td>{cust}</td><td><code>{model}</code></td><td>{status}</td><td>{completed}/{total} (err {failed})</td></tr>"
                )
                .unwrap();
            }
        }
    }
    html.push_str("</tbody></table></section>");

    // 5. Operator audit log
    let audit_title = if en {
        "Operator Audit Log"
    } else {
        "운영 감사 로그"
    };
    write!(
        html,
        r#"<section class="card"><h2>{audit_title}</h2><table><thead><tr><th>Actor</th><th>Action</th><th>Target</th><th>Detail</th></tr></thead><tbody>"#
    )
    .unwrap();
    if let Ok(log) = app.store.list_audit_log(25)
        && let Some(entries) = log["entries"].as_array()
    {
        if entries.is_empty() {
            write!(html, r#"<tr><td colspan="4">—</td></tr>"#).unwrap();
        } else {
            for row in entries {
                let actor = esc(row["actor"].as_str().unwrap_or(""));
                let action = esc(row["action"].as_str().unwrap_or(""));
                let target = esc(row["target"].as_str().unwrap_or(""));
                let detail = esc(row["detail"].as_str().unwrap_or(""));
                write!(
                    html,
                    "<tr><td>{actor}</td><td><code>{action}</code></td><td><code>{target}</code></td><td>{detail}</td></tr>"
                )
                .unwrap();
            }
        }
    }
    html.push_str("</tbody></table></section>");
    html
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_escaping_and_rate_limit_parsing() {
        assert_eq!(
            esc(r#"<script>"a&b"</script>"#),
            "&lt;script&gt;&quot;a&amp;b&quot;&lt;/script&gt;"
        );
        assert_eq!(parse_opt_u64(""), Ok(None));
        assert_eq!(parse_opt_u64(" 60 "), Ok(Some(60)));
        assert!(parse_opt_u64("0").is_err());
        assert!(parse_opt_u64("-5").is_err());
    }
}
