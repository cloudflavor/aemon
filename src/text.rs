//! HTML -> text -> chunks.
//!
//! Strategy: inject a marker before every `<h1>`..`<h4>` so that after
//! html2text flattening we still know where sections start. Chunks then break
//! on section boundaries first and on paragraph boundaries when a section is
//! bigger than the target size. That keeps every chunk semantically one topic,
//! which is what makes BM25 results usable as context.

pub const MARK: &str = "§§H§§";
pub const CODE_START: &str = "§§C§§";
pub const CODE_END: &str = "§§E§§";

/// Drop `<table>` blocks: in Texinfo/man-derived docsets these are concept
/// indexes, and html2text renders them as box-drawing art that costs tokens
/// and carries no prose.
pub fn strip_tables(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut i = 0usize;
    while i < html.len() {
        match lower[i..].find("<table") {
            Some(rel) => {
                let start = i + rel;
                out.push_str(&html[i..start]);
                match lower[start..].find("</table>") {
                    Some(end) => i = start + end + "</table>".len(),
                    // No closing tag: keep the text. Dropping the remainder is how an
                    // 89 KB page (numpy "Broadcasting") was reduced to two chunks.
                    None => {
                        out.push_str(&html[start..]);
                        break;
                    }
                }
            }
            None => {
                out.push_str(&html[i..]);
                break;
            }
        }
    }
    out
}

/// Insert `MARK` right after each opening section-anchor tag.
///
/// Covers `<h1>`..`<h6>` and `<dt>`: Sphinx/MkDocs/MDN pages use headings,
/// GNU Texinfo pages (the Bash/C/GCC docsets) use definition terms.
pub fn mark_headings(html: &str) -> String {
    let bytes = html.as_bytes();
    let lower = html.to_ascii_lowercase();
    let lb = lower.as_bytes();
    let mut out = String::with_capacity(html.len() + 64);
    let mut i = 0usize;

    while i < bytes.len() {
        let is_heading = lb[i] == b'<'
            && i + 2 < lb.len()
            && lb[i + 1] == b'h'
            && matches!(lb[i + 2], b'1'..=b'6')
            && (i + 3 >= lb.len()
                || matches!(lb[i + 3], b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/'));
        // `<dt` but not `<dt` + alnum (e.g. no such tag, but be safe)
        let is_dt = lb[i] == b'<'
            && i + 3 < lb.len()
            && lb[i + 1] == b'd'
            && lb[i + 2] == b't'
            && (i + 3 >= lb.len() || matches!(lb[i + 3], b'>' | b' ' | b'\t' | b'\n' | b'\r'));

        // `<pre>` blocks become fenced code; closing tags get the end marker
        let is_pre_open = lb[i] == b'<' && lb[i + 1..].starts_with(b"pre")
            && (i + 4 >= lb.len() || matches!(lb[i + 4], b'>' | b' ' | b'\t' | b'\n' | b'\r'));
        let is_pre_close = lb[i] == b'<' && lb[i + 1..].starts_with(b"/pre");

        if is_pre_close {
            out.push_str(CODE_END);
            i += 1;
            continue;
        }
        if is_heading || is_dt || is_pre_open {
            if let Some(end) = lower[i..].find('>') {
                let end = i + end + 1;
                out.push_str(&html[i..end]);
                out.push_str(if is_pre_open { CODE_START } else { MARK });
                i = end;
                continue;
            }
        }
        let ch_len = utf8_len(bytes[i]);
        out.push_str(&html[i..(i + ch_len).min(html.len())]);
        i += ch_len;
    }
    out
}

fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else if b >> 3 == 0b11110 {
        4
    } else {
        1
    }
}

/// Strip permalink/footnote artifacts from a heading: `6.6 Aliases[ ¶][6]` -> `6.6 Aliases`.
pub fn clean_title(s: &str) -> String {
    let mut t = s.trim().trim_end_matches('*').trim().to_string();
    loop {
        let trimmed = t.trim_end();
        if !trimmed.ends_with(']') {
            break;
        }
        let Some(i) = trimmed.rfind('[') else { break };
        let inner = &trimmed[i + 1..trimmed.len() - 1];
        let junk = (inner.chars().count() <= 6 && (!inner.contains(' ') || inner.trim() == "¶"))
            || inner.trim() == "¶";
        if !junk {
            break;
        }
        t = trimmed[..i].trim_end().trim_end_matches('*').trim_end().to_string();
    }
    t
}

/// Remove converter artifacts that carry no meaning and cost tokens:
/// texinfo permalinks, nbsp, heading rule lines (`###`), markdown link
/// *reference* debris (`[Listing 10-18][4]`, `[34]: https://...`).
pub fn clean_noise(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && trimmed.chars().all(|c| c == '#') {
            continue;
        }
        if is_ref_definition(trimmed) {
            continue;
        }
        out.push_str(&strip_ref_links(line));
        out.push('\n');
    }
    out.replace("[ \u{a0}¶]", "")
        .replace("[ ¶]", "")
        .replace("[¶]", "")
        .replace('\u{a0}', " ")
}

