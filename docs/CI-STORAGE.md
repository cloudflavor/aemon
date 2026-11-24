# External build-storage recovery on macOS

## Failure and cause

Aemon run 311 failed before checkout with
`mkdir /Volumes/XcodeBuilds/<user>: permission denied`. Workflow steps cannot fix a
workspace that the host executor cannot create.

The registered external disk image remained attached after its backing drive
was reconnected, but its filesystem was unmounted. The stale device reported
`failed to read container superblock`. A clean, unforced detach and reattach
recovered the existing volume and data; neither formatting nor a new volume
was required. The old mount helper also refused the deliberately execute-only
safety directory left at `/Volumes/XcodeBuilds`.

## Permanent helper

`scripts/ci/mount-xcode-storage.py` is the version-controlled copy of the host
mount helper. It:

- Serializes manual and launchd callers with a bounded lock wait.
- Accepts only an empty, user-owned, non-writable safety mountpoint. Inspection
  pins the directory with a macOS search/event-only descriptor, adds read permission
  temporarily (never write), and restores mode through that descriptor. If a mount
  replaces the path meanwhile, the new volume root's permissions remain untouched.
- Tries mounting an already-attached registered volume first. If that fails,
  reattaches only its exact registered image, with no forced detach. Images
  mounted elsewhere or becoming mounted during recovery are left untouched.
- Verifies the physical external drive UUID, the APFS volume UUID, its exact
  mountpoint and writable state, and the image's location on that drive.
- Bounds recovery commands and never recreates images, deletes data, or makes
  an internal-disk fallback. Creation remains explicit via the existing
  `--init` operator command, which refuses existing images and registrations.

Missing drives and actual filesystem damage still fail closed. Repairing
storage does not make it safe to unplug an active build drive.

## Installation

After CI passes, run:

```sh
bash scripts/ci/install-storage-helper.sh
```

Installer atomically replaces `~/.local/bin/mount-xcode-storage`, backs up the
previous version in `~/Library/Application Support/XcodeStorage/Backups/`, and
leaves registration, runner configuration and runner daemons unchanged. No sudo
or runner restart is required. Existing `io.cloudflavor.xcode-storage` LaunchAgent
uses the new helper on its next invocation: login, mount events, or its 60-second
interval. Do not stop or restart runners to deploy this helper.

## Validation and diagnostics

PR and main CI run `python3 scripts/ci/test_mount_xcode_storage.py` before the
existing Rust build, Clippy and test gates. Eighteen offline mocked tests cover
recovery, mount races, idempotence, UUID checks, locking and data-preservation
refusals. They never execute real disk commands. Do not unmount active storage to
exercise these tests or run application tests locally.

Inspect real storage with `mount`, `diskutil info /Volumes/XcodeBuilds`, and
`hdiutil info`. Mountpoint must be the registered writable APFS volume, not a
plain directory. Preserve external symlinks and all image data; do not format,
force-detach, or delete a failed image as a workaround.
