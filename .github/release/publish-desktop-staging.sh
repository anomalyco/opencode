#!/usr/bin/env bash
# Updates stagingPercentage across metadata.manifests["desktop*.yml"] on the active latest
# desktop release via POST /api/publish (ON CONFLICT DO UPDATE) with zero rebuilds.
# Requires OPENCODE_EXPECTED_VERSION and polls up to 15x5s (75s) to ensure we never read a
# stale 60s per-isolate cached record and reactivate a previous version.
. "$(dirname "$0")/lib.sh"

pct=${OPENCODE_STAGING_PERCENTAGE:?Missing OPENCODE_STAGING_PERCENTAGE}
expected_ver=${OPENCODE_EXPECTED_VERSION:?Missing OPENCODE_EXPECTED_VERSION}
[[ "$pct" =~ ^([0-9]|[1-9][0-9]|100)$ ]] || die "Invalid staging percentage: $pct"
[[ "$expected_ver" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] && [[ "$expected_ver" != 0.0.0-* ]] ||
  die "Invalid OPENCODE_EXPECTED_VERSION: $expected_ver"

UPDATE_BASE_URL=${OPENCODE_UPDATE_BASE_URL:-https://opencode.ai/update}
UPDATE_BASE_URL=${UPDATE_BASE_URL%/}
poll_attempts="${OPENCODE_STAGING_POLL_ATTEMPTS:-15}"
poll_sleep="${OPENCODE_STAGING_POLL_SLEEP:-5}"

live=$(mktemp)
trap 'rm -f "$live"' EXIT

matched=false
last_ver=""
last_status="000"
for ((attempt = 1; attempt <= poll_attempts; attempt++)); do
  last_status=$(curl -sS --connect-timeout 15 --max-time 30 -w '%{http_code}' \
    "$UPDATE_BASE_URL/api/latest/desktop/opencode" -o "$live" || echo "000")
  if [ "$last_status" = 200 ]; then
    last_ver=$(jq -r '.version // ""' "$live" 2>/dev/null || true)
    if [ "$last_ver" = "$expected_ver" ]; then
      matched=true
      break
    fi
    echo "publish-desktop-staging: attempt $attempt/$poll_attempts: live active version is '$last_ver', waiting for expected '$expected_ver' (D1 cache TTL)..." >&2
  else
    echo "publish-desktop-staging: attempt $attempt/$poll_attempts: HTTP $last_status; retrying..." >&2
  fi
  if [ "$attempt" -lt "$poll_attempts" ]; then
    sleep "$poll_sleep"
  fi
done

if [ "$matched" != true ]; then
  die "Refusing to update stagingPercentage: expected active latest version '$expected_ver', but $UPDATE_BASE_URL served '${last_ver:-<none>}' (HTTP $last_status) after ${poll_attempts} attempts."
fi

jq -e --arg ver "$expected_ver" '
  .channel == "latest" and .name == "desktop" and .distribution == "opencode" and .active == true
  and .version == $ver
  and (.metadata | type == "object")
  and (.metadata.manifests | type == "object")
  and (.metadata.manifests["desktop.yml"] | type == "object")
  and (.metadata.manifests["desktop-mac.yml"] | type == "object")
  and (.metadata.manifests["desktop-linux.yml"] | type == "object")
  and (.metadata.manifests["desktop-linux-arm64.yml"] | type == "object")
' "$live" > /dev/null || die "Live latest/desktop/opencode record for $expected_ver is missing required desktop manifests"

OPENCODE_CHANNEL=latest
OPENCODE_VERSION=$expected_ver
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
    echo "### Desktop Electron Staging Rollout Updated"
    echo "- **Version:** \`$OPENCODE_VERSION\`"
    echo "- **Previous \`stagingPercentage\`:** \`${prev_pct}%\`"
    echo "- **New \`stagingPercentage\`:** \`${pct}%\`"
    echo "- **Scope:** Electron \`latest*.yml\` manifests (propagates across Worker isolates within the 60s read cache TTL)"
  } >> "$GITHUB_STEP_SUMMARY"
fi
