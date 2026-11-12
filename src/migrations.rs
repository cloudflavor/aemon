//! Schema migrations.
//!
//! The SQL lives in `migrations/NNNN_name.sql`, one file per version, applied in
//! order and recorded in `SQLite`'s `user_version` pragma. Adding a column means
//! adding a file, never editing shipped SQL.

use anyhow::{Context, Result};
use rusqlite::Connection;

const MIGRATIONS: &[(i64, &str, &str)] = &[
    (
        1,
        "0001_init",
        include_str!("../migrations/0001_init.sql"),
    ),
    (
        2,
        "0002_devdocs",
        include_str!("../migrations/0002_devdocs.sql"),
    ),
    (
        3,
        "0003_llm_fts",
        include_str!("../migrations/0003_llm_fts.sql"),
    ),
    (
        4,
        "0004_expand",
        include_str!("../migrations/0004_expand.sql"),
    ),
    (
        5,
        "0005_decide",
        include_str!("../migrations/0005_decide.sql"),
    ),
    (
        6,
        "0006_crawl",
        include_str!("../migrations/0006_crawl.sql"),
    ),
    (
        7,
        "0007_provenance",
        include_str!("../migrations/0007_provenance.sql"),
    ),
    (
        8,
        "0008_summary_coverage",
        include_str!("../migrations/0008_summary_coverage.sql"),
    ),
    (
        9,
        "0009_crawl_columns",
        include_str!("../migrations/0009_crawl_columns.sql"),
    ),
];

pub fn migrate(conn: &Connection) -> Result<()> {
    let current: i64 = conn.query_row("pragma user_version", [], |r| r.get(0))?;
    for (version, name, sql) in MIGRATIONS {
        if *version <= current {
            continue;
        }
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(sql)
            .with_context(|| format!("applying migration {name}"))?;
        tx.pragma_update(None, "user_version", *version)?;
        tx.commit()?;
    }
    Ok(())
}

#[allow(dead_code)] // exposed for tooling and tests
pub fn latest() -> i64 {
    MIGRATIONS.last().map_or(0, |m| m.0)
}
