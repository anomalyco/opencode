#!/usr/bin/env bash
# set-staging.sh: updates stagingPercentage across all 4 desktop*.yml manifests on live
# latest/desktop/opencode for an already-published version, preserving all other caller-supplied
# metadata fields untouched and re-publishing via POST /api/publish (ON CONFLICT DO UPDATE, which
# refreshes metadata.github from OIDC claims; Worker isolate read cache propagates within 60s TTL).
. "$(dirname "$0")/lib.sh"

: "${OPENCODE_VERSION:?Missing OPENCODE_VERSION}"
: "${OPENCODE_STAGING_PERCENTAGE:?Missing OPENCODE_STAGING_PERCENTAGE}"
[ "${OPENCODE_CHANNEL:-latest}" = latest ] || die "set-staging only supports OPENCODE_CHANNEL=latest"
OPENCODE_CHANNEL=latest

case "$OPENCODE_STAGING_PERCENTAGE" in
  0 | 5 | 25 | 50 | 100) ;;
  *) die "Invalid OPENCODE_STAGING_PERCENTAGE '$OPENCODE_STAGING_PERCENTAGE' (expected 0, 5, 25, 50, or 100)" ;;
esac

UPDATE_BASE_URL=${OPENCODE_UPDATE_BASE_URL:-https://opencode.ai/update}
UPDATE_BASE_URL=${UPDATE_BASE_URL%/}
case "$UPDATE_BASE_URL" in
  https://opencode.ai/update | http://127.0.0.1:*) ;;
  *) die "Unsupported OPENCODE_UPDATE_BASE_URL: $UPDATE_BASE_URL" ;;
esac

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
live="$work/live.json"
status=$(curl -sS --retry 3 --connect-timeout 15 --max-time 30 -w '%{http_code}' \
  "$UPDATE_BASE_URL/api/latest/desktop/opencode" -o "$live") ||
  die "Could not fetch live latest desktop record from $UPDATE_BASE_URL"
[ "$status" = 200 ] || die "Live latest desktop record answered HTTP $status"

updated_meta=$(jq -e \
  --arg ver "$OPENCODE_VERSION" \
  --argjson pct "$OPENCODE_STAGING_PERCENTAGE" '
  def valid_manifest($m; $k):
    ($m | has($k))
    and ($m[$k] | type == "object")
    and ($m[$k].files | type == "array") and ($m[$k].files | length > 0)
    and ($m[$k].releaseDate | type == "string") and ($m[$k].releaseDate | length > 0);
  def update_manifest($m; $k; $p):
    if $p == 100 then ($m[$k] | del(.stagingPercentage))
    else ($m[$k] + {stagingPercentage: $p})
    end;
  if (type != "object") or (.version != $ver) then
    error("live desktop version mismatch: expected " + $ver + ", got " + ((.version // "<missing>") | tostring))
  elif (.metadata | type != "object") or (.metadata.manifests | type != "object") then
    error("live desktop metadata.manifests missing or malformed")
  elif (valid_manifest(.metadata.manifests; "desktop.yml")
        and valid_manifest(.metadata.manifests; "desktop-mac.yml")
        and valid_manifest(.metadata.manifests; "desktop-linux.yml")
        and valid_manifest(.metadata.manifests; "desktop-linux-arm64.yml")) | not then
    error("live desktop metadata.manifests lacks required desktop*.yml manifest objects")
  else
    .metadata
    | .manifests["desktop.yml"] = update_manifest(.manifests; "desktop.yml"; $pct)
    | .manifests["desktop-mac.yml"] = update_manifest(.manifests; "desktop-mac.yml"; $pct)
    | .manifests["desktop-linux.yml"] = update_manifest(.manifests; "desktop-linux.yml"; $pct)
    | .manifests["desktop-linux-arm64.yml"] = update_manifest(.manifests; "desktop-linux-arm64.yml"; $pct)
  end
' "$live") || die "Refusing to update stagingPercentage: live latest desktop does not match $OPENCODE_VERSION or has invalid manifests"

publish_update desktop opencode "$updated_meta"
