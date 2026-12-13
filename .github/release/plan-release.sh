#!/usr/bin/env bash
# plan-release.sh: decides version, channel, npm dist-tag, desktop build settings, live staging dial,
# and auto-checked sidecar engine build flags from event, ref, dispatch inputs, and the 4 declarative
# engine version files. Writes outputs to $GITHUB_OUTPUT.
#
#   schedule or dispatch on dev                        -> dev      0.0.0-dev-<run>  npm tag dev, desktop (release-thin)
#   dispatch on dev with bump/version                  -> latest   x.y.z            npm tag latest, desktop (release+PGO), releasers only, notes required
#   dispatch on dev with staging_percentage alone      -> latest   staging_only     5s live stagingPercentage dial, releasers only
#   dispatch on dev with engines=only                  -> dev      engines only     builds & publishes sidecar engines to latest
#   push or dispatch on beta                           -> beta     0.0.0-beta-<run> no-op
#   pull_request                                       -> pr       0.0.0-pr-<run>   everything, dry run
#
# Stable releases and live stagingPercentage updates are limited to the releasers listed below.
. "$(dirname "$0")/lib.sh"

require_releaser() {
  local actor=${GITHUB_TRIGGERING_ACTOR:-${GITHUB_ACTOR:-}}
  [ -n "$actor" ] || die "Stable releases can only be started by releasers; the triggering actor is unknown"
  if ! (shopt -s nocasematch; [[ "$actor" = thdxr || "$actor" = Hona || "$actor" = rekram1-node ]]); then
    die "$actor is not allowed to start stable releases"
  fi
}

engines_mode=${INPUT_ENGINES:-auto}
[ -n "$engines_mode" ] || engines_mode=auto
case "$engines_mode" in
  auto | force | only) ;;
  *) die "Invalid engines input '$engines_mode' (expected auto, force, or only)" ;;
esac

staging_input=${INPUT_STAGING_PERCENTAGE:-}
if [ -n "$staging_input" ]; then
  [[ "$staging_input" =~ ^([0-9]|[1-9][0-9]|100)$ ]] || die "Invalid staging_percentage '$staging_input' (expected 0-100)"
fi

versioned=false
if [ -n "${INPUT_BUMP:-}" ] || [ -n "${INPUT_VERSION:-}" ]; then versioned=true; fi

# Defaults for all outputs
version=""
channel=""
npm_tag=""
dry_run=false
staging_only=false
staging_percentage=100
redispatch=false
cli=false
desktop=false
node=false
release=false
desktop_channel=dev
desktop_profile=release-thin
desktop_symbols=0
cef_version=""
engine_version=""
engine_release_version=""
build_cef=false
build_browser_engine=false
browser_linux_x64_sha256=""
browser_linux_arm64_sha256=""
cef_linux_x64_sha256=""
cef_linux_arm64_sha256=""
office_version=""
office_release_version=""
build_office_engine=false
office_linux_x64_sha256=""
office_linux_arm64_sha256=""
engines_force=false
if [ "$engines_mode" = force ]; then engines_force=true; fi

emit_outputs() {
  {
    echo "version=$version"
    echo "channel=$channel"
    echo "npm_tag=$npm_tag"
    echo "dry_run=$dry_run"
    echo "staging_only=$staging_only"
    echo "staging_percentage=$staging_percentage"
    echo "redispatch=$redispatch"
    echo "cli=$cli"
    echo "desktop=$desktop"
    echo "node=$node"
    echo "release=$release"
    echo "desktop_channel=$desktop_channel"
    echo "desktop_profile=$desktop_profile"
    echo "desktop_symbols=$desktop_symbols"
    echo "cef_version=$cef_version"
    echo "engine_version=$engine_version"
    echo "engine_release_version=$engine_release_version"
    echo "build_cef=$build_cef"
    echo "build_browser_engine=$build_browser_engine"
    echo "browser_linux_x64_sha256=$browser_linux_x64_sha256"
    echo "browser_linux_arm64_sha256=$browser_linux_arm64_sha256"
    echo "cef_linux_x64_sha256=$cef_linux_x64_sha256"
    echo "cef_linux_arm64_sha256=$cef_linux_arm64_sha256"
    echo "office_version=$office_version"
    echo "office_release_version=$office_release_version"
    echo "build_office_engine=$build_office_engine"
    echo "office_linux_x64_sha256=$office_linux_x64_sha256"
    echo "office_linux_arm64_sha256=$office_linux_arm64_sha256"
    echo "engines_force=$engines_force"
  } | tee -a "${GITHUB_OUTPUT:?Missing GITHUB_OUTPUT}"
}

