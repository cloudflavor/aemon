//! Shared harness for the end-to-end tests.
//!
//! These tests drive the compiled `aemon` binary the way a user, an ssh client or an
//! MCP layer would: real argv, real SQLite file in a temp dir, real exit codes, JSON
//! parsed back out. Nothing here reaches the network.

#![allow(dead_code)]

use std::io::Write;
use std::path::PathBuf;
use std::process::{Output, Stdio};

/// The binary under test (cargo sets CARGO_BIN_EXE_<name> for integration tests).
pub fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_aemon"))
}

/// A throwaway database. Created empty by running `aemon ls`, which takes the
/// production open+migrate path, so the schema is exactly what ships.
pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub db: PathBuf,
}

impl Fixture {
    pub fn empty(tag: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join(format!("{tag}.db"));
        let out = Cmd::new(bin())
            .args(["ls", "--json"])
            .arg("--db")
            .arg(&db)
            .run();
        assert!(out.status.success(), "empty-db ls failed: {}", se(&out));
        Self { dir, db }
    }

    /// A corpus built by the real ingest path from a synthetic Dash/Zeal docset.
    /// One current `demo` corpus; tests backdate it explicitly when needed.
    pub fn seeded(tag: &str) -> Self {
        let fx = Self::empty(tag);
        let docset = build_docset(fx.dir.path(), "Demo");
        let out = Cmd::new(bin())
            .args(["add", "demo", "--docset"])
            .arg(&docset)
            .arg("--db")
            .arg(&fx.db)
            .run();
        assert!(out.status.success(), "ingest failed: {}", se(&out));
        fx
    }

    /// Backdate a corpus' ingest stamp, so staleness is testable without waiting years.
    /// Uses rusqlite directly (the same engine the binary uses).
    pub fn backdate(&self, corpus: &str, year: u32) {
        let conn = rusqlite::Connection::open(&self.db).expect("open for backdate");
        let n = conn
            .execute(
                "update docs set ingested_at = ?1 where name = ?2",
                rusqlite::params![format!("{year}-06-01T00:00:00Z"), corpus],
            )
            .expect("backdate");
        assert_eq!(n, 1, "no corpus {corpus:?} to backdate");
    }

    pub fn db(&self) -> &PathBuf {
        &self.db
    }
}

/// Build a minimal `.docset` directory: searchIndex + HTML pages.
pub fn build_docset(dir: &std::path::Path, name: &str) -> PathBuf {
    let root = dir.join(format!("{name}.docset"));
    let res = root.join("Contents/Resources");
    let docs = res.join("Documents");
    std::fs::create_dir_all(&docs).expect("docset dirs");

    // searchIndex is what ingest reads for titles/kinds.
    let idx = res.join("docSet.dsidx");
    let conn = rusqlite::Connection::open(&idx).expect("dsidx");
    conn.execute_batch(
        "create table searchIndex (name text, type text, path text);
         insert into searchIndex values ('connect', 'Guide', 'connect.html');
         insert into searchIndex values ('max_connections', 'Config', 'config.html#max_connections');
         -- short titles make BM25's length normalisation bite, so mirror the real
         -- corpus: a page title plus a chunk heading.
         insert into searchIndex values ('Connection configuration', 'Guide', 'config.html');",
    )
    .expect("seed dsidx");

    std::fs::write(
        docs.join("connect.html"),
        "<h1>connect</h1><p>Open a connection to the server. \
         connect returns a session handle used by every later call. \
         Set keepalives to survive idle timeouts.</p>",
    )
    .expect("page 1");
    std::fs::write(
        docs.join("config.html"),
        "<h1>Connection configuration</h1>\
         <h2>max_connections</h2>\
         <p>Sets the maximum number of client connections this server will accept. \
         The default value of max_connections is chosen automatically at init time. \
         max_connections may not exceed superuser_reserved_connections plus the pool size, \
         and changing it requires a restart of the server process.</p>",
    )
    .expect("page 2");
    root
}

/// Thin argv wrapper so each test reads as a command line.
pub struct Cmd {
    inner: std::process::Command,
    _config: tempfile::TempDir,
}

impl Cmd {
    pub fn new(program: impl AsRef<std::ffi::OsStr>) -> Self {
        let config = tempfile::tempdir().expect("isolated config");
        let mut inner = std::process::Command::new(program);
        inner
            .env_remove("AEMON_REMOTE")
            .env_remove("AEMON_API_TOKEN")
            .env_remove("AEMON_API_TOKEN_FILE")
            .env_remove("OPENAI_API_KEY")
            .env_remove("OPENAI_MODEL")
            .env("AEMON_MODEL_CONFIG", config.path().join("missing.toml"))
            .env("AEMON_STACK", "")
            .env("XDG_CONFIG_HOME", config.path())
            // aemon's legacy remote and cache paths are HOME-relative, not XDG.
            .env("HOME", config.path());
        Self {
            inner,
            _config: config,
        }
    }

    pub fn args<I, S>(&mut self, a: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        self.inner.args(a);
        self
    }

    pub fn arg(&mut self, a: impl AsRef<std::ffi::OsStr>) -> &mut Self {
        self.inner.arg(a);
        self
    }

    pub fn env<K: AsRef<std::ffi::OsStr>, V: AsRef<std::ffi::OsStr>>(
        &mut self,
        k: K,
        v: V,
    ) -> &mut Self {
        self.inner.env(k, v);
        self
    }

    pub fn run(&mut self) -> Output {
        self.inner
            .stdin(Stdio::null())
            .output()
            .expect("spawn aemon")
    }

    /// Assert exit 0 and return stdout.
    pub fn stdout_ok(&mut self) -> String {
        let out = self.run();
        assert!(
            out.status.success(),
            "expected success, got {:?}\nstderr: {}",
            out.status.code(),
            se(&out)
        );
        so(&out)
    }
}

pub fn so(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

pub fn se(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

pub fn code(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

/// Parse stdout as JSON, showing the raw text on failure.
pub fn json(o: &Output) -> serde_json::Value {
    let t = so(o);
    serde_json::from_str(&t).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON ({e}), exit {:?}:\n{t}\nstderr: {}",
            o.status.code(),
            se(o)
        )
    })
}

/// The `{"cmd":…,"db":…,"result":…}` envelope every --json verb returns.
pub fn result(v: &serde_json::Value) -> &serde_json::Value {
    assert!(v.get("result").is_some(), "no envelope result: {v}");
    &v["result"]
}

/// Write a file and return its path (used for model configs the tests point at).
pub fn write(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    let mut f = std::fs::File::create(&p).expect("create");
    f.write_all(body.as_bytes()).expect("write");
    p
}
