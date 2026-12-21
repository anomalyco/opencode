#!/usr/bin/env bash
# verify-artifacts.sh <dir>: checks every artifact downloaded into <dir>/<name> against its SHA256SUMS and that it
# holds exactly the listed files. Artifacts made by sign jobs (sign-*) must also match the manifest digest their
# job reported (OPENCODE_DIGESTS="name=digest ..."), so an artifact replaced after that job finished is rejected.
# Deploy jobs set OPENCODE_REQUIRE_DIGESTS=true: every artifact must match a reported digest, because the digest
# is what ties the bytes to the build job that made them.
. "$(dirname "$0")/lib.sh"

root=$(posix "$1")
case "${OPENCODE_DIGESTS:-}" in
  *$'\n'*|*$'\r'*) die "Invalid newline in OPENCODE_DIGESTS" ;;
esac
digest_names=() digest_values=() seen_digests=" "
if [ -n "${OPENCODE_DIGESTS:-}" ]; then
  set -f
  for pair in ${OPENCODE_DIGESTS}; do
    [[ "$pair" =~ ^([A-Za-z0-9._-]+)=([0-9a-f]{64})$ ]] || { set +f; die "Invalid digest pair: $pair"; }
    d_name=${BASH_REMATCH[1]} d_val=${BASH_REMATCH[2]}
    case "$seen_digests" in *" $d_name "*) set +f; die "Duplicate digest for $d_name" ;; esac
    seen_digests+="$d_name "
    digest_names+=("$d_name") digest_values+=("$d_val")
  done
  set +f
fi

# download-artifact unpacks a lone matching artifact straight into <dir>; put it back under its name, found by
# its manifest's reported digest.
if [ -f "$root/SHA256SUMS" ]; then
  lone=$(sha256 "$root/SHA256SUMS" | cut -c1-64)
  name="" matches=0 i=0
  while [ "$i" -lt "${#digest_names[@]}" ]; do
    if [ "${digest_values[$i]}" = "$lone" ]; then name=${digest_names[$i]}; matches=$((matches + 1)); fi
    i=$((i + 1))
  done
  [ "$matches" -eq 1 ] || die "The downloaded artifact's SHA256SUMS does not uniquely match a reported digest"
  staging=$(mktemp -d)
  find "$root" -mindepth 1 -maxdepth 1 -exec mv {} "$staging/" \;
  mv "$staging" "$root/$name"
fi

shopt -s nullglob
verified_names=" " dir_count=0
for dir in "$root"/*/; do
  dir_count=$((dir_count + 1))
  name=$(basename "$dir") digest="" i=0
  while [ "$i" -lt "${#digest_names[@]}" ]; do
    if [ "${digest_names[$i]}" = "$name" ]; then digest=${digest_values[$i]}; break; fi
    i=$((i + 1))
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
    diff <(find . -type f ! -path ./SHA256SUMS | sed 's|^\./||' | LC_ALL=C sort) <(cut -c67- SHA256SUMS | LC_ALL=C sort) ||
      die "Unexpected files in $name"
  )
  verified_names+="$name "
  echo "verified $name${digest:+ ($digest)}"
done

if [ "${OPENCODE_REQUIRE_DIGESTS:-false}" = true ]; then
  [ "${#digest_names[@]}" -gt 0 ] || die "OPENCODE_REQUIRE_DIGESTS=true requires OPENCODE_DIGESTS"
  [ "$dir_count" -eq "${#digest_names[@]}" ] || die "Downloaded $dir_count artifact(s), expected ${#digest_names[@]}"
  for req_name in "${digest_names[@]}"; do
    case "$verified_names" in
      *" $req_name "*) ;;
      *) die "Declared artifact '$req_name' was not downloaded and verified" ;;
    esac
  done
fi
