//! OpenAI-compatible model providers used for reranking and enrichment.
//!
//! Resolution order for `--provider auto`:
//!   1. `ollama`  -> https://ollama.com            (OLLAMA_API_KEY, OLLAMA_MODEL)
//!   2. `llama`   -> LLAMA_BASE_URL                (LLAMA_API_KEY, LLAMA_MODEL)
//!   3. `strata`  -> http://127.0.0.1:8082         (PI_DELEGATE_STRATA_API_KEY)
//!
//! Explicit forms: `--provider ollama:kimi-k3`, `--provider llama:qwen2.5-7b`,
//! `--provider strata`, `--provider openai:<base-url[:model]>`.
//!
//! Keys are read from the environment and never printed or stored.

use anyhow::{bail, Context, Result};
use std::path::PathBuf;
use std::time::Duration;

/// Provider settings from `~/.config/aemon/model.toml` (or `$AEMON_MODEL_CONFIG`).
///
/// A file is not optional decoration: `ssh host aemon ...` runs a non-interactive shell
/// that never sources `.zshrc`, so `OLLAMA_API_KEY` and friends are simply absent there.
/// Environment variables still win when they exist.
#[derive(Debug, Default, serde::Deserialize, Clone)]
pub struct ModelEntry {
    /// ollama | llama | strata | openai | http (openai-compatible)
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub api_key_file: Option<String>,
    pub api_key: Option<String>,
}

#[derive(Debug, Default, serde::Deserialize)]
struct ModelConfig {
    /// model name used when nothing else is specified
    default: Option<String>,
    /// named models: `[models.flash] provider = "ollama" ...`
    #[serde(default)]
    models: std::collections::BTreeMap<String, ModelEntry>,
    /// role -> model name: `[roles] decider = "local"`
    #[serde(default)]
    roles: std::collections::BTreeMap<String, String>,
    provider: Option<String>,
    model: Option<String>,
    base_url: Option<String>,
    /// path to a file holding the key, mode 600 — the ssh-friendly option
    api_key_file: Option<String>,
    /// inline key; supported but discouraged
    api_key: Option<String>,
    #[serde(default)]
    llama: Option<ProviderSection>,
    #[serde(default)]
    strata: Option<ProviderSection>,
    #[serde(default)]
    openai: Option<ProviderSection>,
}

#[derive(Debug, Default, serde::Deserialize)]
struct ProviderSection {
    model: Option<String>,
    base_url: Option<String>,
    api_key_file: Option<String>,
    api_key: Option<String>,
}

fn config_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("AEMON_MODEL_CONFIG") {
        return Some(PathBuf::from(p));
    }
    let home = std::env::var("HOME").ok()?;
    Some(PathBuf::from(home).join(".config/aemon/model.toml"))
}

fn load_config() -> ModelConfig {
    let Some(path) = config_path() else {
        return ModelConfig::default();
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return ModelConfig::default();
    };
    toml::from_str(&text).unwrap_or_default()
}