# Mode A: 5-second live stagingPercentage dial on latest desktop release (no rebuilds).
if [ "$GITHUB_EVENT_NAME" = workflow_dispatch ] && [ "$GITHUB_REF" = refs/heads/dev ] &&
   [ -n "$staging_input" ] && [ "$versioned" = false ] && [ "$engines_mode" = auto ]; then
  require_releaser
  channel=latest
  version="0.0.0-staging-$GITHUB_RUN_NUMBER"
  staging_only=true
  staging_percentage=$staging_input
  emit_outputs
  exit 0
fi

# Mode B: Engine-only manual dispatch on dev.
if [ "$engines_mode" = only ]; then
  [ "$GITHUB_EVENT_NAME" = workflow_dispatch ] && [ "$GITHUB_REF" = refs/heads/dev ] ||
    die "engines=only can only be dispatched on refs/heads/dev"
  [ "$versioned" = false ] && [ -z "$staging_input" ] ||
    die "engines=only cannot be combined with bump, version, or staging_percentage"
  channel=dev
  version="0.0.0-dev-$GITHUB_RUN_NUMBER"
  if [ "${GITHUB_RUN_ATTEMPT:-1}" != 1 ]; then version="$version.$GITHUB_RUN_ATTEMPT"; fi
else
  # Standard channel resolution
  case "$GITHUB_EVENT_NAME:$GITHUB_REF:$versioned" in
    schedule:refs/heads/dev:false | workflow_dispatch:refs/heads/dev:false) channel="dev" ;;
    workflow_dispatch:refs/heads/dev:true) channel="latest" ;;
    push:refs/heads/beta:false | workflow_dispatch:refs/heads/beta:false) channel="beta" ;;
    pull_request:*:false) channel="pr" ;;
    *) die "$GITHUB_EVENT_NAME on $GITHUB_REF cannot publish (versioned: $versioned)" ;;
  esac

  if [ "$channel" = latest ] && [ -z "${INPUT_RELEASE_NOTES//[[:space:]]/}" ]; then
    die "Stable releases need release notes; generate them with ./script/release.ts --print"
  fi
  if [ "$channel" = latest ]; then
    require_releaser
  fi

  if [ "$channel" = latest ] && [ -n "${INPUT_VERSION:-}" ]; then
    version=$INPUT_VERSION
  elif [ "$channel" = latest ]; then
    current=$(curl -fsS https://registry.npmjs.org/-/package/@opencode%2fcli/dist-tags | jq -r .latest)
    [[ "$current" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)$ ]] || die "Unexpected latest version: $current"
    major=${BASH_REMATCH[1]} minor=${BASH_REMATCH[2]} patch=${BASH_REMATCH[3]}
    case "$INPUT_BUMP" in
      major) version="$((major + 1)).0.0" ;;
      minor) version="$major.$((minor + 1)).0" ;;
      *) version="$major.$minor.$((patch + 1))" ;;
    esac
    if [ "$major" -lt 2 ]; then version=2.0.0; fi
  else
    version="0.0.0-$channel-$GITHUB_RUN_NUMBER"
    if [ "${GITHUB_RUN_ATTEMPT:-1}" != 1 ]; then version="$version.$GITHUB_RUN_ATTEMPT"; fi
  fi

  if [ "$channel" = latest ]; then
    if ! [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || [[ "$version" == 0.0.0-* ]]; then
      die "Invalid release version: $version"
    fi
    status=$(curl -sS -o /dev/null -w '%{http_code}' "https://registry.npmjs.org/@opencode%2fcli/$version")
    [ "$status" != 200 ] || die "@opencode/cli@$version is already published"
  fi

  case "$channel" in
    latest)
      npm_tag=latest cli=true desktop=true node=false release=true
      desktop_channel=stable desktop_profile=release desktop_symbols=1
      staging_percentage=${staging_input:-100}
      ;;
    dev)
      npm_tag=dev cli=true desktop=true node=true release=false
      desktop_channel=dev desktop_profile=release-thin desktop_symbols=0
      staging_percentage=100
      ;;
    beta)
      npm_tag="" cli=false desktop=false node=false release=false
      ;;
    pr)
      npm_tag=pr cli=true desktop=true node=true release=true dry_run=true
      desktop_channel=dev desktop_profile=release-thin desktop_symbols=0
      staging_percentage=100
      ;;
  esac
