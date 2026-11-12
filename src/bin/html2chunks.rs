//! Dev tool: `cargo run --bin html2chunks -- page.html` prints how a page is chunked.
use std::io::Read;

// The shared text module has more surface than this dev tool uses.
#[allow(dead_code)]
#[path = "../text.rs"]
mod text;

fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).expect("usage: html2chunks <file.html>");
    let mut html = String::new();
    std::fs::File::open(&path)?.read_to_string(&mut html)?;
    let stripped = text::strip_tables(&html);
    eprintln!(
        "html {} chars -> after table strip {} chars",
        html.chars().count(),
        stripped.chars().count()
    );
    let marked = text::mark_headings(&stripped);
    let flat = html2text::from_read(marked.as_bytes(), 100).unwrap_or_default();
    eprintln!("flattened {} chars", flat.chars().count());
    let chunks = text::chunk(&text::clean_noise(&flat), 1400, "page");
    eprintln!("{} chunks", chunks.len());
    for c in &chunks {
        println!("--- [{}] {} chars\n{}", c.heading, c.body.chars().count(),
                 c.body.chars().take(160).collect::<String>());
    }
    Ok(())
}