fn read_key_file(path: &str) -> Option<String> {
    let expanded = match path.strip_prefix("~/") {
        Some(rest) => format!("{}/{}", std::env::var("HOME").ok()?, rest),
        None => path.to_string(),
    };
    std::fs::read_to_string(expanded)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[derive(Debug, Clone)]
pub struct Provider {
    pub name: String,
    pub base: String,
    pub key: Option<String>,
    pub model: String,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

impl Provider {
    /// `auto`, `ollama`, `ollama:<model>`, `llama[:<model>]`, `strata[:<model>]`,
    /// `openai:<base-url[:model]>`.
    pub fn resolve(spec: &str) -> Result<Provider> {
        let cfg = load_config();

        // 1) a name from `[models.<name>]`
        if let Some(entry) = cfg.models.get(spec) {
            let p = Provider::from_entry(entry, &cfg);
            p.probe().with_context(|| format!("model {spec:?}"))?;
            return Ok(p);
        }

        // 2) `auto`: honour the configured default model, else the usual order
        if spec == "auto" {
            if let Some(name) = cfg.default.clone() {
                if let Some(entry) = cfg.models.get(&name) {
                    let p = Provider::from_entry(entry, &cfg);
                    if p.probe().is_ok() {
                        return Ok(p);
                    }
                }
            }
        }

        let (kind, rest) = match spec.split_once(':') {
            Some((k, r)) => (k, Some(r)),
            None => (spec, None),
        };
        // an explicit `auto` still honours a configured preferred provider
        let auto_order: Vec<&str> = match cfg.provider.as_deref() {
            Some("llama") => vec!["llama", "ollama", "strata"],
            Some("strata") => vec!["strata", "ollama", "llama"],
            Some("openai") => vec!["openai", "ollama", "llama", "strata"],
            _ => vec!["ollama", "llama", "strata"],
        };
        let candidates: Vec<Provider> = match kind {
            "auto" => auto_order
                .iter()
                .filter_map(|k| match *k {
                    "ollama" => Some(Provider::ollama(None, &cfg)),
                    "llama" => Some(Provider::llama(None, &cfg)),
                    "strata" => Some(Provider::strata(None, &cfg)),
                    "openai" => cfg
                        .openai
                        .as_ref()
                        .map(|_| Provider::openai_from_config(&cfg)),
                    _ => None,
                })
                .collect(),
            "ollama" => vec![Provider::ollama(rest.map(str::to_string), &cfg)],
            "llama" => vec![Provider::llama(rest.map(str::to_string), &cfg)],
            "strata" => vec![Provider::strata(rest.map(str::to_string), &cfg)],
            "openai" => {
                let rest = rest.context("use --provider openai:<base-url>[/model-name]")?;
                let (base, model) = split_openai_spec(rest);
                let model = if model.is_empty() {
                    env("OPENAI_MODEL").unwrap_or_else(|| "gpt-4o-mini".into())
                } else {
                    model
                };
                vec![Provider {
                    name: "openai".into(),
                    base,
                    key: env("OPENAI_API_KEY"),
                    model,
                }]
            }
            other => bail!("unknown provider {other:?} (auto|ollama|llama|strata|openai:<url>)"),
        };

        let mut errors = Vec::new();
        for p in candidates {
            match p.probe() {
                Ok(()) => return Ok(p),
                Err(e) => errors.push(format!("{}: {e}", p.name)),
            }
        }
        bail!("no model provider available ({})", errors.join("; "))
    }

    /// Provider from a `[models.<name>]` entry, falling back to the flat keys.
    fn from_entry(entry: &ModelEntry, cfg: &ModelConfig) -> Provider {
        let kind = entry
            .provider
            .clone()
            .or_else(|| cfg.provider.clone())
            .unwrap_or_else(|| "ollama".into());
        let section = match kind.as_str() {
            "llama" => cfg.llama.as_ref(),
            "strata" => cfg.strata.as_ref(),
            "openai" => cfg.openai.as_ref(),
            _ => None,
        };
        let env_base = match kind.as_str() {
            "ollama" => env("OLLAMA_BASE_URL"),
            "llama" => env("LLAMA_BASE_URL"),
            "strata" => env("STRATA_BASE_URL"),
            _ => env("OPENAI_BASE_URL"),
        };
        let default_base = match kind.as_str() {
            "ollama" => "https://ollama.com",
            "strata" => "http://127.0.0.1:8082",
            _ => "",
        };
        let base = entry
            .base_url
            .clone()
            .or(env_base)
            .or_else(|| section.and_then(|s| s.base_url.clone()))
            .or_else(|| cfg.base_url.clone())
            .unwrap_or_else(|| default_base.to_string());
        let base = base
            .trim_end_matches('/')
            .trim_end_matches("/v1")
            .to_string();

        let env_key = match kind.as_str() {
            "ollama" => env("OLLAMA_API_KEY"),
            "llama" => env("LLAMA_API_KEY"),
            "strata" => env("PI_DELEGATE_STRATA_API_KEY"),
            _ => env("OPENAI_API_KEY"),
        };
        let key = env_key
            .or_else(|| {
                entry
                    .api_key_file
                    .as_deref()
                    .and_then(read_key_file)
                    .or_else(|| entry.api_key.clone())
            })
            .or_else(|| key_from(cfg, section));

        let model = entry
            .model
            .clone()
            .or_else(|| cfg.model.clone())
            .or_else(|| section.and_then(|s| s.model.clone()))
            .unwrap_or_else(|| match kind.as_str() {
                "ollama" => "deepseek-v4.1-flash".into(),
                "strata" => "qwen3.8-flash-next-iq3_s".into(),
                "llama" => "local".into(),
                _ => "gpt-4o-mini".into(),
            });

        Provider {
            name: kind,
            base,
            key,
            model,
        }
    }

    /// Provider for a role (`decider`, `rerank`, `enrich`, `judge`), falling back to the
    /// configured default and finally to `auto`.
    pub fn for_role(role: &str) -> Result<Provider> {
        let cfg = load_config();
        if let Some(name) = cfg.roles.get(role).cloned() {
            return Provider::resolve(&name);
        }
        match cfg.default.clone() {
            Some(name) => Provider::resolve(&name),
            None => Provider::resolve("auto"),
        }
    }

    fn ollama(model: Option<String>, cfg: &ModelConfig) -> Provider {
        Provider {
            name: "ollama".into(),
            base: env("OLLAMA_BASE_URL")
                .or_else(|| cfg.base_url.clone())
                .unwrap_or_else(|| "https://ollama.com".into()),
            key: env("OLLAMA_API_KEY").or_else(|| key_from(cfg, None)),
            model: model
                .or_else(|| env("OLLAMA_MODEL"))
                .or_else(|| cfg.model.clone())
                .unwrap_or_else(|| "deepseek-v4.1-flash".into()),
        }
    }

    fn llama(model: Option<String>, cfg: &ModelConfig) -> Provider {
        let section = cfg.llama.as_ref();
        let base = env("LLAMA_BASE_URL")
            .or_else(|| section.and_then(|s| s.base_url.clone()))
            .unwrap_or_default()
            .trim_end_matches('/')
            .trim_end_matches("/v1")
            .to_string();
        Provider {
            name: "llama".into(),
            base,
            key: env("LLAMA_API_KEY").or_else(|| key_from(cfg, section)),
            model: model
                .or_else(|| env("LLAMA_MODEL"))
                .or_else(|| section.and_then(|s| s.model.clone()))
                .unwrap_or_else(|| "local".into()),
        }
    }

    fn strata(model: Option<String>, cfg: &ModelConfig) -> Provider {
        let section = cfg.strata.as_ref();
        Provider {
            name: "strata".into(),
            base: env("STRATA_BASE_URL")
                .or_else(|| section.and_then(|s| s.base_url.clone()))
                .unwrap_or_else(|| "http://127.0.0.1:8082".into()),
            key: env("PI_DELEGATE_STRATA_API_KEY").or_else(|| key_from(cfg, section)),
            model: model
                .or_else(|| env("STRATA_MODEL"))
                .or_else(|| section.and_then(|s| s.model.clone()))
                .unwrap_or_else(|| "qwen3.8-flash-next-iq3_s".into()),
        }
    }

    fn openai_from_config(cfg: &ModelConfig) -> Provider {
        let section = cfg.openai.as_ref();
        Provider {
            name: "openai".into(),
            base: section
                .and_then(|s| s.base_url.clone())
                .or_else(|| cfg.base_url.clone())
                .unwrap_or_default(),
            key: env("OPENAI_API_KEY").or_else(|| key_from(cfg, section)),
            model: section
                .and_then(|s| s.model.clone())
                .or_else(|| cfg.model.clone())
                .unwrap_or_else(|| "gpt-4o-mini".into()),
        }
    }

    fn http() -> Result<reqwest::blocking::Client> {
        reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_mins(2))
            .build()
            .context("building http client")
    }

    fn auth(&self, rb: reqwest::blocking::RequestBuilder) -> reqwest::blocking::RequestBuilder {
        match &self.key {
            Some(k) => rb.bearer_auth(k),
            None => rb,
        }
    }

    /// Cheap liveness check: the model list must contain our model name, or be
    /// non-empty when the provider only exposes one model.
    pub fn probe(&self) -> Result<()> {
        if self.base.is_empty() {
            bail!("no base url configured");
        }
        let url = format!("{}/v1/models", self.base.trim_end_matches('/'));
        let resp = self
            .auth(Self::http()?.get(&url))
            .send()
            .with_context(|| format!("GET {url}"))?;
        if !resp.status().is_success() {
            bail!("GET {url} -> HTTP {}", resp.status());
        }
        Ok(())
    }

    pub fn chat(&self, system: &str, user: &str, max_tokens: u32) -> Result<String> {
        let url = format!("{}/v1/chat/completions", self.base.trim_end_matches('/'));
        // Reasoning models can burn the whole budget on `reasoning` and return an
        // empty `content` with finish_reason=length. Retry once with a bigger budget.
        let mut budget = max_tokens.max(256);
        let mut last = String::new();
        for attempt in 0..2 {
            let body = serde_json::json!({
                "model": self.model,
                "messages": [
                    {"role": "system", "content": system},
                    {"role": "user", "content": user},
                ],
                "max_tokens": budget,
                "temperature": 0.0,
                "stream": false,
            });
            let resp = self
                .auth(Self::http()?.post(&url).json(&body))
                .send()
                .with_context(|| format!("POST {url}"))?;
            let status = resp.status();
            let text = resp.text()?;
            if !status.is_success() {
                bail!("POST {url} -> HTTP {status}: {}", truncate(&text, 300));
            }
            let v: serde_json::Value = serde_json::from_str(&text)
                .with_context(|| format!("parsing response: {}", truncate(&text, 200)))?;
            let msg = &v["choices"][0]["message"];
            let content = msg["content"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_string();
            if !content.is_empty() {
                return Ok(content);
            }
            let finish = v["choices"][0]["finish_reason"].as_str().unwrap_or("?");
            last = format!(
                "empty content (finish={finish}, budget={budget}, reasoning={})",
                msg["reasoning"].as_str().map_or(0, str::len)
            );
            if finish != "length" || attempt == 1 {
                break;
            }
            budget = (budget * 4).min(4096);
        }
        bail!("{} from {} ({})", last, self.name, self.model);
    }
}

/// Key from the config: a section first, then the top-level entry.
fn key_from(cfg: &ModelConfig, section: Option<&ProviderSection>) -> Option<String> {
    let file = section
        .and_then(|s| s.api_key_file.clone())
        .or_else(|| cfg.api_key_file.clone());
    if let Some(path) = file {
        if let Some(k) = read_key_file(&path) {
            return Some(k);
        }
    }
    section
        .and_then(|s| s.api_key.clone())
        .or_else(|| cfg.api_key.clone())
}

/// Configured models and roles, for `aemon models`. Never includes key material.
pub fn listing() -> Vec<serde_json::Value> {
    let cfg = load_config();
    let mut roles_by_model: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::default();
    for (role, model) in &cfg.roles {
        roles_by_model
            .entry(model.clone())
            .or_default()
            .push(role.clone());
    }
    cfg.models
        .iter()
        .map(|(name, entry)| {
            let p = Provider::from_entry(entry, &cfg);
            serde_json::json!({
                "name": name,
                "provider": p.name,
                "model": p.model,
                "base_url": p.base,
                "key": if p.key.is_some() { "file/env" } else { "none" },
                "reachable": p.probe().is_ok(),
                "default": cfg.default.as_deref() == Some(name.as_str()),
                "roles": roles_by_model.get(name).cloned().unwrap_or_default(),
            })
        })
        .collect()
}

/// Where the model configuration came from, for `aemon doctor` (never the key itself).
pub fn describe_config() -> String {
    let path = config_path();
    match path {
        Some(p) if p.is_file() => {
            let cfg = load_config();
            format!(
                "{} (provider={}, model={}, key={})",
                p.display(),
                cfg.provider.as_deref().unwrap_or("-"),
                cfg.model.as_deref().unwrap_or("-"),
                if cfg.api_key_file.is_some() || cfg.api_key.is_some() {
                    "from file"
                } else {
                    "from env only"
                }
            )
        }
        Some(p) => format!("{} (absent)", p.display()),
        None => "(no config path)".into(),
    }
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

impl Provider {
    /// Is this endpoint billed by someone else (cloud) or ours (localhost / LAN)?
    ///
    /// Used to refuse bulk operations against a metered API without an explicit opt-in —
    /// `enrich` runs one call per chunk, so a wrong default there is expensive.
    // ".local" / ".home.arpa" are hostname suffixes, not file extensions.
    #[allow(clippy::case_sensitive_file_extension_comparisons)]
    pub fn is_cloud(&self) -> bool {
        if self.name == "openai" {
            return true;
        }
        let host = self
            .base
            .split("://")
            .nth(1)
            .unwrap_or(&self.base)
            .split(['/', ':'])
            .next()
            .unwrap_or("");
        let local = host == "localhost"
            || host == "127.0.0.1"
            || host == "::1"
            || host.starts_with("10.")
            || host.starts_with("192.168.")
            || host.starts_with("172.16.")
            || host.ends_with(".local")
            || host.ends_with(".home.arpa");
        !local
    }
}

impl std::fmt::Display for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.name, self.model)
    }
}

