#!/usr/bin/env bash
# verify-artifacts.sh <dir>: checks every artifact downloaded into <dir>/<name> against its SHA256SUMS and that it
# holds exactly the listed files. Artifacts made by sign jobs (sign-*) must also match the manifest digest their
# job reported (OPENCODE_DIGESTS="name=digest ..."), so an artifact replaced after that job finished is rejected.
# When OPENCODE_REQUIRE_DIGESTS=true, every downloaded artifact must match a reported digest AND every declared
# digest in OPENCODE_DIGESTS must be present and verified (so a missing artifact cannot silently pass).
. "$(dirname "$0")/lib.sh"

root=$(posix "$1")
# download-artifact unpacks a lone matching artifact straight into <dir>; put it back under its name, found by
# its manifest's reported digest.
if [ -f "$root/SHA256SUMS" ]; then
  lone=$(sha256 "$root/SHA256SUMS" | cut -c1-64)
  name=""
  for pair in ${OPENCODE_DIGESTS:-}; do
    if [ "${pair#*=}" = "$lone" ]; then name=${pair%%=*}; fi
  done
  [ -n "$name" ] || die "The downloaded artifact's SHA256SUMS does not have a reported digest"
  staging=$(mktemp -d)
  find "$root" -mindepth 1 -maxdepth 1 -exec mv {} "$staging/" \;
  mv "$staging" "$root/$name"
fi
shopt -s nullglob
verified_names=" "
verified_count=0
for dir in "$root"/*/; do
  name=$(basename "$dir")
  digest=""
  for pair in ${OPENCODE_DIGESTS:-}; do
    if [ "${pair%%=*}" = "$name" ]; then digest=${pair#*=}; fi
  done
  if [ "${OPENCODE_REQUIRE_DIGESTS:-false}" = true ]; then
    [[ "$digest" =~ ^[0-9a-f]{64}$ ]] || die "Missing digest for $name"
  else
    case "$name" in sign-*) [[ "$digest" =~ ^[0-9a-f]{64}$ ]] || die "Missing digest for $name" ;; esac
  fi
  (
    cd "$dir"
    if [ -n "$digest" ] && [ "$(sha256 SHA256SUMS | cut -c1-64)" != "$digest" ]; then die "SHA256SUMS digest mismatch in $name"; fi
    sha256 -c SHA256SUMS > /dev/null || die "Checksum mismatch in $name"
    diff <(find . -type f ! -name SHA256SUMS | sed 's|^\./||' | LC_ALL=C sort) <(cut -c67- SHA256SUMS | LC_ALL=C sort) ||
      die "Unexpected files in $name"
  )
  verified_names="$verified_names$name "
  verified_count=$((verified_count + 1))
  echo "verified $name${digest:+ ($digest)}"
done

if [ "${OPENCODE_REQUIRE_DIGESTS:-false}" = true ]; then
  declared_count=0
  for pair in ${OPENCODE_DIGESTS:-}; do
    [ -n "$pair" ] || continue
    declared_name=${pair%%=*}
    declared_digest=${pair#*=}
    [[ "$declared_digest" =~ ^[0-9a-f]{64}$ ]] || die "Invalid or empty expected digest for $declared_name"
    case "$verified_names" in
      *" $declared_name "*) ;;
      *) die "Expected artifact '$declared_name' was not downloaded into $root" ;;
    esac
    declared_count=$((declared_count + 1))
  done
  [ "$declared_count" -gt 0 ] || [ "$verified_count" -gt 0 ] || die "No artifacts found in $root"
fi
