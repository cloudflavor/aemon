//! End-to-end: the coverage-gap contract.
//!
//! The skill tells an agent to *stop* when it sees COVERAGE GAP, because the results
//! under it are neighbours rather than documentation. A structured caller cannot read
//! stderr prose, so the gap must also travel inside the JSON result.

mod common;

use common::{code, json, result, se, Cmd, Fixture};

#[test]
fn an_unavailable_decider_falls_back_without_inventing_gap_rows() {
    let fx = Fixture::seeded("gap");
    // Point the configured model at a closed loopback port, never a real service.
    let stub = common::write(
        fx.dir.path(),
        "model.toml",
        r#"default = "stub"
[models.stub]
provider = "strata"
base_url = "http://127.0.0.1:9"
model = "unused"
"#,
    );
    // No model reachable -> heuristic plan; that path must not invent a gap either.
    let out = Cmd::new(common::bin())
        .args([
            "search", "connect", "-l", "demo", "--auto", "-n", "3", "--json",
        ])
        .arg("--db")
        .arg(fx.db())
        .env("AEMON_MODEL_CONFIG", &stub)
        .run();
    assert_eq!(code(&out), 0, "fallback search failed: {}", se(&out));
    assert!(se(&out).contains("heuristic"));
    let v = json(&out);
    let hits = result(&v)["hits"].as_array().unwrap().clone();
    assert!(!hits.is_empty());
    for h in &hits {
        assert_ne!(
            h["kind"].as_str(),
            Some("gap"),
            "heuristic plan must not fabricate a coverage gap: {h}"
        );
    }
}

#[test]
fn outline_and_search_agree_on_ids_so_get_always_resolves() {
    let fx = Fixture::seeded("outlineids");
    let out = Cmd::new(common::bin())
        .args(["outline", "connection", "-n", "3", "--json"])
        .arg("--db")
        .arg(fx.db())
        .stdout_ok();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let hits = result(&v)["hits"].as_array().unwrap().clone();
    assert!(!hits.is_empty(), "outline found nothing in a seeded corpus");
    for h in &hits {
        let id = h["id"].as_i64().expect("outline hit must carry an id");
        // Every id outline advertises must be fetchable, or the two-step workflow breaks.
        let got = Cmd::new(common::bin())
            .args(["get", &id.to_string(), "--budget", "200", "--json"])
            .arg("--db")
            .arg(fx.db())
            .run();
        assert_eq!(code(&got), 0, "outline id {id} is not fetchable");
    }
}

#[test]
fn every_hit_carries_freshness_so_a_caller_can_trust_it() {
    let fx = Fixture::seeded("hitfresh");
    let out = Cmd::new(common::bin())
        .args(["search", "connect", "-n", "5", "--json"])
        .arg("--db")
        .arg(fx.db())
        .stdout_ok();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let hits = result(&v)["hits"].as_array().unwrap().clone();
    assert!(!hits.is_empty());
    for h in &hits {
        let f = &h["freshness"];
        assert!(f["stale"].is_boolean(), "hit missing freshness: {h}");
        assert!(f["age_years"].is_number(), "hit missing age: {h}");
    }
}

#[test]
fn resolve_json_names_a_library_the_corpus_actually_has() {
    let fx = Fixture::seeded("resolve");
    let out = Cmd::new(common::bin())
        .args(["resolve", "max_connections", "-n", "3", "--json"])
        .arg("--db")
        .arg(fx.db())
        .stdout_ok();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["cmd"].as_str(), Some("resolve"));
    let libs = result(&v)["libraries"].as_array().unwrap().clone();
    assert!(!libs.is_empty(), "resolve should find the seeded corpus");
    for l in &libs {
        assert!(
            l["library"].is_string() && l["doc"].is_string(),
            "bad resolve row: {l}"
        );
    }
}
