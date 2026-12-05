#!/usr/bin/env python3
"""Render the published subset of docs/ into the website's documentation JSON.

The site repository consumes one file per product:

    { "repository", "revision", "notice",
      "documents": [ { "slug", "title", "summary", "sourcePath", "markdown" } ] }

Titles come from each page's `# heading`, summaries from the first paragraph after it,
so nothing is duplicated by hand and the two cannot drift. Links are checked: a
published page may only link to another published page, an anchor on one, or an
absolute URL. Repository-internal notes (ci-*.md) are never published, so linking them
from a published page is an error rather than a 404 on the website.

The `revision` in the output must be a commit that exists on the *public* repository:
the mirror re-scrubs history on every push, so local SHAs are rewritten and a source
link built from one 404s. The script resolves the public head by tree hash — the
content is identical even when the commit id is not — and refuses to emit a revision
that cannot be verified unless --local-revision is passed (offline use).

Usage:
    python3 scripts/site-docs.py                     # JSON to stdout
    python3 scripts/site-docs.py --out aemon.json    # JSON to a file
    python3 scripts/site-docs.py --check             # validate links, print nothing
    python3 scripts/site-docs.py --catalog-js FILE   # rewrite the site's catalogue.js
"""
from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DOCS = ROOT / "docs"

# slug -> source file. `index` is the site's landing document.
PUBLISHED = {
    "index": "overview.md",
    "install": "install.md",
    "retrieval": "retrieval.md",
    "ingestion": "ingestion.md",
    "crawling": "crawling.md",
    "schema": "schema.md",
    "providers": "providers.md",
    "json-api": "json-api.md",
}

REPOSITORY = "https://github.com/cloudflavor/aemon"
# Tree hash of docs/ at HEAD; the mirror keeps the same trees, only commit ids change.
API = "https://api.github.com/repos/cloudflavor/aemon"
NOTICE = (
    "Generated from the Aemon repository documentation by scripts/site-docs.py. "
    "Edit docs/ in that repository, not this file."
)

SUMMARY_LIMIT = 220


def resolve_public_revision() -> str | None:
    """Commit on the public mirror whose docs/ tree matches this checkout.

    The mirror rewrite preserves trees, so matching on the tree hash identifies the
    commit that contains exactly these files without trusting either repository's
    commit ids. Two API calls: the mirror head, then its docs entry.
    """
    local_tree = git("rev-parse", "HEAD:docs")
    try:
        head = subprocess.run(
            ["gh", "api", f"{API}/commits/main", "--jq", ".sha"],
            check=True, capture_output=True, text=True,
        ).stdout.strip()
        if not head:
            return None
        # The tree hash of docs/ at that commit (`/contents/docs` returns a listing,
        # not a tree, so ask the git API directly).
        entry = subprocess.run(
            ["gh", "api", f"{API}/git/trees/{head}:docs", "--jq", ".sha"],
            check=True, capture_output=True, text=True,
        ).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return None
    return head if entry == local_tree else None


def resolve_release() -> dict | None:
    """Latest published release and the artifacts it actually carries.

    The website install section is rendered from this, never from a version typed
    into the page: a hardcoded tag goes stale the moment the next release ships,
    and nothing fails when it does. Reading the release makes the page match the
    assets that exist.

    Returns None when the network or the API is unavailable, so an offline run
    still emits documentation; the site then keeps its previous release block.
    """
    try:
        raw = subprocess.run(
            ["gh", "api", f"{API}/releases/latest", "--jq",
             '{tag: .tag_name, assets: [.assets[] | {name, size, url: .browser_download_url}]}'],
            check=True, capture_output=True, text=True,
        ).stdout
    except (OSError, subprocess.CalledProcessError):
        return None
    try:
        release = json.loads(raw)
    except json.JSONDecodeError:
        return None
    tag = (release.get("tag") or "").lstrip("v")
    if not tag or not release.get("assets"):
        return None
    return {"version": tag, "assets": release["assets"]}


def git(*args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(ROOT), *args], check=True, capture_output=True, text=True
    ).stdout.strip()


def split_title(markdown: str) -> tuple[str, str]:
    """Return (title, body).

    The body keeps the `# ` heading: every published page must render exactly one
    `<h1>` (the site build asserts it), and the site takes the page title from the
    same heading it renders.
    """
    for line in markdown.splitlines():
        if line.startswith("# "):
            return line[2:].strip(), markdown
    raise SystemExit(f"{markdown[:40]!r}: no '# ' heading to use as a title")


def first_paragraph(body: str) -> str:
    """First prose paragraph, excluding headings, code fences and tables."""
    block: list[str] = []
    fence = False
    for line in body.splitlines():
        stripped = line.strip()
        if stripped.startswith("```"):
            fence = not fence
            if block:
                break
            continue
        if fence:
            continue
        if not stripped:
            if block:
                break
            continue
        if stripped.startswith(("#", "|", "<!--")):
            if block:
                break
            continue
        block.append(stripped)
    text = " ".join(block)
    text = re.sub(r"\[([^\]]+)\]\([^)]+\)", r"\1", text)
    # Code spans and emphasis are markup; underscores and asterisks inside identifiers
    # (`user_version`, `0002_*.sql`) are content, so only paired emphasis is removed.
    text = re.sub(r"\*\*(.+?)\*\*", r"\1", text)
    text = re.sub(r"(?<![\w*])\*([^*]+)\*(?![\w*])", r"\1", text)
    text = text.replace("`", "")
    text = re.sub(r"\s+", " ", text).strip()
    if len(text) > SUMMARY_LIMIT:
        cut = text[:SUMMARY_LIMIT]
        stop = max(cut.rfind(". "), cut.rfind("; "))
        text = (cut[: stop + 1] if stop > 80 else cut.rsplit(" ", 1)[0] + "…")
    # A description that stops at a colon (the paragraph introduced a table) or has no
    # terminal punctuation reads like a truncated fragment in a meta tag.
    text = text.rstrip(":").rstrip()
    if text and text[-1] not in ".!?…":
        text += "."
    return text


