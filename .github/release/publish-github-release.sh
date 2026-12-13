#!/usr/bin/env bash
# publish-github-release.sh <dir>...: attaches the CLI archives and desktop builds in the given
# artifact dirs, plus a SHA256SUMS, to the v<version> GitHub release with OPENCODE_RELEASE_NOTES.
# Immutable releases lock assets once published, so assets go to a draft first:
# - OPENCODE_LEAVE_DRAFT=true: uploads the provided assets and leaves v<version> in draft so a
#   follow-up mode=desktop-recovery run can attach missing desktop assets before finalizing.
# - OPENCODE_RECOVERY_ATTACH=true: attaches desktop assets to an existing draft v<version>,
#   rebuilds combined SHA256SUMS across existing draft CLI assets + new desktop assets, and
#   finalizes the release (--draft=false --latest=true).
. "$(dirname "$0")/lib.sh"

assets=$(mktemp -d)
trap 'rm -rf "$assets" "$assets.md" "$assets.existing"' EXIT
for dir in "$@"; do
  find "$dir" -maxdepth 1 -type f \( -name 'opencode-*.zip' -o -name 'opencode-*.tar.gz' -o -name 'opencode-desktop-*' \) \
    ! -name '*.tgz' ! -name '*.app.tar' -exec cp {} "$assets/" \;
done

printf '%s\n' "${OPENCODE_RELEASE_NOTES:-}" > "$assets.md"
tag="v$OPENCODE_VERSION"

if [ "${OPENCODE_RECOVERY_ATTACH:-false}" = true ] && ! dry_run; then
  is_draft=$(gh release view "$tag" --json isDraft --jq .isDraft 2>/dev/null || echo "")
  [ "$is_draft" = true ] || die "GitHub release $tag is not a draft (isDraft='$is_draft'); cannot attach recovery desktop assets to an already-finalized immutable release."
  mkdir -p "$assets.existing"
  gh release download "$tag" --pattern 'SHA256SUMS' --dir "$assets.existing" 2>/dev/null || true
  {
    if [ -s "$assets.existing/SHA256SUMS" ]; then
      grep -v '  opencode-desktop-' "$assets.existing/SHA256SUMS" || true
    fi
    (cd "$assets" && sha256 -- *)
  } | LC_ALL=C sort -k2,2 > "$assets/SHA256SUMS"
  cat "$assets/SHA256SUMS"
else
  (cd "$assets" && sha256 -- * > SHA256SUMS && cat SHA256SUMS)
fi

if dry_run; then exit 0; fi

# Stable releases become GitHub's Latest release; pr builds never do.
latest=false
if [ "$OPENCODE_CHANNEL" = latest ]; then latest=true; fi

gh release view "$tag" > /dev/null 2>&1 ||
  gh release create "$tag" --draft --verify-tag --latest=false --title "$tag" --notes-file "$assets.md"
gh release upload "$tag" "$assets"/* --clobber

if [ "${OPENCODE_LEAVE_DRAFT:-false}" = true ]; then
  echo "::warning::Left GitHub release $tag as a draft (CLI assets uploaded) because desktop assets were not complete; run mode=desktop-recovery to attach desktop assets and finalize." >&2
  exit 0
fi

gh release edit "$tag" --draft=false --latest="$latest"