/// `[34]: https://example.com` — the definition half of a reference link.
fn is_ref_definition(line: &str) -> bool {
    let Some(rest) = line.strip_prefix('[') else { return false };
    let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
    digits > 0 && rest[digits..].starts_with("]:")
}

/// `[Listing 10-18][4]` -> `Listing 10-18` (keeps the label, drops the ref).
fn strip_ref_links(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(close) = line[i..].find(']').map(|off| i + off) {
                // `[..]` immediately followed by `[digits]`?
                let after = close + 1;
                if bytes.get(after) == Some(&b'[') {
                    if let Some(close2) = line[after..].find(']').map(|off| after + off) {
                        let inner = &line[after + 1..close2];
                        if !inner.is_empty() && inner.chars().all(|c| c.is_ascii_digit()) {
                            out.push_str(&line[i + 1..close]);
                            i = close2 + 1;
                            continue;
                        }
                    }
                }
            }
        }
        let ch_len = utf8_len(bytes[i]);
        out.push_str(&line[i..(i + ch_len).min(line.len())]);
        i += ch_len;
    }
    out
}

/// A chunk of searchable text with the heading it belongs to.
#[derive(Debug)]
pub struct Chunk {
    pub heading: String,
    pub body: String,
}

/// Split flattened text into section-scoped chunks of at most ~`target` chars.
/// `fallback` labels chunks that sit before any marker (or on pages that have
/// no section anchors at all).
pub fn chunk(text: &str, target: usize, fallback: &str) -> Vec<Chunk> {
    let target = target.max(400);
    // Some generated HTML has an unclosed <pre>; without caps the whole page would
    // become one chunk inside an open fence (seen: 1.2 MB). Force a split instead.
    const CODE_CAP: usize = 4000;
    const HARD_CAP: usize = 6000;
    let fallback = if fallback.is_empty() { "overview" } else { fallback };
    let mut out: Vec<Chunk> = Vec::new();
    let mut heading = fallback.to_string();
    let mut buf = String::new();
    let mut in_code = false;

    macro_rules! flush {
        () => {{
            let body = buf.trim();
            if body.chars().count() >= 24 {
                out.push(Chunk {
                    heading: if heading.is_empty() {
                        "overview".to_string()
                    } else {
                        heading.clone()
                    },
                    body: body.to_string(),
                });
            }
            buf.clear();
        }};
    }

    for raw in text.lines() {
        let line = raw.trim_end();
        let has_code = line.contains(CODE_START) || line.contains(CODE_END);
        let has_head = line.contains(MARK);

        if has_code || has_head {
            // Walk the line marker by marker: content before a marker belongs to
            // whatever is open (prose or code fence), the marker switches mode.
            let mut rest = line;
            while !rest.is_empty() {
                let next = [CODE_START, CODE_END, MARK]
                    .iter()
                    .filter_map(|m| rest.find(m).map(|i| (i, *m)))
                    .min_by_key(|(i, _)| *i);
                let Some((idx, marker)) = next else {
                    push_text(&mut buf, &rest, in_code);
                    break;
                };
                push_text(&mut buf, &rest[..idx], in_code);
                match marker {
                    m if m == CODE_START => {
                        if !in_code {
                            end_paragraph(&mut buf);
                            buf.push_str("```\n");
                            in_code = true;
                        }
                    }
                    m if m == CODE_END => {
                        if in_code {
                            buf.push_str("```\n");
                            in_code = false;
                        }
                    }
                    _ => {
                        // heading: flush (unless we are inside code, which cannot
                        // contain headings anyway)
                        if !in_code {
                            flush!();
                            let after = &rest[idx + MARK.len()..];
                            let h = clean_title(after);
                            heading = if h.is_empty() {
                                fallback.to_string()
                            } else {
                                h
                            };
                            rest = "";
                            continue;
                        }
                    }
                }
                rest = &rest[idx + marker.len()..];
            }
            if in_code && buf.chars().count() >= CODE_CAP {
                buf.push_str("```\n");
                in_code = false;
                flush!();
            } else if !in_code && buf.chars().count() >= target {
                flush!();
            }
            continue;
        }

        if line.trim().is_empty() {
            if !buf.is_empty() && !buf.ends_with("\n\n") {
                buf.push('\n');
            }
            continue;
        }
        push_text(&mut buf, line, in_code);
        // Never split inside a normal fenced block (a code example must stay whole),
        // but never let a runaway block swallow the page either.
        if in_code && buf.chars().count() >= CODE_CAP {
            buf.push_str("```\n");
            in_code = false;
            flush!();
        } else if !in_code && buf.chars().count() >= target {
            flush!();
        } else if buf.chars().count() >= HARD_CAP {
            flush!();
        }
    }
    if in_code {
        buf.push_str("```\n");
    }
    if heading.is_empty() {
        heading = fallback.to_string();
    }
    flush!();
    out
}

