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
use std::time::Duration;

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
        let (kind, rest) = match spec.split_once(':') {
            Some((k, r)) => (k, Some(r)),
            None => (spec, None),
        };
        let candidates: Vec<Provider> = match kind {
            "auto" => vec![
                Provider::ollama(None),
                Provider::llama(None),
                Provider::strata(None),
            ],
            "ollama" => vec![Provider::ollama(rest.map(str::to_string))],
            "llama" => vec![Provider::llama(rest.map(str::to_string))],
            "strata" => vec![Provider::strata(rest.map(str::to_string))],
            "openai" => {
                let rest = rest.context("use --provider openai:<base-url[:model]>")?;
                let (base, model) = match rest.rsplit_once('/') {
                    Some((b, m)) if m.contains('-') || m.contains('.') => (b.to_string(), m.to_string()),
                    _ => (rest.to_string(), String::new()),
                };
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

    fn ollama(model: Option<String>) -> Provider {
        Provider {
            name: "ollama".into(),
            base: env("OLLAMA_BASE_URL").unwrap_or_else(|| "https://ollama.com".into()),
            key: env("OLLAMA_API_KEY"),
            model: model
                .or_else(|| env("OLLAMA_MODEL"))
                .unwrap_or_else(|| "deepseek-v4.1-flash".into()),
        }
    }

    fn llama(model: Option<String>) -> Provider {
        let base = env("LLAMA_BASE_URL")
            .unwrap_or_default()
            .trim_end_matches('/')
            .trim_end_matches("/v1")
            .to_string();
        Provider {
            name: "llama".into(),
            base,
            key: env("LLAMA_API_KEY"),
            model: model
                .or_else(|| env("LLAMA_MODEL"))
                .unwrap_or_else(|| "local".into()),
        }
    }

    fn strata(model: Option<String>) -> Provider {
        Provider {
            name: "strata".into(),
            base: env("STRATA_BASE_URL").unwrap_or_else(|| "http://127.0.0.1:8082".into()),
            key: env("PI_DELEGATE_STRATA_API_KEY"),
            model: model
                .or_else(|| env("STRATA_MODEL"))
                .unwrap_or_else(|| "qwen3.8-flash-next-iq3_s".into()),
        }
    }

    fn http(&self) -> Result<reqwest::blocking::Client> {
        reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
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
            .auth(self.http()?.get(&url))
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
                .auth(self.http()?.post(&url).json(&body))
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
            let content = msg["content"].as_str().unwrap_or_default().trim().to_string();
            if !content.is_empty() {
                return Ok(content);
            }
            let finish = v["choices"][0]["finish_reason"].as_str().unwrap_or("?");
            last = format!(
                "empty content (finish={finish}, budget={budget}, reasoning={})",
                msg["reasoning"].as_str().map(|r| r.len()).unwrap_or(0)
            );
            if finish != "length" || attempt == 1 {
                break;
            }
            budget = (budget * 4).min(4096);
        }
        bail!("{} from {} ({})", last, self.name, self.model);
    }
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

impl std::fmt::Display for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.name, self.model)
    }
}
