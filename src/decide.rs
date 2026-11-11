//! The decider: one model call that turns a free-text question into a retrieval
//! plan — which corpus, whether the anchor index is useful, whether the question
//! needs query expansion / reranking, and how wide the candidate pool should be.
//!
//! This exists because the failures left in aemon are *choices*, not ranking:
//!   * `upsert on conflict` matched Sequelize and Phoenix, not SQLite/Postgres,
//!   * `why is my docker build slow` matched a commit-signing FAQ,
//!   * `errgroup wait` pulled `synctest.Wait()` out of the anchor index.
//!
//! The same client also classifies chunks at ingest (`prune`), where a chunk that
//! is navigation or license boilerplate should never enter the corpus at all.

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::model::Provider;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    /// libraries this question is plausibly about (preference, not a filter)
    #[serde(default)]
    pub libraries: Vec<String>,
    /// symbol | concept | error | config | version
    #[serde(default)]
    pub intent: String,
    /// search the anchor index (exact API names, flags, error codes)
    #[serde(default)]
    pub symbols: bool,
    /// rewrite the question into keyword queries before searching
    #[serde(default)]
    pub expand: bool,
    /// rerank the merged candidate pool
    #[serde(default)]
    pub rerank: bool,
    #[serde(default)]
    pub candidates: Option<usize>,
    /// model-written keyword variants, reused as the expansion step
    #[serde(default)]
    pub queries: Vec<String>,
    /// libraries the question is about that are NOT in the catalog: the corpus
    /// cannot answer, and the caller must say so instead of returning neighbours
    #[serde(default)]
    pub missing: Vec<String>,
    #[serde(default)]
    pub why: String,
}

impl Plan {
    pub fn candidates(&self) -> usize {
        self.candidates.unwrap_or(40).clamp(10, 200)
    }
}

const SYSTEM: &str = r#"You route developer documentation searches. You are given a question and the
library names available in a local corpus. Choose the cheapest strategy that answers it.
Reply with JSON only, no prose, no markdown fences.

Rules of thumb:
- "symbol": the question names an API item, function, flag, config key or error code.
  symbols=true, expand=false, rerank=false, candidates=30.
- "concept": the question is phrased as a task or problem ("why is x slow", "how do I ...").
  expand=true, rerank=true, symbols=false, candidates=60.
- "error": an exact error message or code (E0729, "relation does not exist", a stack trace).
  A *symptom* described in words ("connection pool exhausted", "my build is slow") is NOT an
  error: that is "concept" and wants expansion. symbols=false, expand=false, rerank=false, and
  keep the query words verbatim as one of the queries.
- "config": asking for a setting/flag. symbols=true, expand=true, rerank=false.
- "version": asking about behaviour that changed between versions. expand=true, rerank=true.

Library choice: name 1-3 listed libraries this question is most likely about, most likely
first. A feature that several listed libraries implement (SQL clauses, language features,
shell builtins) should still name them — the caller only uses this as a preference, so a
wrong guess costs little. Use an empty list only when nothing in the list is plausible.
Never invent a name.

Guidance:
- Shell questions ("trap", "read a file line by line", "globs", "exit codes") belong to
  bash/zsh/fish, and shell questions are commonly asked with language-neutral wording.