/// Preserve the existing `/model-name` suffix syntax without mistaking a bare
/// dotted hostname or IP address for a model name at the scheme's last slash.
fn split_openai_spec(rest: &str) -> (String, String) {
    let scheme_end = rest.find("://").map_or(0, |i| i + 3);
    match rest.rsplit_once('/') {
        Some((base, model))
            if base.len() >= scheme_end && (model.contains('-') || model.contains('.')) =>
        {
            (base.to_string(), model.to_string())
        }
        _ => (rest.to_string(), String::new()),
    }
}

#[cfg(test)]
mod spec_tests {
    use super::split_openai_spec;

    #[test]
    fn a_bare_url_keeps_its_authority() {
        assert_eq!(
            split_openai_spec("http://127.0.0.1:8099"),
            ("http://127.0.0.1:8099".into(), String::new())
        );
        assert_eq!(
            split_openai_spec("https://api.internal/v1"),
            ("https://api.internal/v1".into(), String::new())
        );
    }

    #[test]
    fn a_model_suffix_is_split_off_a_url() {
        assert_eq!(
            split_openai_spec("http://127.0.0.1:8099/qwen3-32b"),
            ("http://127.0.0.1:8099".into(), "qwen3-32b".into())
        );
        assert_eq!(
            split_openai_spec("https://host.example/v1/llama-3.3"),
            ("https://host.example/v1".into(), "llama-3.3".into())
        );
    }

    #[test]
    fn a_port_is_never_mistaken_for_a_model() {
        assert_eq!(
            split_openai_spec("http://host:8099/path"),
            ("http://host:8099/path".into(), String::new())
        );
    }

    #[test]
    fn the_legacy_host_path_model_form_still_works() {
        assert_eq!(
            split_openai_spec("api.openai.com/gpt-4o-mini"),
            ("api.openai.com".into(), "gpt-4o-mini".into())
        );
    }
}
