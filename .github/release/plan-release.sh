#!/usr/bin/env bash
# plan-release.sh: decides version, channel and npm dist-tag from the event, ref and dispatch inputs
# (INPUT_BUMP, INPUT_VERSION, INPUT_STAGING_PERCENTAGE, INPUT_DRY_RUN) only, and writes them to $GITHUB_OUTPUT.
# Nothing here reads repository files.
#
#   schedule or dispatch on dev                        -> dev      0.0.0-dev-<run>   npm tag dev, desktop
#   dispatch on dev with bump/version + release_notes  -> latest   x.y.z             npm tag latest, desktop, releasers only
#   dispatch on dev with version + staging_percentage  -> latest   x.y.z             set_staging=true (5s dial, no builds)
#   push or dispatch on beta                           -> beta     0.0.0-beta-<run>  disabled (no desktop)
#   pull_request or dispatch with dry_run=true         -> pr       0.0.0-pr-<run>    everything, dry run (no release env)
#
# Stable releases are limited to the GitHub logins listed below (case-insensitive).
. "$(dirname "$0")/lib.sh"

check_releaser() {
  local actor=${GITHUB_TRIGGERING_ACTOR:-${GITHUB_ACTOR:-}}
  [ -n "$actor" ] || die "Stable releases can only be started by releasers; the triggering actor is unknown"
  if ! (shopt -s nocasematch; [[ "$actor" = thdxr || "$actor" = Hona || "$actor" = rekram1-node ]]); then
    die "$actor is not allowed to start stable releases"
  fi
}

raw_bump=${INPUT_BUMP:-}
raw_bump=${raw_bump//[[:space:]]/}
[ "$raw_bump" != none ] || raw_bump=""
case "$raw_bump" in
  "" | major | minor | patch) ;;
  *) die "Invalid bump: $raw_bump (expected none, major, minor, or patch)" ;;
esac

raw_staging=${INPUT_STAGING_PERCENTAGE:-}
raw_staging=${raw_staging//[[:space:]]/}
staging_percentage=${raw_staging:-100}
[[ "$staging_percentage" =~ ^([0-9]|[1-9][0-9]|100)$ ]] ||
  die "Invalid staging_percentage: $staging_percentage (expected integer 0..100)"
raw_notes=${INPUT_RELEASE_NOTES:-}
npm_registry=${OPENCODE_NPM_REGISTRY_URL:-https://registry.npmjs.org}

# 5-second staging dial: dispatch on dev with version + staging_percentage and empty bump/release_notes.
if [ "$GITHUB_EVENT_NAME" = workflow_dispatch ] && [ "$GITHUB_REF" = refs/heads/dev ] &&
  [ "${INPUT_DRY_RUN:-false}" != true ] && [ -n "${INPUT_VERSION:-}" ] && [ -n "$raw_staging" ] &&
  [ -z "$raw_bump" ] && [ -z "${raw_notes//[[:space:]]/}" ]; then
  check_releaser
  version=$INPUT_VERSION
  if ! [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || [[ "$version" == 0.0.0-* ]]; then
    die "Invalid release version: $version"
  fi
  npm_latest=$(curl -fsS "$npm_registry/-/package/@opencode%2fcli/dist-tags" | jq -r '.latest // empty' | tr -d '\r')
  [ "$npm_latest" = "$version" ] ||
    die "Authoritative latest release on npm is '${npm_latest:-<missing>}', not '$version'; refusing set-staging to prevent rollback"
  live_tmp=$(mktemp)
  trap 'rm -f "$live_tmp"' EXIT
  live_status=$(fetch_url "${OPENCODE_UPDATE_BASE_URL:-https://opencode.ai/update}/api/latest/desktop/opencode" "$live_tmp")
  [ "$live_status" = 200 ] || die "Could not read live latest desktop release (HTTP $live_status)"
  jq -e '.active == true' "$live_tmp" > /dev/null ||
    die "Live latest desktop response is not active (.active != true; rollout fallback or stale row); refusing set-staging"
  live_ver=$(jq -r '.version // empty' "$live_tmp" | tr -d '\r')
  [ "$live_ver" = "$version" ] ||
    die "Live latest desktop version is '${live_ver:-<missing>}', not '$version' (if '$version' just published, retry after the 60s update-service cache expires)"
  {
    echo "version=$version"
    echo "channel=latest"
    echo "npm_tag=latest"
    echo "dry_run=false"
    echo "cli=false"
    echo "desktop=false"
    echo "node=false"
    echo "release=false"
    echo "staging_percentage=$staging_percentage"
    echo "set_staging=true"
  } | tee -a "$GITHUB_OUTPUT"
  exit 0
fi

versioned=false
if [ -n "$raw_bump" ] || [ -n "${INPUT_VERSION:-}" ]; then versioned=true; fi
if [ "$GITHUB_EVENT_NAME" = workflow_dispatch ] && [ "${INPUT_DRY_RUN:-false}" = true ]; then
  channel="pr"
else
  case "$GITHUB_EVENT_NAME:$GITHUB_REF:$versioned" in
    schedule:refs/heads/dev:false | workflow_dispatch:refs/heads/dev:false) channel="dev" ;;
    workflow_dispatch:refs/heads/dev:true) channel="latest" ;;
    push:refs/heads/beta:false | workflow_dispatch:refs/heads/beta:false) channel="beta" ;;
    pull_request:*:false) channel="pr" ;;
    *) die "$GITHUB_EVENT_NAME on $GITHUB_REF cannot publish (versioned: $versioned)" ;;
  esac