- Build/container questions ("multi-stage", "cache mount", "rebuild a service") belong to
  docker (or the framework's deployment page), not to a language runtime.
- If the developer's usual stack is given, and it plausibly covers the question, prefer it:
  they are far more likely to be asking about their own tools than about a random library.

Coverage: if the question is about a specific product, library, database or service that is
NOT in the provided list, name it in "missing". Be strict: a question about Prisma, Kafka,
MongoDB or tRPC when those are absent is a coverage miss, and returning documentation for a
neighbouring technology is worse than returning nothing. Leave "missing" empty when the
question is generic (language features, SQL, shell, HTTP, CSS) or when every subject is
listed.

Queries: when expand=true give 3-5 short keyword queries (2-5 words, no question words) that
would literally appear in the relevant documentation pages, including specific API/flag names."#;

fn user_prompt(query: &str, libraries: &[String], stack: &[String]) -> String {
    let stack_line = if stack.is_empty() {
        "(not specified)".to_string()
    } else {
        stack.join(", ")
    };
    format!(
        "Question: {query}\n\nDeveloper's usual stack: {stack_line}\n\n\
         Available libraries (may be empty):\n{}\n\n\
         Reply with {{\"libraries\": [string], \"intent\": string, \"symbols\": bool, \
         \"expand\": bool, \"rerank\": bool, \"candidates\": int, \"queries\": [string], \
         \"missing\": [string], \"why\": short string}}",
        if libraries.is_empty() {
            "(none)".to_string()
        } else {
            libraries.join(", ")
        }
    )
}

/// Ask the model for a plan. Falls back to a heuristic plan if the model is
/// unreachable or returns something unusable.
pub fn plan(
    provider: &Provider,
    query: &str,
    libraries: &[String],
    stack: &[String],
) -> Result<Plan> {
    let reply = provider.chat(SYSTEM, &user_prompt(query, libraries, stack), 700)?;
    let mut plan: Plan = serde_json::from_str(reply.trim()).unwrap_or_else(|_| {
        // tolerate fences / leading prose
        let start = reply.find('{').unwrap_or(0);
        let end = reply.rfind('}').map(|i| i + 1).unwrap_or(reply.len());
        serde_json::from_str(&reply[start..end]).unwrap_or_else(|_| heuristic(query))
    });
    if plan.intent.is_empty() {
        plan.intent = "concept".into();
    }
    plan.libraries.retain(|l| !l.trim().is_empty());
    plan.missing.retain(|l| !l.trim().is_empty());
    plan.libraries.truncate(3);
    plan.queries.retain(|q| !q.trim().is_empty() && q.trim() != query);
    plan.queries.truncate(5);
    Ok(plan)
}

/// Heuristic plan, used when there is no model or parsing failed.
pub fn heuristic_with_stack(query: &str, stack: &[String]) -> Plan {
    let mut p = heuristic(query);
    if p.libraries.is_empty() && !stack.is_empty() {
        p.libraries = stack.iter().take(3).cloned().collect();
        p.why = "heuristic+stack".into();
    }
    p
}

pub fn heuristic(query: &str) -> Plan {
    let tokens: Vec<&str> = query
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.' || c == ':'))
        .filter(|t| !t.is_empty())
        .collect();
    let api = tokens.len() == 1
        || tokens
            .iter()
            .any(|t| t.contains('_') || t.contains('.') || t.contains(':'));
    let question = query.trim_end().ends_with('?')
        || query.split_whitespace().count() > 5
        || ["why", "how", "what", "when", "should"]
            .iter()
            .any(|w| query.to_lowercase().starts_with(w));
    Plan {
        libraries: Vec::new(),
        intent: if api { "symbol" } else { "concept" }.into(),
        symbols: api,
        expand: !api && question,
        rerank: !api && question,
        candidates: Some(if api { 30 } else { 60 }),
        queries: Vec::new(),
        missing: Vec::new(),
        why: "heuristic".into(),
    }
}

// ---------------------------------------------------------------------------
// ingest-side classification
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChunkClass {
    Content,
    Example,
    Nav,
    Boilerplate,
}

impl ChunkClass {
    pub fn keep(&self) -> bool {
        matches!(self, ChunkClass::Content | ChunkClass::Example)
    }
}

const CLASSIFY_SYSTEM: &str = r#"You label documentation chunks. Reply with exactly one word:
content     - explains or defines something a developer needs
example     - mostly code with little prose
nav         - table of contents, "next/previous", breadcrumbs, list of links, index
boilerplate - license, copyright, attribution, contributors, changelog, sponsor text"#;

/// Classify a chunk. Returns `None` when the model reply is unusable, so the
/// caller can keep the chunk rather than delete content by accident.
pub fn classify_chunk(provider: &Provider, title: &str, body: &str) -> Result<Option<ChunkClass>> {
    let user = format!("Title: {title}\n\nChunk:\n{}", truncate(body, 1200));
    // Reasoning models spend the first tokens on `reasoning` and put the label at
    // the end, so the budget must be generous and the parser takes the LAST match.
    let reply = provider.chat(CLASSIFY_SYSTEM, &user, 300)?;
    Ok(parse_class(&reply))
}

/// Take the last label mentioned: reasoning prose often names several before
/// concluding, and a truncated answer ("bo") is rejected rather than guessed.
pub fn parse_class(reply: &str) -> Option<ChunkClass> {
    let mut found = None;
    for tok in reply
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
    {
        match tok.to_lowercase().as_str() {
            "content" => found = Some(ChunkClass::Content),
            "example" => found = Some(ChunkClass::Example),
            "nav" | "navigation" => found = Some(ChunkClass::Nav),
            "boilerplate" => found = Some(ChunkClass::Boilerplate),
            _ => {}
        }
    }
    found
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heuristic_prefers_symbols_for_identifiers() {
        let p = heuristic("max_connections");
        assert!(p.symbols);
        assert!(!p.expand);
        assert_eq!(p.intent, "symbol");
    }

    #[test]
    fn heuristic_expands_questions() {
        let p = heuristic("why is my build slow?");
        assert!(p.expand);
        assert!(p.rerank);
        assert_eq!(p.intent, "concept");
    }

    #[test]
    fn parses_last_label_and_rejects_truncation() {
        assert_eq!(parse_class("bo"), None);
        assert_eq!(parse_class("boilerplate"), Some(ChunkClass::Boilerplate));
        assert_eq!(
            parse_class("Is this content or nav? It is nav"),
            Some(ChunkClass::Nav)
        );
        assert_eq!(parse_class("  Content\n"), Some(ChunkClass::Content));
    }

    #[test]
    fn chunk_class_keeps_content_only() {
        assert!(ChunkClass::Content.keep());
        assert!(ChunkClass::Example.keep());
        assert!(!ChunkClass::Nav.keep());
        assert!(!ChunkClass::Boilerplate.keep());
    }
}
