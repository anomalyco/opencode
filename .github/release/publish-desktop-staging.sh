#!/usr/bin/env bash
# Updates stagingPercentage across metadata.manifests["desktop*.yml"] on the active latest
# desktop release via POST /api/publish (ON CONFLICT DO UPDATE) with zero rebuilds.
. "$(dirname "$0")/lib.sh"

pct=${OPENCODE_STAGING_PERCENTAGE:?Missing OPENCODE_STAGING_PERCENTAGE}
[[ "$pct" =~ ^([0-9]|[1-9][0-9]|100)$ ]] || die "Invalid staging percentage: $pct"

UPDATE_BASE_URL=${OPENCODE_UPDATE_BASE_URL:-https://opencode.ai/update}
UPDATE_BASE_URL=${UPDATE_BASE_URL%/}

live=$(mktemp)
trap 'rm -f "$live"' EXIT
curl -fsS --retry 3 "$UPDATE_BASE_URL/api/latest/desktop/opencode" -o "$live" ||
  die "Could not fetch current latest desktop release from $UPDATE_BASE_URL"

jq -e '
  .channel == "latest" and .name == "desktop" and .distribution == "opencode" and .active == true
  and (.version | type == "string" and length > 0)
  and (.metadata | type == "object")
  and (.metadata.manifests | type == "object")
  and (.metadata.manifests["desktop.yml"] | type == "object")
  and (.metadata.manifests["desktop-mac.yml"] | type == "object")
  and (.metadata.manifests["desktop-linux.yml"] | type == "object")
  and (.metadata.manifests["desktop-linux-arm64.yml"] | type == "object")
' "$live" > /dev/null || die "Live latest/desktop/opencode record is missing required desktop manifests"

OPENCODE_CHANNEL=latest
OPENCODE_VERSION=$(jq -er .version "$live")
prev_pct=$(jq -r '.metadata.manifests["desktop.yml"].stagingPercentage // 100' "$live")

updated_metadata=$(jq --argjson pct "$pct" '
  .metadata
  | del(.github)
  | if $pct == 100 then
      .manifests |= with_entries(.value |= del(.stagingPercentage))
    else
      .manifests |= with_entries(.value.stagingPercentage = $pct)
    end
' "$live")

publish_update desktop opencode "$updated_metadata"
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  {
    echo "### Desktop Staging Rollout Updated"
    echo "- **Version:** \`$OPENCODE_VERSION\`"
    echo "- **Previous \`stagingPercentage\`:** \`${prev_pct}%\`"
    echo "- **New \`stagingPercentage\`:** \`${pct}%\`"
  } >> "$GITHUB_STEP_SUMMARY"
fi
