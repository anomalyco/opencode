#!/usr/bin/env bash
# publish-github-release.sh <dir>...: attaches the CLI archives and desktop builds in the given artifact dirs, plus
# a SHA256SUMS, to the v<version> GitHub release with OPENCODE_RELEASE_NOTES. Immutable releases lock assets once
# published, so they go to a draft first.
. "$(dirname "$0")/lib.sh"

assets=$(mktemp -d)
for dir in "$@"; do
  find "$dir" -maxdepth 1 -type f \( -name 'opencode-*.zip' -o -name 'opencode-*.tar.gz' -o -name 'opencode-desktop-*' -o -name 'opencode-worker-*' \) \
    ! -name '*.tgz' ! -name '*.app.tar' ! -name '*.tar.zst' ! -name '*.ocpatch' -exec cp {} "$assets/" \;
done
(export LC_ALL=C; cd "$assets" && sha256 -- * > SHA256SUMS && cat SHA256SUMS)
printf '%s\n' "${OPENCODE_RELEASE_NOTES:-}" > "$assets.md"
if dry_run; then exit 0; fi

tag="v$OPENCODE_VERSION"
# Stable releases become GitHub's Latest release; pr builds never do.
latest=false
if [ "$OPENCODE_CHANNEL" = latest ]; then latest=true; fi
if rel_json=$(gh release view "$tag" --json isDraft,author,assets 2>/dev/null); then
  if jq -e '.isDraft == false' <<< "$rel_json" > /dev/null; then
    expected=$(for f in "$assets"/*; do
      jq -n --arg name "$(basename "$f")" --argjson size "$(size "$f")" \
        --arg digest "sha256:$(sha256 "$f" | cut -c1-64)" '{name: $name, size: $size, digest: $digest}'
    done | jq -cs '.')
    jq -e --argjson exp "$expected" '
      (.author.login // "") == "github-actions[bot]"
      and (.assets | length) == ($exp | length)
      and (.assets | map({key: .name, value: {size: .size, digest: (.digest // "")}}) | from_entries) as $rem
      | ($exp | length) > 0 and all($exp[]; $rem[.name].size == .size and $rem[.name].digest == .digest)
    ' <<< "$rel_json" > /dev/null || die "Published release $tag assets or author do not match staged files"
    echo "already published $tag (all staged assets verified)"
    exit 0
  fi
else
  gh release create "$tag" --draft --verify-tag --latest=false --title "$tag" --notes-file "$assets.md"
fi
gh release upload "$tag" "$assets"/* --clobber
gh release edit "$tag" --draft=false --latest="$latest"
