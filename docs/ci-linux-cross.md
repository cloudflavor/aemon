# Linux cross-build (release.yml `build-linux`)

The linux-gnu artifacts (`x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`)
are cross-compiled with **zig as the cross toolchain**, on the portable `tomis-ci` Linux
container rather than the macOS runner: the linux lane has no reason to wait for a
machine that is often asleep, and a tag pushed while it is offline still publishes. The
image ships no zig, so the job downloads the pinned release and verifies it against the
SHA-256 published on ziglang.org.

This configuration is load-bearing; each bullet below was a real failure mode in the
v0.3.0 iteration. Do not "simplify" it back.

## Working recipe (release.yml)

1. **CC/CXX/ASM wrapper** (`$HOME/aemon-ci-zigcc-<arch>.sh`, one per arch): strips
   rustc's `--target=<arch>-unknown-linux-gnu` and injects zig's own triple
   `<arch>-linux-gnu.2.17`. The same recipe serves `x86_64` and `aarch64`; both are
   produced by one `build_gnu` shell function in the job. Zig rejects rust target triples
   (`UnknownOperatingSystem`). Args are re-quoted and replayed with `eval` — a
   bare `$filtered` expansion word-splits quoted args like `-I zstd/lib/` into
   bogus filenames ("no such file or directory: \"-I\"").
2. **Linker** (`$HOME/aemon-ci-ziglink.sh`): must keep rustc's linker args and
   link with plain `zig cc` against **dynamic** glibc. Do NOT add `-static`,
   `-nostdlib`, or force `+crt-static`: rustc's self-contained musl/glibc
   startup objects then collide with zig's (`duplicate symbol: _start/_start_c`).
3. **glibc ≥ 2.17 floor** via the `.2.17` version suffix — keeps the binary
   usable on old enterprise distros.
4. **`--jobs 2`, and no sccache.** Two container constraints, both found by a failed
   release: the image exports `RUSTC_WRAPPER=sccache` and cc-rs propagates it to every C
   compilation, where sccache's server cannot start (`thread constructor failed:
   Resource temporarily unavailable`); and the container allows 2048 processes, which
   parallel zstd translation units each spawning a zig helper exhaust (`unable to
   spawn ...: SystemResources`). The Rust recipe is unchanged — only the parallelism is
   capped.

## The runner kills pipes (SIGPIPE / exit 141)

The host executor's step-log pipe closes early; any `cmd | head`, `$(ls | sed |
paste)`, or `tar -xzOf ... | od` in a script can die with **exit 141** far from
the offending line. Symptom: the job fails right after the last echoed line,
with no error text.

Rules for `scripts/release-assets.sh` and any CI-called script:
- No pipes whose downstream reads only part of the upstream output (`head`,
  slicing). Capture whole outputs into variables/files first.
- Prefer python one-liners reading files over shell pipelines.
- When a step dies with 141, suspect command substitution, not the last log
  line. An `ERR` trap printing `$LINENO` located it instantly (`trap 'echo
  "FATAL: line $LINENO (exit $?)"' ERR`).

## ELF gate before upload

The linux job cross-compiles on macOS; a silent fallback would label Mach-O as
linux-gnu. `release-assets.sh` extracts each linux tarball's payload and reads it with
python — not `od | head` (see pipe rule) — checking both the ELF magic (`7f454c46`) and
`e_machine` (offset 18: 62 = x86_64, 183 = aarch64), so an x86_64 build cannot be
uploaded under an aarch64 name. A mismatch fails the job before any asset is uploaded.

## Asset purge semantics

Each build job purges **only its own platform's** assets from the shared
release, then re-uploads. Never purge all assets: the two jobs finish at
different times and the last writer would win with a partial set. Deletion uses
`/releases/{id}/assets/{id}` (the bare `/releases/assets/{id}` 404s) and falls
back to the workflow token; a long-lived owner token in `~/.aemon-release-token`
on the runner is needed to delete assets created by *other* runs.

## Changelog generation (`scripts/changelog.sh`)

- Find the newest **ancestor** tag of HEAD (`git merge-base --is-ancestor`), not
  "previous tag" by name or date; skip self-references (peeled SHA == HEAD).
- Deepen shallow runner checkouts before computing ranges.
- Commit subjects go through a temp file, never a pipe/heredoc stdin (the v0.3.0
  body was empty for exactly this reason).

## Retry an existing release without moving its tag

The release workflow accepts manual inputs `tag` (an existing tag) and `platform`
(`all`, `macos`, or `linux`). Run the current workflow from `main` while checking
out the immutable tagged source. For a failed macOS publish after Linux succeeded:

```sh
tea actions workflows dispatch release.yml --repo cloudflavor/aemon \
  --ref main --input tag=v0.4.0 --input platform=macos
```

Only retry the failed platform; this avoids replacing successful assets from the
other job. `publish-github` is gated on `!cancelled()` and not on both build jobs
succeeding, precisely so that a single-platform retry still publishes its assets. The selected tag is passed to artifact naming and publication scripts.
The macOS binary's version check uses `--remote local` so a runner owner's default
remote cannot redirect it or require remote credentials. Never weaken HTTP auth or
change the owner's client configuration to make a packaging check pass.

## Retag hygiene

Force-moving `v0.3.0` re-runs the release and duplicates everything. After a
successful retag: delete stale rc/alpha **tags** (`git push origin --delete
refs/tags/...`) and their **releases** via the API; keep exactly one release
with eight assets (4 tarballs + 4 per-platform checksum files) on Forgejo, and the
same eight mirrored on GitHub.
