use anyhow::{Result, ensure};
use reqwest::Url;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    #[serde(default)]
    pub port: u16,
    pub token_file: PathBuf,
    #[serde(skip)]
    pub token: String,
    pub metrics_token_file: Option<PathBuf>,
    #[serde(skip)]
    pub metrics_token: Option<String>,
    #[serde(default)]
    pub customer_key_files: BTreeMap<String, PathBuf>,
    #[serde(skip)]
    pub customer_tokens: BTreeMap<String, String>,
    pub state_file: Option<PathBuf>,
    #[serde(default)]
    pub mock_prepaid: bool,
    #[serde(default)]
    pub rules: crate::rules::Rules,
    pub models: Vec<Model>,
    #[serde(default)]
    pub aliases: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub local_only: bool,
    #[serde(default, deserialize_with = "region_list")]
    pub allowed_regions: Option<Vec<String>>,
    #[serde(default)]
    pub rpm_limit: Option<u64>,
    #[serde(default)]
    pub tpm_limit: Option<u64>,
    #[serde(default)]
    pub block_prompt_secrets: bool,
    #[serde(default)]
    pub blocked_patterns: Vec<String>,
    #[serde(default)]
    pub cloud_forbidden_patterns: Vec<String>,
    #[serde(default)]
    pub bind_address: Option<String>,
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    pub billing_webhook_secret_file: Option<PathBuf>,
    #[serde(skip)]
    pub billing_webhook_secret: Option<String>,
    pub allocations: Option<BTreeMap<String, usize>>,
    pub llama_server: Option<PathBuf>,
    #[serde(skip)]
    pub config_path: Option<PathBuf>,
}

#[derive(Clone, Copy, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DataScope {
    Local,
    External,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub id: String,
    pub provider: Option<String>,
    pub region: Option<String>,
    pub upstream_model: Option<String>,
    pub runtime: Option<String>,
    pub data_scope: Option<DataScope>,
    pub context_window: Option<u64>,
    pub tools: Option<bool>,
    pub streaming: Option<bool>,
    pub warm_only: Option<bool>,
    pub input_micro_usd: Option<f64>,
    pub output_micro_usd: Option<f64>,
    #[serde(default)]
    pub base_url: String,
    pub key_file: Option<PathBuf>,
    #[serde(skip)]
    pub key: String,
    #[serde(default = "one")]
    pub parallel: usize,
    #[serde(default = "queue")]
    pub queue: usize,
    #[serde(default = "wait")]
    pub queue_ms: u64,
    #[serde(default = "timeout")]
    pub timeout_ms: u64,
    pub allocation: Option<String>,
    pub gguf: Option<PathBuf>,
    pub port: Option<u16>,
    pub threads: Option<usize>,
    pub context: Option<usize>,
}

fn one() -> usize {
    1
}
fn queue() -> usize {
    8
}
fn wait() -> u64 {
    15000
}
fn timeout() -> u64 {
    120000
}

pub fn valid_id(id: &str) -> bool {
    (1..=100).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.:/-".contains(&c))
}

// An omitted policy is unrestricted. Reject an explicit null instead of disabling it.
fn region_list<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<String>>, D::Error> {
    Vec::<String>::deserialize(d).map(Some)
}

pub fn valid_region(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|c| c.is_ascii_alphanumeric()))
}

fn secret(path: &Path) -> Result<String> {
    ensure!(path.is_absolute() && path.is_file(), "key file");
    let key = fs::read_to_string(path)?.trim().to_owned();
    ensure!(
        !key.is_empty() && key.bytes().all(|c| c.is_ascii_graphic()),
        "key"
    );
    Ok(key)
}

impl Model {
    pub fn provider_id(&self) -> &str {
        self.provider.as_deref().unwrap_or(&self.id)
    }

    pub fn local(&self) -> bool {
        self.data_scope == Some(DataScope::Local) || self.gguf.is_some()
    }