fi

if [ "$channel" != latest ] && [ "$staging_percentage" != 100 ]; then
  die "staging_percentage is only supported on latest releases"
fi

if [ "$channel" = latest ] && [ -z "${raw_notes//[[:space:]]/}" ]; then
  die "Stable releases need release notes; generate them with ./script/release.ts --print"
fi

if [ "$channel" = latest ]; then
  check_releaser
fi

if [ "$channel" = latest ] && [ -n "${INPUT_VERSION:-}" ]; then
  version=$INPUT_VERSION
elif [ "$channel" = latest ]; then
  current=$(curl -fsS "$npm_registry/-/package/@opencode%2fcli/dist-tags" | jq -r .latest | tr -d '\r')
  [[ "$current" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)$ ]] || die "Unexpected latest version: $current"
  major=${BASH_REMATCH[1]} minor=${BASH_REMATCH[2]} patch=${BASH_REMATCH[3]}
  case "$raw_bump" in
    major) version="$((major + 1)).0.0" ;;
    minor) version="$major.$((minor + 1)).0" ;;
    *) version="$major.$minor.$((patch + 1))" ;;
  esac
  if [ "$major" -lt 2 ]; then version=2.0.0; fi
else
  version="0.0.0-$channel-$GITHUB_RUN_NUMBER"
  if [ "$GITHUB_RUN_ATTEMPT" != 1 ]; then version="$version.$GITHUB_RUN_ATTEMPT"; fi
fi

if [ "$channel" = latest ]; then
  if ! [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || [[ "$version" == 0.0.0-* ]]; then
    die "Invalid release version: $version"
  fi
  status=$(curl -sS -o /dev/null -w '%{http_code}' "$npm_registry/@opencode%2fcli/$version")
  [ "$status" != 200 ] || die "@opencode/cli@$version is already published"
fi

# What each channel builds and publishes.
case "$channel" in
  latest) npm_tag=latest cli=true desktop=true node=false release=true ;;
  dev) npm_tag=dev cli=true desktop=true node=true release=false ;;
  beta) npm_tag="" cli=false desktop=false node=false release=false ;;
  pr) npm_tag=pr cli=true desktop=true node=true release=true ;;
esac
dry_run=false
if [ "$channel" = pr ]; then dry_run=true; fi

{
  echo "version=$version"
  echo "channel=$channel"
  echo "npm_tag=$npm_tag"
  echo "dry_run=$dry_run"
  echo "cli=$cli"
  echo "desktop=$desktop"
  echo "node=$node"
  echo "release=$release"
  echo "staging_percentage=$staging_percentage"
  echo "set_staging=false"
} | tee -a "$GITHUB_OUTPUT"