def count_h1(markdown: str) -> int:
    """Top-level headings outside fenced code (a `# comment` in a shell block is not one).

    The site build asserts exactly one `<h1>` per page, so this is a release gate:
    a second one fails here instead of after a deploy.
    """
    fence = False
    count = 0
    for line in markdown.splitlines():
        if line.lstrip().startswith("```"):
            fence = not fence
            continue
        if not fence and line.startswith("# "):
            count += 1
    return count


LINK = re.compile(r"\[[^\]]*\]\(([^)]+)\)")
ABSOLUTE = re.compile(r"^(https?:|mailto:|#)")


def check_links(slug: str, markdown: str, origin: Path) -> list[str]:
    problems: list[str] = []
    for target in LINK.findall(markdown):
        target = target.split(" ", 1)[0]  # drop a link title
        if ABSOLUTE.match(target):
            continue
        path = target.split("#", 1)[0]
        if not path:
            continue  # anchor on this page
        if path.startswith("/"):
            problems.append(f"{slug}: absolute site path {target!r} is not rewritten")
            continue
        resolved = (origin / path).resolve()
        if DOCS not in resolved.parents:
            problems.append(f"{slug}: {target!r} escapes docs/")
            continue
        published = {name for name in PUBLISHED.values()}
        if resolved.name not in published:
            problems.append(
                f"{slug}: {target!r} points at {resolved.name}, which is not published"
            )
    return problems


CATALOGUE_MARK = '"product": "aemon"'


def write_catalogue(path: Path, documents: list[dict]) -> None:
    """Replace the aemon entries of the site's catalogue with this run's documents.

    The catalogue holds title and summary for every product so the client bundle never
    sees Markdown. Deriving the aemon block here keeps a page's title in exactly one
    place: the `# heading` of the source document.
    """
    entries = ",\n".join(
        "  {\n    \"product\": \"aemon\",\n"
        f"    \"slug\": {json.dumps(d['slug'])},\n"
        f"    \"title\": {json.dumps(d['title'])},\n"
        f"    \"summary\": {json.dumps(d['summary'], ensure_ascii=False)}\n"
        "  }"
        for d in documents
    )
    text = path.read_text(encoding="utf-8")
    if CATALOGUE_MARK not in text:
        raise SystemExit(f"{path}: no aemon entries to replace")
    # The aemon entries are one contiguous run; cut from the opening "{" of the first
    # of them to the "]" that closes the array, and splice a fresh run in between.
    marker = text.index(CATALOGUE_MARK)
    start = text.rindex("  {", 0, marker)
    end = text.index("\n];", marker)
    path.write_text(text[:start] + entries + text[end:], encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, help="write JSON here instead of stdout")
    parser.add_argument("--check", action="store_true", help="validate links only")
    parser.add_argument(
        "--local-revision",
        action="store_true",
        help="emit HEAD even when it cannot be verified on the public mirror (offline)",
    )
    parser.add_argument(
        "--catalog-js",
        type=Path,
        metavar="FILE",
        help="rewrite the aemon block of the website's src/lib/docs/catalog.js",
    )
    args = parser.parse_args()

    documents = []
    problems: list[str] = []
    for slug, name in PUBLISHED.items():
        path = DOCS / name
        if not path.exists():
            raise SystemExit(f"missing published page: docs/{name}")
        markdown = path.read_text(encoding="utf-8")
        title, body = split_title(markdown)
        if count_h1(markdown) != 1:
            problems.append(
                f"{slug}: docs/{name} has {count_h1(markdown)} '# ' headings; "
                "a published page must have exactly one"
            )
        problems += check_links(slug, markdown, path.parent)
        documents.append(
            {
                "slug": slug,
                "title": title,
                "summary": first_paragraph(body),
                "sourcePath": f"docs/{name}",
                "markdown": body,
            }
        )

    if problems:
        for problem in problems:
            print(f"error: {problem}", file=sys.stderr)
        return 1
    if args.check:
        return 0

    if args.local_revision:
        revision = git("rev-parse", "HEAD")
        print("warning: using the local commit; verify it exists on the mirror",
              file=sys.stderr)
    else:
        revision = resolve_public_revision()
        if not revision:
            print(
                "error: no commit on the public mirror has this docs/ tree. Push to "
                "main and wait for the mirror workflow, or pass --local-revision.",
                file=sys.stderr,
            )
            return 1

    payload = {
        "repository": REPOSITORY,
        "revision": revision,
        "notice": NOTICE,
        "documents": documents,
    }
    release = resolve_release()
    if release:
        payload["release"] = release
    else:
        print("warning: no release metadata; the site keeps its previous block",
              file=sys.stderr)
    if args.catalog_js:
        write_catalogue(args.catalog_js, documents)

    text = json.dumps(payload, indent=2, ensure_ascii=False) + "\n"
    if args.out:
        args.out.write_text(text, encoding="utf-8")
    else:
        sys.stdout.write(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