    pub fn wire(&self) -> &str {
        self.upstream_model.as_deref().unwrap_or(&self.id)
    }
    pub fn engine(&self) -> &str {
        if self.gguf.is_some() {
            "llama.cpp"
        } else {
            self.runtime.as_deref().unwrap_or("openai")
        }
    }
    pub fn is_anthropic_api(&self) -> bool {
        self.runtime
            .as_deref()
            .is_some_and(|r| r.eq_ignore_ascii_case("anthropic"))
            || self.base_url.contains("api.anthropic.com")
    }
    pub fn worker(&self) -> bool {
        matches!(self.engine(), "vllm" | "ollama")
    }
    pub fn supports_tools(&self) -> bool {
        self.tools.unwrap_or(!self.worker())
    }
}

impl Config {
    pub fn read(path: &Path, serving: bool) -> Result<Self> {
        let mut config: Self = serde_json::from_slice(&fs::read(path)?)?;
        config.config_path = Some(path.to_path_buf());
        config.token = secret(&config.token_file)?;
        config.metrics_token = config
            .metrics_token_file
            .as_deref()
            .map(secret)
            .transpose()?;
        config.billing_webhook_secret = config
            .billing_webhook_secret_file
            .as_deref()
            .map(secret)
            .transpose()?;
        for (id, path) in &config.customer_key_files {
            config.customer_tokens.insert(id.clone(), secret(path)?);
        }
        ensure!(
            config.customer_tokens.is_empty() || config.state_file.is_some(),
            "customer state file"
        );
        for model in &mut config.models {
            if let Some(path) = &model.key_file {
                model.key = secret(path)?;
            }
        }
        config.validate(serving)?;
        Ok(config)
    }

