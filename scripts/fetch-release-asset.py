#!/usr/bin/env python3
"""Download one asset from the Forgejo release and prove it is the right file.

Usage: fetch-release-asset.py NAME SIZE DEST_DIR

The build job uploads these assets moments before the publish job reads them, and an
attachment URL 404s until storage settles. A re-upload also gets a new UUID, so a
stale URL never starts working: every attempt re-lists the release and resolves the
asset again.

Each body is checked against the size the release API reports, because a bad download
is an error page — Forgejo answers an unauthenticated request with 303 to /user/login,
and a missing asset with a short "Not Found" body.

Transport is curl, not urllib: the CI runner trusts the instance's CA through curl,
and the release lane must not depend on Python's own certificate store.

Environment: GITHUB_SERVER_URL, GITHUB_REPOSITORY, GITHUB_REF_NAME, TOKEN.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import time

# The build job uploads the assets seconds before this runs, and the instance serves
# the attachment through a cache that lags the upload: a fresh UUID can 404 for a
# while. Five attempts over ~90s covers the observed lag; the sizes make a wrong body
# impossible to accept, so trying longer is safe.
ATTEMPTS = 8
RETRY_DELAY = 15


def curl(url: str, token: str, dest: str) -> bool:
    """Fetch url to dest. No -L: the token is valid on this host only, and a redirect
    body would be saved as the artifact."""
    result = subprocess.run(
        ["curl", "--fail", "--silent", "--show-error", "--max-time", "300",
         "-H", f"Authorization: token {token}", "-o", dest, url],
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        print(f"curl {url}: {result.stderr.strip()}", file=sys.stderr)
    return result.returncode == 0


def resolve(release_json: str, name: str) -> str | None:
    try:
        with open(release_json, encoding="utf-8") as handle:
            release = json.load(handle)
    except (OSError, json.JSONDecodeError) as exc:
        print(f"cannot read the release listing: {exc}", file=sys.stderr)
        return None
    for asset in release.get("assets", []):
        if asset.get("name") == name:
            return asset.get("uuid")
    return None


def main() -> int:
    name, want, dest = sys.argv[1], int(sys.argv[2]), sys.argv[3]
    base = os.environ["GITHUB_SERVER_URL"].rstrip("/")
    api = f"{base}/api/v1/repos/{os.environ['GITHUB_REPOSITORY']}"
    tag = os.environ["GITHUB_REF_NAME"]
    token = os.environ["TOKEN"]

    last = "not listed yet"
    with tempfile.TemporaryDirectory() as tmp:
        listing = os.path.join(tmp, "release.json")
        body = os.path.join(tmp, name)
        for attempt in range(1, ATTEMPTS + 1):
            if not curl(f"{api}/releases/tags/{tag}", token, listing):
                last = "release listing failed"
            else:
                uuid = resolve(listing, name)
                if not uuid:
                    last = "asset not present in the release"
                else:
                    url = f"{base}/attachments/{uuid}"
                    if curl(url, token, body):
                        size = os.path.getsize(body)
                        if size == want:
                            os.replace(body, os.path.join(dest, name))
                            print(f"downloaded {name} ({size} bytes)")
                            return 0
                        last = f"{url} returned {size} bytes, release says {want}"
                    else:
                        last = f"{url} did not download"

            print(f"attempt {attempt}/{ATTEMPTS}: {name}: {last}", file=sys.stderr)
            if attempt < ATTEMPTS:
                time.sleep(RETRY_DELAY)

    print(f"error: could not download {name}: {last}", file=sys.stderr)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
