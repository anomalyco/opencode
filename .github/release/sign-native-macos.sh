#!/usr/bin/env bash
# sign-native-macos.sh <out dir> <archive>...: signs opencode-native and opencode in each macOS archive with the
# Developer ID in build.keychain and hardened runtime, notarizes them in one submission, and repacks the archives.
# A bare executable cannot carry a stapled ticket, so macOS asks Apple for it the first time. Dry runs sign ad-hoc and
# skip notarization, which reads APPLE_NOTARY_KEY (the .p8 contents), APPLE_NOTARY_KEY_ID and APPLE_NOTARY_ISSUER_ID.
. "$(dirname "$0")/lib.sh"

out=$1
shift
mkdir -p "$out"
work=$(mktemp -d)
identity=- timestamp=--timestamp=none
if ! dry_run; then
  identity=$(security find-identity -v -p codesigning build.keychain | sed -n 's/.*"\(Developer ID Application:.*\)"/\1/p' | head -n 1)
  [ -n "$identity" ] || die "Developer ID Application identity not found"
  timestamp=--timestamp
fi

sign() {
  local bin=$1
  shift
  [[ "$(file -b "$bin")" == Mach-O* ]] || die "$bin is not a Mach-O binary"
  codesign --force "$timestamp" --options runtime "$@" --sign "$identity" "$bin"
  codesign --verify --strict --verbose=2 "$bin"
}

for archive in "$@"; do
  name=$(basename "$archive" .tar.gz)
  tar -xzf "$archive" -C "$work"
  # The client generates no code and loads only Apple's libraries, so it needs no exception from hardened runtime.
  sign "$work/$name/opencode-native"
  sign "$work/$name/opencode" --entitlements "$release_dir/entitlements/cli.plist"
done

if ! dry_run; then
  key=$(mktemp)
  trap 'rm -f "$key"' EXIT
  printf '%s\n' "$APPLE_NOTARY_KEY" > "$key"
  notary=(--key "$key" --key-id "$APPLE_NOTARY_KEY_ID" --issuer "$APPLE_NOTARY_ISSUER_ID")
  ditto -c -k "$work" "$work.zip"
  xcrun notarytool submit "$work.zip" "${notary[@]}" --wait --timeout 60m --output-format json > "$work.json" || true
  cat "$work.json"
  if [ "$(jq -r .status "$work.json")" != Accepted ]; then
    xcrun notarytool log "$(jq -r .id "$work.json")" "${notary[@]}" || true
    die "Notarization was not accepted"
  fi
  for bin in "$work"/*/opencode-native "$work"/*/opencode; do codesign --verify --strict --check-notarization -R=notarized --verbose=2 "$bin"; done
fi

for archive in "$@"; do
  name=$(basename "$archive" .tar.gz)
  COPYFILE_DISABLE=1 tar --no-mac-metadata -czf "$out/$name.tar.gz" -C "$work" "$name"
done