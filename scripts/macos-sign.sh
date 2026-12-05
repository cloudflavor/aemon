#!/usr/bin/env bash
# Sign, package, notarize and staple one macOS build of aemon.
#
# Usage: macos-sign.sh <binary> <dist-dir> <tag> <triple>
#
# Notarization needs a "Developer ID Application" identity. An "Apple
# Development" or "iPhone Distribution" certificate cannot sign a binary for
# distribution: Gatekeeper rejects both, so the artifact would look signed and
# still be killed on download. When no identity is configured (or only those
# wrong types are present) this script falls back to ad-hoc signing and says so
# loudly, which keeps the release shippable before the cert exists.
#
# Environment:
#   AEMON_CODESIGN_IDENTITY   e.g. "Developer ID Application: Cloudflavor GmbH (22F3A86YW4)"
#                             or a SHA-1. Unset/empty => ad-hoc fallback.
#   AEMON_P12                 path to a .p12 holding the identity + private key
#   AEMON_P12_BASE64          same, base64 (CI secret); used when AEMON_P12 is unset
#   AEMON_P12_PASSWORD        password for that .p12
#   AEMON_AC_KEY_PATH         App Store Connect API key (.p8)
#   AEMON_AC_KEY_ID           its Key ID, e.g. 5D99C22SY8
#   AEMON_AC_ISSUER          the account's Issuer UUID
#   AEMON_NOTARY_PROFILE      alternative: a `notarytool store-credentials` profile
#
# Exit codes: 0 ok (signed+notarized, or ad-hoc fallback), 1 failure.
set -euo pipefail
trap 'echo "FATAL: macos-sign.sh line $LINENO (exit $?)" >&2' ERR

bin="${1:?binary}"
dist="${2:?dist dir}"
tag="${3:?tag}"
triple="${4:?triple}"

say() { printf '%s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[ -f "$bin" ] || die "no binary at $bin"
mkdir -p "$dist"

# ---------------------------------------------------------------- identity ---
# Only a Developer ID identity can be notarized for distribution.
identity="${AEMON_CODESIGN_IDENTITY:-}"
is_developer_id() {
  case "$1" in
    "Developer ID Application"*) return 0 ;;
    *) return 1 ;;
  esac
}

if [ -n "$identity" ] && ! is_developer_id "$identity"; then
  say "WARNING: '$identity' is not a Developer ID Application identity."
  say "         Apple Development / iPhone Distribution certs cannot be notarized;"
  say "         ignoring it and using the ad-hoc fallback."
  identity=""
fi

keychain=""
cleanup() {
  if [ -n "$keychain" ] && [ -f "$keychain" ]; then
    security delete-keychain "$keychain" >/dev/null 2>&1 || true
  fi
  if [ -n "${p12_tmp:-}" ] && [ -f "$p12_tmp" ]; then
    rm -f "$p12_tmp"
  fi
  if [ -n "${stagedir:-}" ] && [ -d "$stagedir" ]; then
    rm -rf "$stagedir"
  fi
}
trap cleanup EXIT

import_identity() {
  local p12=""
  if [ -n "${AEMON_P12:-}" ]; then
    p12="$AEMON_P12"
  elif [ -n "${AEMON_P12_BASE64:-}" ]; then
    # `security import` infers the container format from the file EXTENSION:
    # a valid PKCS#12 with no ".p12" suffix fails with "Unknown format in
    # import". mktemp gives no suffix, so name the file explicitly.
    p12_tmp="$(mktemp -t aemon-signing).p12"
    # macOS `base64` spells decoding -D (or -d -i); GNU accepts --decode. Try
    # each and refuse an empty/short result instead of importing a truncated key.
    printf '%s' "$AEMON_P12_BASE64" > "$p12_tmp.b64"
    if ! { base64 -D -i "$p12_tmp.b64" > "$p12_tmp" 2>/dev/null \
           || base64 --decode "$p12_tmp.b64" > "$p12_tmp" 2>/dev/null; }; then
      rm -f "${p12_tmp:-}.b64" "${p12_tmp:-}"
      die "could not base64-decode AEMON_P12_BASE64"
    fi
    rm -f "${p12_tmp}.b64"
    [ -s "$p12_tmp" ] || die "AEMON_P12_BASE64 decoded to an empty file"
    chmod 600 "$p12_tmp"
    p12="$p12_tmp"
  fi
  [ -n "$p12" ] || return 0
  [ -f "$p12" ] || die "no .p12 at $p12"

  keychain="$(mktemp -u)/aemon-signing.keychain-db"
  mkdir -p "$(dirname "$keychain")"
  security create-keychain -p "" "$keychain"
  security set-keychain-settings -lut 1800 "$keychain"
  security unlock-keychain -p "" "$keychain"
  # -A would let any process use the key; the partition list keeps the ACL to
  # the signing tools without disabling it.
  security import "$p12" -k "$keychain" -P "${AEMON_P12_PASSWORD:-}" \
    -T /usr/bin/codesign -T /usr/bin/security >/dev/null
  security set-key-partition-list -S apple-tool:,apple:,codesign: \
    -s -k "" "$keychain" >/dev/null
  security list-keychains -d user -s "$keychain" $(security list-keychains -d user | tr -d '"')
  say "imported identity from $(basename "$p12")"
}

