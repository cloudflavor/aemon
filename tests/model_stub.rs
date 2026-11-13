//! End-to-end: the coverage-gap row, driven by a stub OpenAI-compatible model.
//!
//! `--decider <spec>` pins the routing model per invocation, so this test needs no
//! real LLM and never edits ~/.config/aemon/model.toml. The stub returns the exact
//! plan JSON the decider contract specifies.

mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use common::{json, result, Cmd, Fixture};

/// A bound listener before the CLI starts; no port release/rebind race or Python.
struct StubModel {
    port: u16,
    stop: Arc<AtomicBool>,
    calls: Arc<AtomicUsize>,
    worker: Option<JoinHandle<()>>,
}

impl StubModel {
    fn with_plan(plan_json: &str) -> Self {
        let server = tiny_http::Server::http("127.0.0.1:0").expect("stub bind");
        let port = server.server_addr().to_ip().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));
        let worker_stop = Arc::clone(&stop);
        let worker_calls = Arc::clone(&calls);
        let plan = plan_json.to_string();
        let worker = std::thread::spawn(move || {
            while !worker_stop.load(Ordering::Relaxed) {
                let Some(mut request) = server.recv_timeout(Duration::from_millis(50)).unwrap()
                else {
                    continue;
                };
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let response = match request.url() {
                    "/v1/models" => serde_json::json!({"data": [{"id": "stub-model"}]}),
                    "/v1/chat/completions" => {
                        worker_calls.fetch_add(1, Ordering::Relaxed);
                        serde_json::json!({"choices": [{"message": {"content": plan}}]})
                    }
                    path => panic!("unexpected model endpoint: {path}"),
                };
                request
                    .respond(tiny_http::Response::from_string(response.to_string()))
                    .unwrap();
            }
        });
        Self {
            port,
            stop,
            calls,
            worker: Some(worker),
        }
    }

    fn spec(&self) -> String {
        format!("openai:http://127.0.0.1:{}/stub-model", self.port)
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }
}

impl Drop for StubModel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// A plan that names a library the corpus does not have.
const MISSING_PLAN: &str = r#"{
  "libraries": ["demo"],
  "intent": "concept",
  "symbols": false,
  "expand": false,
  "rerank": false,
  "candidates": 20,
  "queries": [],
  "missing": ["kafka"],
  "why": "stub: corpus has no kafka"
}"#;

#[test]
fn a_model_reported_gap_arrives_as_a_json_row() {
    let fx = Fixture::seeded("gapmodel");
    let stub = StubModel::with_plan(MISSING_PLAN);

    let out = Cmd::new(common::bin())
        .args([
            "search",
            "connect",
            "--auto",
            "-n",
            "3",
            "--no-cache",
            "--json",
        ])
        .arg("--decider")
        .arg(stub.spec())
        .arg("--db")
        .arg(fx.db())
        .run();

    let v = json(&out);
    let hits = result(&v)["hits"].as_array().unwrap().clone();
    assert!(
        !hits.is_empty(),
        "expected real hits plus the gap row: {hits:?}"
    );

    // The library is present in the corpus, so its hit must still rank first.
    let gap: Vec<_> = hits.iter().filter(|h| h["kind"] == "gap").collect();
    assert_eq!(gap.len(), 1, "exactly one gap row expected: {hits:?}");
    let g = &gap[0];
    assert_eq!(g["library"].as_str(), Some("kafka"));
    assert_eq!(
        g["id"].as_i64(),
        Some(0),
        "a gap row must not carry a fetchable id"
    );
    assert!(
        g["snippet"]
            .as_str()
            .unwrap()
            .contains("neighbours, not docs"),
        "the gap row must say what it is: {g}"
    );
    // Ordering contract: gaps come after the real hits, never replacing them.
    assert_eq!(hits.last().unwrap()["kind"].as_str(), Some("gap"));
    assert_eq!(stub.calls(), 1, "search must use the explicit decider");
    assert!(hits.iter().any(|h| h["kind"] != "gap"));
}

