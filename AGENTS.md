# Aemon — Agent Instructions

This repository shares CI capacity with other workloads on the same self-hosted
runners. Every push or PR starts a job there; treat the runners as a scarce,
shared resource.

## CI etiquette (mandatory)

1. **Batch, do not iterate.** Do not push a fix-probe commit per idea. Reproduce
   locally where possible, combine probes into one commit, and prefer reading the
   failed run's logs over blind re-pushes.
2. **One open CI cycle at a time.** Wait for the current run to finish before the
   next push. If a runner is busy with a long lane from another repository, queue
   behind it instead of interleaving.
3. **Never touch the runner infrastructure.** Do not start, stop, restart, or
   re-register runners; do not edit runner config or registration files; do not
   signal runner daemons while any job is running.
4. **Keep CI in the portable lane.** This repo is Rust + shell; builds cross-compile
   with zig in a Linux container so a macOS runner label stays free for jobs that
   genuinely need it.
5. **Runners may be daily-driver machines.** No full-suite test loops, no long
   busy-wait polls, nothing that pins CPU for minutes at a time.

## Release pipeline gotchas (read before editing release.yml / scripts/)

`docs/CI-LINUX-CROSS.md` documents the load-bearing details of the Linux
cross-build (zig wrappers), the runner's SIGPIPE-141 pipe hazard, the ELF
upload gate, asset-purge semantics, and retag hygiene. Several of those lines
look redundant but are not — they each encode a failed run. For pre-checkout
storage failures on macOS external volumes, read `docs/CI-STORAGE.md`; the
mount helper and its offline CI tests live in `scripts/ci/`.

## Service boundaries (documentation service)

- The populated corpus is deployment-specific and lives outside this checkout;
  never create, copy, or ingest a local corpus on a CI runner.
- Do not ingest conversations, goals, logs, or model decisions into the corpus.
- Keep queries free of credentials and confidential content.
