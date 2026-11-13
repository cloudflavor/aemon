//! End-to-end: the JSON contract every read-only verb now promises.
//!
//! Runs the real binary against a temp database and asserts on argv, exit codes and
//! parsed stdout — the same surface an MCP layer or an ssh client sees.

mod common;

use common::{code, json, result, se, Cmd, Fixture};

#[test]
fn every_json_verb_returns_the_same_envelope() {
    let fx = Fixture::seeded("envelope");
    for (verb, args) in [
        ("ls", vec!["ls", "--json"]),
        ("stats", vec!["stats", "--json"]),
        ("models", vec!["models", "--json"]),
        ("serve", vec!["serve", "--json"]),
        ("audit", vec!["audit", "--json"]),
        ("sources", vec!["sources", "--format", "json"]),
        ("crawl status", vec!["crawl", "status", "--json"]),
    ] {
        let out = Cmd::new(common::bin())
            .args(&args)
            .arg("--db")
            .arg(fx.db())
            .run();
        assert_eq!(code(&out), 0, "{verb} failed: {}", se(&out));
        let v = json(&out);
        assert_eq!(v["cmd"].as_str(), Some(verb), "wrong cmd label for {verb}");
        assert_eq!(
            v["db"].as_str(),
            Some(fx.db().to_str().unwrap()),
            "{verb}: envelope must report the database it actually opened, not the default"
        );
        assert!(
            result(&v).is_object() || result(&v).is_array(),
            "{verb}: no result"
        );
        if verb == "serve" {
            assert_eq!(result(&v)["authentication"]["required"], true);
            assert_eq!(result(&v)["authentication"]["scheme"], "bearer");
        }
    }
}

#[test]
fn ls_json_reports_freshness_per_corpus() {
    let fx = Fixture::seeded("lsfresh");
    let out = Cmd::new(common::bin())
        .args(["ls", "--json"])
        .arg("--db")
        .arg(fx.db())
        .run();
    let corpora = result(&json(&out))["corpora"].as_array().unwrap().clone();
    assert_eq!(corpora.len(), 1, "seeded fixture should hold one corpus");
    let c = &corpora[0];
    assert_eq!(c["corpus"].as_str(), Some("demo"));
    // Freshness must be present and readable as data, not prose.
    let f = &c["freshness"];
    assert!(f["stale"].is_boolean(), "stale must be a bool: {f}");
    assert!(
        f["age_years"].is_number(),
        "age_years must be a number: {f}"
    );
    assert_eq!(
        f["stale"],
        serde_json::json!(false),
        "a corpus built today is current"
    );
}

#[test]
fn get_json_carries_the_body_and_freshness() {
    let fx = Fixture::seeded("getjson");
    // Find an id through search rather than hard-coding one.
    let s = Cmd::new(common::bin())
        .args(["search", "max_connections", "-n", "1", "--json"])
        .arg("--db")
        .arg(fx.db())
        .stdout_ok();
    let v: serde_json::Value = serde_json::from_str(&s).unwrap();
    let hits = result(&v)["hits"].as_array().unwrap().clone();
    assert!(
        !hits.is_empty(),
        "seeded corpus must answer max_connections"
    );
    let id = hits[0]["id"].as_i64().unwrap();

    let out = Cmd::new(common::bin())
        .args(["get", &id.to_string(), "--budget", "300", "--json"])
        .arg("--db")
        .arg(fx.db())
        .run();
    assert_eq!(code(&out), 0, "get --json failed: {}", se(&out));
    let v = json(&out);
    let r = result(&v);
    assert_eq!(r["id"].as_i64(), Some(id));
    assert!(r["body"]
        .as_str()
        .unwrap()
        .contains("maximum number of client connections"));
    assert!(r["freshness"]["stale"].is_boolean());
    assert!(r["body_chars"].as_u64().unwrap() > 0);
}

#[test]
fn get_json_on_a_bad_id_exits_3_not_0() {
    let fx = Fixture::seeded("getbad");
    let out = Cmd::new(common::bin())
        .args(["get", "999999999", "--json"])
        .arg("--db")
        .arg(fx.db())
        .run();
    assert_eq!(
        code(&out),
        3,
        "bad id must be distinguishable from no-hits (2)"
    );
    assert!(out.stdout.is_empty(), "a failed get must not print a body");
}

#[test]
fn search_with_no_hits_exits_2_and_still_emits_the_envelope() {
    let fx = Fixture::seeded("nohit");
    let out = Cmd::new(common::bin())
        .args(["search", "zzzqqqxxvincomparable", "-n", "3", "--json"])
        .arg("--db")
        .arg(fx.db())
        .run();
    assert_eq!(code(&out), 2, "no hits must be machine-detectable");
    let v = json(&out);
    assert_eq!(v["cmd"].as_str(), Some("search"));
    assert_eq!(result(&v)["hits"].as_array().unwrap().len(), 0);
}

#[test]
fn fresh_reports_a_current_corpus_and_exits_0() {
    let fx = Fixture::seeded("freshok");
    let out = Cmd::new(common::bin())
        .args(["fresh", "demo", "--json", "--check"])
        .arg("--db")
        .arg(fx.db())
        .run();
    assert_eq!(
        code(&out),
        0,
        "current corpus with --check must pass: {}",
        se(&out)
    );
    let v = json(&out);
    let r = result(&v);
    assert_eq!(r["freshness"]["stale"], serde_json::json!(false));
}

#[test]
fn fresh_flags_a_backdated_corpus_and_exits_5() {
    let fx = Fixture::seeded("freshstale");
    fx.backdate("demo", 2019);
    let out = Cmd::new(common::bin())
        .args(["fresh", "demo", "--json", "--check"])
        .arg("--db")
        .arg(fx.db())
        .run();
    assert_eq!(code(&out), 5, "a stale snapshot must fail a --check gate");
    let v = json(&out);
    let r = result(&v);
    assert_eq!(r["freshness"]["stale"], serde_json::json!(true));
    assert!(r["freshness"]["age_years"].as_i64().unwrap() >= 6);
}

#[test]
fn fresh_on_an_unknown_name_exits_2() {
    let fx = Fixture::seeded("freshmiss");
    let out = Cmd::new(common::bin())
        .args(["fresh", "nosuchlibrary", "--json"])
        .arg("--db")
        .arg(fx.db())
        .run();
    assert_eq!(
        code(&out),
        2,
        "unknown corpus is a different failure than stale"
    );
}