    pub fn validate(&mut self, serving: bool) -> Result<()> {
        ensure!(
            self.token.len() >= 24 && self.token.bytes().all(|c| c.is_ascii_graphic()),
            "token"
        );
        ensure!(!serving || !self.models.is_empty(), "models");
        ensure!(
            !self.mock_prepaid || (!serving && !self.customer_tokens.is_empty()),
            "prepaid mock customers"
        );
        ensure!(
            !serving
                || (self.customer_tokens.is_empty()
                    && self.rules.is_empty()
                    && self.state_file.is_none()),
            "router settings"
        );
        ensure!(
            self.state_file.as_ref().is_none_or(|p| p.is_absolute()),
            "state file"
        );
        let mut keys = HashSet::from([self.token.as_str()]);
        if let Some(key) = &self.metrics_token {
            ensure!(
                key.len() >= 24
                    && key.bytes().all(|b| b.is_ascii_graphic())
                    && keys.insert(key)
                    && self.models.iter().all(|model| &model.key != key),
                "metrics credentials"
            );
        }
        for (id, key) in &self.customer_tokens {
            ensure!(
                valid_id(id)
                    && key.len() >= 24
                    && key.bytes().all(|b| b.is_ascii_graphic())
                    && keys.insert(key),
                "customer credentials"
            );
        }
        if let Some(regions) = &mut self.allowed_regions {
            ensure!(!regions.is_empty(), "empty region policy");
            for region in regions {
                ensure!(valid_region(region), "invalid allowed region");
                region.make_ascii_lowercase();
            }
        }
        if let Some(bind) = &self.bind_address {
            let ip: std::net::IpAddr = bind
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid bindAddress"))?;
            ensure!(
                ip.is_loopback() || !self.allowed_hosts.is_empty(),
                "non-loopback bindAddress requires allowedHosts"
            );
        }
        for host in &mut self.allowed_hosts {
            let trimmed = host.trim().to_ascii_lowercase();
            ensure!(
                !trimmed.is_empty()
                    && trimmed
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')),
                "invalid allowedHosts entry"
            );
            *host = trimmed;
        }
        if let Some(secret_val) = &self.billing_webhook_secret {
            ensure!(
                secret_val.len() >= 24 && secret_val.bytes().all(|b| b.is_ascii_graphic()),
                "billingWebhookSecret"
            );
        }
        ensure!(
            serving || (self.llama_server.is_none() && self.allocations.is_none()),
            "serving only"
        );
        if let Some(groups) = &self.allocations {
            for (id, limit) in groups {
                ensure!(valid_id(id) && (1..=256).contains(limit), "allocation");
            }
        }
        let mut ids = HashSet::new();
        let mut ports = HashSet::from([self.port]);
        for m in &mut self.models {
            if let Some(region) = &mut m.region {
                ensure!(valid_region(region), "invalid model region");
                region.make_ascii_lowercase();
            }
            ensure!(
                valid_id(&m.id)
                    && ids.insert(m.id.clone())
                    && valid_id(m.wire())
                    && m.provider.as_deref().is_none_or(valid_id),
                "model"
            );
            ensure!(
                (1..=256).contains(&m.parallel)
                    && m.queue <= 1024
                    && (1..=300000).contains(&m.queue_ms)
                    && (1..=1800000).contains(&m.timeout_ms),
                "limits"
            );
            ensure!(
                [m.input_micro_usd, m.output_micro_usd]
                    .into_iter()
                    .flatten()
                    .all(|p| p.is_finite() && p >= 0.),
                "price"
            );
            ensure!(
                matches!(
                    m.runtime.as_deref(),
                    None | Some("vllm" | "ollama" | "openai" | "anthropic" | "manta-serve")
                ) && (!m.warm_only.unwrap_or(false) || m.engine() == "ollama"),
                "runtime"
            );
            if let Some(window) = m.context_window {
                ensure!(m.engine() == "vllm" && window > 0, "vLLM context window");
            }
            if let Some(id) = &m.allocation {
                ensure!(
                    self.allocations
                        .as_ref()
                        .is_some_and(|groups| groups.contains_key(id)),
                    "allocation"
                );
            }
            if let Some(file) = &m.gguf {
                let port = m.port.unwrap_or(0);
                ensure!(
                    serving
                        && m.data_scope != Some(DataScope::External)
                        && m.runtime.is_none()
                        && m.upstream_model.is_none()
                        && m.base_url.is_empty()
                        && port > 0
                        && ports.insert(port)
                        && !m.key.is_empty()
                        && m.key != self.token
                        && m.key_file.is_some()
                        && (1..=256).contains(&m.threads.unwrap_or(2))
                        && (128..=1048576).contains(&m.context.unwrap_or(4096))
                        && file.is_absolute()
                        && file.is_file()
                        && self
                            .llama_server
                            .as_ref()
                            .is_some_and(|p| p.is_absolute() && p.is_file()),
                    "local engine"
                );
                m.base_url = format!("http://127.0.0.1:{port}/v1");
                continue;
            }
            let url = Url::parse(&m.base_url)?;
            if self.mock_prepaid {
                ensure!(
                    url.host_str() == Some("127.0.0.1")
                        && !matches!(url.port_or_known_default(), Some(8341 | 18098)),
                    "mock billing requires a loopback provider"
                );
            }
            let local = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
            ensure!(
                (url.scheme() == "https" || (local && url.scheme() == "http"))
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && (!local || url.port_or_known_default() != Some(self.port)),
                "endpoint"
            );
            m.base_url = url.as_str().trim_end_matches('/').to_owned();
            ensure!(!m.worker() || m.base_url.ends_with("/v1"), "worker URL");
        }
        for (alias, targets) in &self.aliases {
            let mut seen = HashSet::new();
            ensure!(
                valid_id(alias)
                    && !ids.contains(alias)
                    && !targets.is_empty()
                    && targets.iter().all(|id| ids.contains(id) && seen.insert(id)),
                "alias"
            );
        }
        Ok(())
    }
}
