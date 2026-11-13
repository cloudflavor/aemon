# Aemon — Agent Instructions

This repository is developed on a **shared Mac daily-driver**. The Forgejo runner on it
(`ci-runner-macos`, labels `macos`/`tomis-ci`/`tomis-host`) also runs the **tomis iOS CI**,
whose native build+test lane takes 25–35 minutes. Every push/PR in this repo starts a
job on that same runner. Treat the runner as a scarce shared resource.

## CI etiquette (mandatory)

1. **Batch, do not iterate.** Do not push a fix-probe commit per idea. Reproduce
   locally where possible, combine probes into one commit, and prefer reading the
   failed run's logs over blind re-pushes. A push every ~90 seconds starves the
   other repo's long-running lane and its deadline (build-for-testing 1200 s).
2. **One open CI cycle at a time.** Wait for the current run to finish before the
   next push. If the runner is busy with a tomis native lane, queue behind it
   instead of interleaving.
3. **Never touch the runner infrastructure.**
   - Do not start, stop, restart, or re-register the Forgejo runner.
   - Do not run `brew services start forgejo-runner` (a second daemon breaks
     capacity-one assumptions and causes concurrent builds).
   - Do not delete or edit `~/.config/forgejo-runner/.runner` or
     `~/.config/forgejo-runner/config.yaml`.
   - Do not send SIGTERM/kickstart to the runner daemon while any job is running.
4. **Do not build Xcode/iOS targets here.** This repo is Rust + shell; keep CI in
   the portable/Linux lane (`tomis-ci` container, cross-compile with zig) so the
   `macos` label stays free for jobs that genuinely need it.
5. **The Mac is a daily driver.** No full-suite test loops, no long busy-wait
   polls, nothing that pins CPU for minutes at a time.

## Release pipeline gotchas (read before editing release.yml / scripts/)

`docs/CI-LINUX-CROSS.md` documents the load-bearing details of the linux
cross-build (zig wrappers), the runner's SIGPIPE-141 pipe hazard, the ELF
upload gate, asset-purge semantics, and retag hygiene. Several of those lines
look redundant but are not — they each encode a failed run.

## Runner layout (reference)

- One runner daemon: launchd service `arpa.home.ci-runner`, user `vicp`,
  config `~/.config/forgejo-runner/config.yaml`, registration
  `~/.config/forgejo-runner/.runner`, workdir parent
  `/Volumes/XcodeBuilds/vicp/RunnerMac` (external APFS volume).
- Capacity is 1. Forgejo `ios-native-ci.yml` relies on serialized native builds.
- Reachability: git.example.com = 198.51.100.10 (LAN). WireGuard peer 203.0.113.10
  via utun4; the WG gateway (203.0.113.1) serves split DNS that resolves
  git.example.com. Subnet export of 198.51.100.0/24 over WG is pending — if the
  Mac is off-LAN, long CI jobs may drop on connection changes; don't interpret
  that as a code failure.

For pre-checkout storage failures, read `docs/CI-STORAGE.md`. The version-controlled
mount helper and its offline CI tests live in `scripts/ci/`. Recover registered
external storage without formatting images, creating internal fallback directories,
or changing/restarting runner infrastructure.

## Service boundaries (documentation service)

- The populated corpus lives on the corpus host at `~/.local/share/aemon/aemon.db`
  (`~/.local/bin/aemon`), not on the Mac. Never create, copy, or ingest a local
  corpus on the Mac.
- Do not ingest conversations, goals, logs, or model decisions into the corpus.
- Keep queries free of credentials and confidential content.