sign_binary() {
  local target="$1"
  if [ -z "$identity" ]; then
    # Ad-hoc: runs locally, but Gatekeeper kills it once quarantine is set.
    codesign --force --sign - "$target" </dev/null
    say "ad-hoc signed $(basename "$target") (NOT notarizable)"
    return 0
  fi
  # --options runtime is mandatory for notarization; without the hardened
  # runtime notarytool accepts the upload and then rejects the submission.
  codesign --force --timestamp --options runtime \
    --sign "$identity" "$target" </dev/null
  codesign --verify --strict --verbose=2 "$target" 2>&1 | sed 's/^/  /'
  say "signed $(basename "$target") with ${identity}"
}

# ------------------------------------------------------------------- dmg ----
# stapler only accepts UDIF images, bundles and flat packages — a .tar.gz
# cannot carry a ticket, so the notarized artifact is a DMG.
make_dmg() {
  local stagedir="$1" out="$2" attempt rc
  rm -f "$out"
  # hdiutil fails intermittently ("resource busy") when a previous image is
  # still detaching; it succeeded 3/3 on retry, so retry rather than fail a
  # release on a transient mount-table race.
  for attempt in 1 2 3; do
    rc=0
    hdiutil create -quiet -volname "aemon ${tag}" -srcfolder "$stagedir" \
      -ov -format UDZO "$out" || rc=$?
    if [ "$rc" = 0 ] && [ -f "$out" ]; then
      say "created $(basename "$out")"
      return 0
    fi
    say "hdiutil create failed (attempt ${attempt}/3, rc=${rc}); retrying"
    sleep 3
  done
  die "could not create $(basename "$out") after 3 attempts"
}

notarize() {
  local artifact="$1"
  # The DMG itself is signed so the disk image carries a verifiable signature;
  # the ticket that Gatekeeper honours is the stapled one below.
  sign_binary "$artifact"

  local auth=(--keychain-profile "${AEMON_NOTARY_PROFILE:-aemon}")
  if [ -n "${AEMON_AC_KEY_PATH:-}" ]; then
    [ -f "$AEMON_AC_KEY_PATH" ] || die "no API key at $AEMON_AC_KEY_PATH"
    [ -n "${AEMON_AC_KEY_ID:-}" ] || die "AEMON_AC_KEY_ID is required with AEMON_AC_KEY_PATH"
    [ -n "${AEMON_AC_ISSUER:-}" ] || die "AEMON_AC_ISSUER is required with AEMON_AC_KEY_PATH"
    auth=(--key "$AEMON_AC_KEY_PATH" --key-id "$AEMON_AC_KEY_ID" --issuer "$AEMON_AC_ISSUER")
  fi

  say "submitting $(basename "$artifact") to Apple (this takes minutes)…"
  # JSON output keeps the log parseable; the tool prints progress on stderr.
  local result rc=0
  result="$(xcrun notarytool submit "$artifact" "${auth[@]}" \
    --wait --output-format json 2>&1)" || rc=$?
  printf '%s\n' "$result" | tail -20
  [ "$rc" = 0 ] || die "notarytool failed (rc=$rc)"

  printf '%s' "$result" | python3 -c '
import json, sys
raw = sys.stdin.read()
start = raw.find("{")
if start < 0:
    sys.exit("no JSON in notarytool output")
doc = json.loads(raw[start:])
print("  status:", doc.get("status"))
sys.exit(0 if doc.get("status") == "Accepted" else 1)
' || {
    local sub
    sub="$(printf '%s' "$result" | python3 -c '
import json, sys
raw = sys.stdin.read()
start = raw.find("{")
print(json.loads(raw[start:]).get("id", "") if start >= 0 else "")
' 2>/dev/null || true)"
    [ -n "$sub" ] && xcrun notarytool log "$sub" "${auth[@]}" 2>&1 | tail -40
    die "notarization was not Accepted"
  }

  xcrun stapler staple "$artifact"
  xcrun stapler validate "$artifact"
  # Belt and braces: the assessment that Gatekeeper actually performs.
  spctl --assess --type open --context context:primary-signature -vv "$artifact" 2>&1 | sed 's/^/  /'
  say "notarized and stapled $(basename "$artifact")"
}

# ------------------------------------------------------------------ main ----
import_identity

# cleanup (installed above) removes this when the script exits: a second
# `trap ... EXIT` would replace the first and leak the temporary keychain.
stagedir="$(mktemp -d)"
cp "$bin" LICENSE NOTICE "$stagedir/"
chmod +x "$stagedir/aemon"

sign_binary "$stagedir/aemon"

# Keep the plain tarball: it is what `cargo install` users and scripts expect,
# and it costs nothing to also ship it next to the notarized image.
tar -C "$stagedir" -czf "$dist/aemon-${tag}-${triple}.tar.gz" aemon LICENSE NOTICE

dmg="$dist/aemon-${tag}-${triple}.dmg"
make_dmg "$stagedir" "$dmg"

if [ -z "$identity" ]; then
  # Sign the image itself, not only the binary inside it. notarize() does this as
  # its first step, so the ad-hoc path used to ship an unsigned .dmg: spctl
  # reported "no usable signature" even though the payload was ad-hoc signed.
  sign_binary "$dmg"
  say "no Developer ID identity configured: shipping an ad-hoc signed DMG."
  say "Users must clear the quarantine bit (xattr -d com.apple.quarantine) or"
  say "approve the app in System Settings > Privacy & Security."
else
  notarize "$dmg"
fi

( cd "$dist" && shasum -a 256 "aemon-${tag}-${triple}.tar.gz" "aemon-${tag}-${triple}.dmg" \
    > "aemon-${triple}-checksums.txt" )

say "done: ${triple}"