fi

# 2-second sidecar engine version & live index check whenever desktop or engines are in scope.
if [ "$desktop" = true ] || [ "$engines_mode" = only ] || [ "$engines_mode" = force ]; then
  browser_lock="packages/desktop/apps/browser-engine/Cargo.lock"
  browser_installer="packages/desktop/crates/browser-pane/src/installer.rs"
  office_lock="packages/desktop/apps/office-engine/Cargo.lock"
  office_installer="packages/desktop/features/office/src/engine/installer.rs"
  [ -f "$browser_lock" ] || die "Missing $browser_lock"
  [ -f "$browser_installer" ] || die "Missing $browser_installer"
  [ -f "$office_lock" ] || die "Missing $office_lock"
  [ -f "$office_installer" ] || die "Missing $office_installer"

  cef_version=$(grep -A1 '^name = "cef-dll-sys"$' "$browser_lock" |
    sed -n 's/^version = "[^"]*+\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)"$/\1/p')
  engine_revision=$(sed -n 's/^pub const ENGINE_REVISION: u32 = \([0-9][0-9]*\);$/\1/p' "$browser_installer")
  [[ "$cef_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "Could not parse CEF build from $browser_lock (got '$cef_version')."
  [[ "$engine_revision" =~ ^[0-9]+$ ]] || die "Could not parse ENGINE_REVISION from $browser_installer (got '$engine_revision')."
  engine_version="$cef_version.$engine_revision"
  engine_release_version="$cef_version-$engine_revision"

  bo_ver=$(grep -A1 '^name = "betteroffice-opc"$' "$office_lock" |
    sed -n 's/^version = "\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)"$/\1/p')
  office_revision=$(sed -n 's/^pub const OFFICE_ENGINE_REVISION: u32 = \([0-9][0-9]*\);$/\1/p' "$office_installer")
  [[ "$bo_ver" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "Could not parse betteroffice-opc version from $office_lock (got '$bo_ver')."
  [[ "$office_revision" =~ ^[0-9]+$ ]] || die "Could not parse OFFICE_ENGINE_REVISION from $office_installer (got '$office_revision')."
  office_version="$bo_ver.$office_revision"
  office_release_version="$bo_ver-$office_revision"

  browser_check_args=(--plan-state --version "$engine_release_version" --cef-version "$cef_version")
  if [ -n "${OPENCODE_BROWSER_ENGINE_INDEX_URL:-}" ]; then
    browser_check_args+=(--index-url "$OPENCODE_BROWSER_ENGINE_INDEX_URL")
  fi
  browser_state=$(bash "$release_dir/check-browser-engine.sh" "${browser_check_args[@]}")
  browser_complete=$(sed -n 's/^complete=//p' <<< "$browser_state")
  browser_mode=$(sed -n 's/^mode=//p' <<< "$browser_state")
  cef_complete=$(sed -n 's/^cef_complete=//p' <<< "$browser_state")
  live_browser_x64=$(sed -n 's/^linux_x64_sha256=//p' <<< "$browser_state")
  live_browser_arm64=$(sed -n 's/^linux_arm64_sha256=//p' <<< "$browser_state")
  live_cef_x64=$(sed -n 's/^cef_linux_x64_sha256=//p' <<< "$browser_state")
  live_cef_arm64=$(sed -n 's/^cef_linux_arm64_sha256=//p' <<< "$browser_state")
  [[ "$browser_complete" = true || "$browser_complete" = false ]] || die "Unexpected browser engine state '$browser_complete'."
  [[ "$cef_complete" = true || "$cef_complete" = false ]] || die "Unexpected CEF state '$cef_complete'."

  office_check_args=(--plan-state --version "$office_release_version")
  if [ -n "${OPENCODE_OFFICE_ENGINE_INDEX_URL:-}" ]; then
    office_check_args+=(--index-url "$OPENCODE_OFFICE_ENGINE_INDEX_URL")
  fi
  office_state=$(bash "$release_dir/check-office-engine.sh" "${office_check_args[@]}")
  office_complete=$(sed -n 's/^complete=//p' <<< "$office_state")
  live_office_x64=$(sed -n 's/^linux_x64_sha256=//p' <<< "$office_state")
  live_office_arm64=$(sed -n 's/^linux_arm64_sha256=//p' <<< "$office_state")
  [[ "$office_complete" = true || "$office_complete" = false ]] || die "Unexpected office engine state '$office_complete'."

  if [ "$engines_mode" = force ] || [ "$browser_complete" = false ]; then
    build_browser_engine=true
    if [ "$engines_mode" = force ] || [ "$cef_complete" = false ]; then
      build_cef=true
    else
      cef_linux_x64_sha256=$live_cef_x64
      cef_linux_arm64_sha256=$live_cef_arm64
    fi
  else
    browser_linux_x64_sha256=$live_browser_x64
    browser_linux_arm64_sha256=$live_browser_arm64
    if [ "$browser_mode" = split ]; then
      cef_linux_x64_sha256=$live_cef_x64
      cef_linux_arm64_sha256=$live_cef_arm64
    fi
  fi

  if [ "$engines_mode" = force ] || [ "$office_complete" = false ]; then
    build_office_engine=true
  else
    office_linux_x64_sha256=$live_office_x64
    office_linux_arm64_sha256=$live_office_arm64
  fi

  # Schedule OIDC gate: services/update authorizes channel="latest" only for workflow_dispatch on
  # refs/heads/dev, while schedule can publish channel="dev" only. If a 6h schedule run sees a
  # missing/bumped engine that must publish to latest, redispatch as workflow_dispatch on dev.
  if [ "$GITHUB_EVENT_NAME" = schedule ] && { [ "$build_browser_engine" = true ] || [ "$build_office_engine" = true ]; }; then
    redispatch=true
    cli=false
    desktop=false
    node=false
    release=false
    build_cef=false
    build_browser_engine=false
    build_office_engine=false
  fi

  if [ "$desktop" = true ]; then
    if [ "$build_browser_engine" = false ]; then
      [[ "$browser_linux_x64_sha256" =~ ^[0-9a-f]{64}$ ]] || die "Missing valid browser linux-x64 sha256."
      [[ "$browser_linux_arm64_sha256" =~ ^[0-9a-f]{64}$ ]] || die "Missing valid browser linux-arm64 sha256."
    fi
    if [ "$build_office_engine" = false ]; then
      [[ "$office_linux_x64_sha256" =~ ^[0-9a-f]{64}$ ]] || die "Missing valid office linux-x64 sha256."
      [[ "$office_linux_arm64_sha256" =~ ^[0-9a-f]{64}$ ]] || die "Missing valid office linux-arm64 sha256."
    fi
  fi
fi

emit_outputs