#[test]
fn a_gap_row_is_never_fetchable_via_get() {
    let fx = Fixture::seeded("gapget");
    let stub = StubModel::with_plan(MISSING_PLAN);
    let out = Cmd::new(common::bin())
        .args([
            "search",
            "connect",
            "--auto",
            "-n",
            "3",
            "--no-cache",
            "--json",
        ])
        .arg("--decider")
        .arg(stub.spec())
        .arg("--db")
        .arg(fx.db())
        .stdout_ok();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let hits = result(&v)["hits"].as_array().unwrap().clone();
    let gap = hits.iter().find(|h| h["kind"] == "gap").expect("gap row");
    // id 0 is deliberately not a real entry: `get 0` must fail rather than return
    // something plausible for a library the corpus does not document.
    assert_eq!(gap["id"].as_i64(), Some(0));
    let got = Cmd::new(common::bin())
        .args(["get", "0", "--json"])
        .arg("--db")
        .arg(fx.db())
        .run();
    assert_eq!(
        got.status.code().unwrap_or(-1),
        3,
        "gap id must not resolve"
    );
}

#[test]
fn outline_takes_the_same_decider_flag_and_emits_no_gap_rows() {
    // `outline` is the cheap step: it accepts --decider but must not pay for the gap
    // plumbing that only `search --auto` produces.
    let fx = Fixture::seeded("gapoutline");
    let stub = StubModel::with_plan(MISSING_PLAN);
    let out = Cmd::new(common::bin())
        .args([
            "outline",
            "connect",
            "--auto",
            "-n",
            "3",
            "--no-cache",
            "--json",
        ])
        // --decider must override --provider for routing, even with an invalid provider.
        .args(["--provider", "not-a-provider"])
        .arg("--decider")
        .arg(stub.spec())
        .arg("--db")
        .arg(fx.db())
        .run();
    assert_eq!(
        common::code(&out),
        0,
        "outline failed: {}",
        common::se(&out)
    );
    assert_eq!(stub.calls(), 1, "outline must actually use --decider");
    let v = json(&out);
    let hits = result(&v)["hits"].as_array().unwrap().clone();
    assert!(!hits.is_empty(), "outline must return real hits");
    assert!(
        hits.iter().all(|h| h["kind"] != "gap"),
        "outline must not emit gap rows: {hits:?}"
    );
}

#[test]
fn changing_deciders_does_not_reuse_another_models_plan() {
    let fx = Fixture::seeded("decidercache");
    let first = StubModel::with_plan(MISSING_PLAN);
    let other_plan = MISSING_PLAN.replace("kafka", "redis");
    let second = StubModel::with_plan(&other_plan);
    for (stub, missing) in [(&first, "kafka"), (&second, "redis")] {
        let out = Cmd::new(common::bin())
            .args(["search", "connect", "--auto", "--json"])
            .arg("--decider")
            .arg(stub.spec())
            .arg("--db")
            .arg(fx.db())
            .run();
        assert_eq!(common::code(&out), 0, "{}", common::se(&out));
        let v = json(&out);
        let hits = result(&v)["hits"].as_array().unwrap();
        assert_eq!(hits.last().unwrap()["library"], missing);
        assert_eq!(stub.calls(), 1);
    }
}

#[test]
fn a_failed_decider_does_not_resurrect_cached_gap_rows() {
    let fx = Fixture::seeded("faileddecider");
    let stub = StubModel::with_plan(MISSING_PLAN);
    Cmd::new(common::bin())
        .args(["search", "connect", "--auto", "--json"])
        .arg("--decider")
        .arg(stub.spec())
        .arg("--db")
        .arg(fx.db())
        .stdout_ok();
    let out = Cmd::new(common::bin())
        .args([
            "search",
            "connect",
            "-l",
            "demo",
            "--auto",
            "--no-cache",
            "--json",
        ])
        .args(["--decider", "not-a-provider"])
        .arg("--db")
        .arg(fx.db())
        .run();
    assert_eq!(common::code(&out), 0, "{}", common::se(&out));
    let v = json(&out);
    let hits = result(&v)["hits"].as_array().unwrap();
    assert!(!hits.is_empty());
    assert!(hits.iter().all(|h| h["kind"] != "gap"));
}

#[test]
fn gap_rows_alone_are_not_a_successful_search() {
    let fx = Fixture::empty("gaponly");
    let stub = StubModel::with_plan(MISSING_PLAN);
    for json_output in [false, true] {
        let mut cmd = Cmd::new(common::bin());
        cmd.args(["search", "connect", "--auto"])
            .arg("--decider")
            .arg(stub.spec())
            .arg("--db")
            .arg(fx.db());
        if json_output {
            cmd.arg("--json");
        }
        let out = cmd.run();
        assert_eq!(common::code(&out), 2, "{}", common::se(&out));
        if json_output {
            let v = json(&out);
            let hits = result(&v)["hits"].as_array().unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0]["kind"], "gap");
        }
    }
}