/// Append a line: prose is re-indented, code keeps its original indentation.
fn push_text(buf: &mut String, text: &str, in_code: bool) {
    if text.trim().is_empty() {
        return;
    }
    if in_code {
        buf.push_str(text);
    } else {
        let t = text.trim_start();
        if t.is_empty() {
            return;
        }
        if !buf.is_empty() && buf.ends_with('\n') {
            // keep simple: no extra blank lines
        }
        buf.push_str(t);
    }
    buf.push('\n');
}

fn end_paragraph(buf: &mut String) {
    if !buf.is_empty() && !buf.ends_with("\n\n") {
        buf.push('\n');
    }
}

/// Collapse runs of whitespace inside a line (titles, one-line summaries).
pub fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_headings() {
        let h = "<h2 class=\"x\">Getting Started</h2><p>hi</p>";
        assert_eq!(
            mark_headings(h),
            format!("<h2 class=\"x\">{MARK}Getting Started</h2><p>hi</p>")
        );
        let dt = "<dt id=\"alias\">alias</dt><dd>define</dd>";
        assert_eq!(mark_headings(dt), format!("<dt id=\"alias\">{MARK}alias</dt><dd>define</dd>"));
    }

    #[test]
    fn strips_converter_noise() {
        let noisy = "###\nUse [\u{60}select_related()[\u{60}][35] and [prefetch][36].\n[34]: https://x.y/z\n";
        let clean = clean_noise(noisy);
        assert!(!clean.contains("###"), "{clean}");
        assert!(!clean.contains("[35]"), "{clean}");
        assert!(!clean.contains("[34]:"), "{clean}");
        assert!(clean.contains("select_related"), "{clean}");
    }

    #[test]
    fn drops_tables() {
        let h = "<p>a</p><table><tr><td>junk</td></tr></table><p>b</p>";
        assert_eq!(strip_tables(h), "<p>a</p><p>b</p>");
    }

    #[test]
    fn keeps_text_after_an_unclosed_table() {
        let h = "<p>a</p><table><tr><td>junk</td></tr><p>important</p>";
        let out = strip_tables(h);
        assert!(out.contains("important"), "{out}");
    }

    #[test]
    fn splits_on_headings() {
        let t = format!(
            "{MARK}One\nalpha beta gamma delta epsilon zeta eta theta iota kappa\n{MARK}Two\ngamma delta lambda mu nu xi omicron pi rho sigma tau"
        );
        let c = chunk(&t, 400, "page");
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].heading, "One");
        assert!(c[1].body.contains("gamma"));
    }

    #[test]
    fn cleans_titles() {
        assert_eq!(clean_title("6.6 Aliases[ ¶][6]"), "6.6 Aliases");
        assert_eq!(clean_title("`builtin`[ ¶][8]*"), "`builtin`");
        assert_eq!(clean_title("3.7.4 Environment[ ¶][6]"), "3.7.4 Environment");
        assert_eq!(clean_title("Getting Started"), "Getting Started");
    }

    #[test]
    fn falls_back_to_page_title() {
        let t = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu";
        let c = chunk(t, 400, "Bash Builtins");
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].heading, "Bash Builtins");
    }
}

#[cfg(test)]
mod fence_tests {
    use super::*;

    #[test]
    fn wraps_pre_blocks_in_fences_and_keeps_code_whole() {
        let html = r#"<h2>Snippet</h2><p>Write:</p><pre><code>let x = 1;
let y = 2;
</code></pre><p>Done.</p>"#;
        let marked = mark_headings(html);
        assert!(marked.contains(CODE_START), "{marked}");
        assert!(marked.contains(CODE_END), "{marked}");
    }
}
