#!/usr/bin/env bash
# plan-release.sh: decides version, channel, npm dist-tag, desktop build settings, live Electron
# staging dial, and auto-checked sidecar engine build flags from event, ref, dispatch inputs, and
# the 4 declarative engine version files. Writes outputs to $GITHUB_OUTPUT.
#
#   schedule on dev                                       -> dev      0.0.0-dev-<run>  npm tag dev, desktop (only when engines are already published)
#   dispatch on dev                                       -> dev      0.0.0-dev-<run>  npm tag dev, desktop (releaser required if engines need latest publish)
#   dispatch on dev with bump/version                     -> latest   x.y.z            npm tag latest, desktop, releasers only, notes required
#   dispatch on dev with staging_percentage + staging_ver -> latest   staging_only     Electron latest*.yml stagingPercentage dial, releasers only
#   dispatch on dev with engines=only                     -> dev      engines only     builds & publishes new sidecar engine revision to latest, releasers only
#   push or dispatch on beta                              -> beta     0.0.0-beta-<run> no-op
#   pull_request                                          -> pr       0.0.0-pr-<run>   everything, dry run
#
# All latest publications (CLI, desktop, staging dial, and sidecar engines) require an authorized
# releaser (case-insensitive) via workflow_dispatch on refs/heads/dev. CLI planning is never blocked
# by sidecar index outages or unpublished engine revisions on scheduled runs.
. "$(dirname "$0")/lib.sh"

require_releaser() {
  local reason=${1:-"Stable releases"}
  local actor=${GITHUB_TRIGGERING_ACTOR:-${GITHUB_ACTOR:-}}
  [ -n "$actor" ] || die "$reason can only be started by releasers; the triggering actor is unknown"
  if ! (shopt -s nocasematch; [[ "$actor" = thdxr || "$actor" = Hona || "$actor" = rekram1-node ]]); then
    die "$actor is not allowed to start $reason"
  fi
}

engines_mode=${INPUT_ENGINES:-auto}
[ -n "$engines_mode" ] || engines_mode=auto
case "$engines_mode" in
  auto | only) ;;
  *) die "Invalid engines input '$engines_mode' (expected auto or only)" ;;
esac

staging_input=${INPUT_STAGING_PERCENTAGE:-}
staging_ver_input=${INPUT_STAGING_VERSION:-}
if [ -n "$staging_input" ]; then
  [[ "$staging_input" =~ ^([0-9]|[1-9][0-9]|100)$ ]] || die "Invalid staging_percentage '$staging_input' (expected 0-100)"
fi

versioned=false
if [ -n "${INPUT_BUMP:-}" ] || [ -n "${INPUT_VERSION:-}" ]; then versioned=true; fi

# Reject incompatible dispatch input combinations before any work runs.
if [ -n "$staging_input" ] && [ "$versioned" = false ] && [ "$engines_mode" != auto ]; then
  die "staging_percentage without bump or version cannot be combined with engines=$engines_mode"
fi
if [ -n "$staging_ver_input" ] && [ -z "$staging_input" ]; then
  die "staging_version requires staging_percentage"
fi
if [ -n "$staging_ver_input" ] && [ "$versioned" = true ]; then
  die "staging_version cannot be combined with bump or version"
fi
if [ "$engines_mode" != auto ] && { [ "$GITHUB_EVENT_NAME" != workflow_dispatch ] || [ "$GITHUB_REF" != refs/heads/dev ]; }; then
  die "engines=$engines_mode can only be dispatched on refs/heads/dev"
fi
if [ -n "$staging_input" ] && { [ "$GITHUB_EVENT_NAME" != workflow_dispatch ] || [ "$GITHUB_REF" != refs/heads/dev ]; }; then
  die "staging_percentage can only be dispatched on refs/heads/dev"
fi

# Defaults for all outputs
version=""
channel=""
npm_tag=""
dry_run=false
staging_only=false
staging_percentage=100
staging_version=""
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

emit_outputs() {
  {
    echo "version=$version"
    echo "channel=$channel"
    echo "npm_tag=$npm_tag"
    echo "dry_run=$dry_run"
    echo "staging_only=$staging_only"
    echo "staging_percentage=$staging_percentage"
    echo "staging_version=$staging_version"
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
  } | tee -a "${GITHUB_OUTPUT:?Missing GITHUB_OUTPUT}"
}

# Mode A: live Electron latest*.yml stagingPercentage dial on latest desktop release (no rebuilds).
# Requires explicit staging_version so stale 60s Worker cache reads can never reactivate an old release.
if [ "$GITHUB_EVENT_NAME" = workflow_dispatch ] && [ "$GITHUB_REF" = refs/heads/dev ] &&
   [ -n "$staging_input" ] && [ "$versioned" = false ] && [ "$engines_mode" = auto ]; then
  require_releaser "Desktop staging rollout updates"
  [ -n "$staging_ver_input" ] || die "staging_percentage alone requires staging_version (the active latest version) to prevent stale-cache rollbacks"
  if ! [[ "$staging_ver_input" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || [[ "$staging_ver_input" == 0.0.0-* ]]; then
    die "Invalid staging_version '$staging_ver_input' (expected semver like 2.6.0)"
  fi
  channel=latest
  version="$staging_ver_input"
  staging_only=true
  staging_percentage=$staging_input
  staging_version=$staging_ver_input
  emit_outputs
  exit 0
fi

# Mode B: Engine-only manual dispatch on dev (releasers only; publishes to latest).
if [ "$engines_mode" = only ]; then
  [ "$versioned" = false ] && [ -z "$staging_input" ] ||
    die "engines=only cannot be combined with bump, version, or staging_percentage"
  require_releaser "Sidecar engine releases"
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
    require_releaser "Stable releases"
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
# When cli=true and engines=auto, sidecar lookup failures disable ONLY desktop so CLI shipping is never blocked.
disable_desktop_keep_cli() {
  local msg=$1
  echo "::warning::$msg" >&2
  if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    echo "### Desktop Skipped (CLI Continuing Unblocked)" >> "$GITHUB_STEP_SUMMARY"
    echo "$msg" >> "$GITHUB_STEP_SUMMARY"
  fi
  desktop=false
  build_cef=false
  build_browser_engine=false
  build_office_engine=false
  browser_linux_x64_sha256=""
  browser_linux_arm64_sha256=""
  cef_linux_x64_sha256=""
  cef_linux_arm64_sha256=""
  office_linux_x64_sha256=""
  office_linux_arm64_sha256=""
}

if [ "$desktop" = true ] || [ "$engines_mode" = only ]; then
  browser_lock="packages/desktop/apps/browser-engine/Cargo.lock"
  browser_installer="packages/desktop/crates/browser-pane/src/installer.rs"
  office_lock="packages/desktop/apps/office-engine/Cargo.lock"
  office_installer="packages/desktop/features/office/src/engine/installer.rs"

  sidecar_ok=true
  if [ ! -f "$browser_lock" ] || [ ! -f "$browser_installer" ] || [ ! -f "$office_lock" ] || [ ! -f "$office_installer" ]; then
    sidecar_ok=false
    sidecar_err="Missing declarative sidecar engine version files."
  fi

  if [ "$sidecar_ok" = true ]; then
    cef_version=$(grep -A1 '^name = "cef-dll-sys"$' "$browser_lock" |
      sed -n 's/^version = "[^"]*+\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)"$/\1/p')
    engine_revision=$(sed -n 's/^pub const ENGINE_REVISION: u32 = \([0-9][0-9]*\);$/\1/p' "$browser_installer")
    bo_ver=$(grep -A1 '^name = "betteroffice-opc"$' "$office_lock" |
      sed -n 's/^version = "\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)"$/\1/p')
    office_revision=$(sed -n 's/^pub const OFFICE_ENGINE_REVISION: u32 = \([0-9][0-9]*\);$/\1/p' "$office_installer")
    if ! [[ "$cef_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || ! [[ "$engine_revision" =~ ^[0-9]+$ ]] ||
       ! [[ "$bo_ver" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || ! [[ "$office_revision" =~ ^[0-9]+$ ]]; then
      sidecar_ok=false
      sidecar_err="Could not parse sidecar engine versions (cef='$cef_version', rev='$engine_revision', bo='$bo_ver', office_rev='$office_revision')."
    else
      engine_version="$cef_version.$engine_revision"
      engine_release_version="$cef_version-$engine_revision"
      office_version="$bo_ver.$office_revision"
      office_release_version="$bo_ver-$office_revision"
    fi
  fi

  browser_state=""
  office_state=""
  if [ "$sidecar_ok" = true ]; then
    browser_check_args=(--plan-state --version "$engine_release_version" --cef-version "$cef_version")
    if [ -n "${OPENCODE_BROWSER_ENGINE_INDEX_URL:-}" ]; then
      browser_check_args+=(--index-url "$OPENCODE_BROWSER_ENGINE_INDEX_URL")
    fi
    if ! browser_state=$(bash "$release_dir/check-browser-engine.sh" "${browser_check_args[@]}"); then
      sidecar_ok=false
      sidecar_err="check-browser-engine.sh --plan-state failed for $engine_release_version."
    fi
  fi

  if [ "$sidecar_ok" = true ]; then
    office_check_args=(--plan-state --version "$office_release_version")
    if [ -n "${OPENCODE_OFFICE_ENGINE_INDEX_URL:-}" ]; then
      office_check_args+=(--index-url "$OPENCODE_OFFICE_ENGINE_INDEX_URL")
    fi
    if ! office_state=$(bash "$release_dir/check-office-engine.sh" "${office_check_args[@]}"); then
      sidecar_ok=false
      sidecar_err="check-office-engine.sh --plan-state failed for $office_release_version."
    fi
  fi

  if [ "$sidecar_ok" != true ]; then
    if [ "$engines_mode" = only ]; then
      die "$sidecar_err"
    fi
    disable_desktop_keep_cli "$sidecar_err Disabling desktop for this run so CLI continues unblocked."
  else
    browser_complete=$(sed -n 's/^complete=//p' <<< "$browser_state")
    browser_mode=$(sed -n 's/^mode=//p' <<< "$browser_state")
    cef_complete=$(sed -n 's/^cef_complete=//p' <<< "$browser_state")
    live_browser_x64=$(sed -n 's/^linux_x64_sha256=//p' <<< "$browser_state")
    live_browser_arm64=$(sed -n 's/^linux_arm64_sha256=//p' <<< "$browser_state")
    live_cef_x64=$(sed -n 's/^cef_linux_x64_sha256=//p' <<< "$browser_state")
    live_cef_arm64=$(sed -n 's/^cef_linux_arm64_sha256=//p' <<< "$browser_state")

    office_complete=$(sed -n 's/^complete=//p' <<< "$office_state")
    live_office_x64=$(sed -n 's/^linux_x64_sha256=//p' <<< "$office_state")
    live_office_arm64=$(sed -n 's/^linux_arm64_sha256=//p' <<< "$office_state")

    if [ "$browser_complete" = false ]; then
      build_browser_engine=true
      if [ "$cef_complete" = false ]; then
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

    if [ "$office_complete" = false ]; then
      build_office_engine=true
    else
      office_linux_x64_sha256=$live_office_x64
      office_linux_arm64_sha256=$live_office_arm64
    fi

    # Production sidecar publish guard:
    # - Scheduled runs never publish to channel="latest" and never escalate via workflow dispatch.
    #   If a new engine revision isn't published yet, skip desktop on the scheduled run so CLI + Node ship unblocked.
    # - Manual workflow_dispatch runs that would publish a new sidecar engine to channel="latest"
    #   require an authorized releaser (matching latest CLI/desktop authorization).
    if [ "$build_browser_engine" = true ] || [ "$build_office_engine" = true ]; then
      if [ "$GITHUB_EVENT_NAME" = schedule ]; then
        disable_desktop_keep_cli "Sidecar engine(s) not yet published on opencode.ai/update (browser=$engine_release_version complete=$browser_complete, office=$office_release_version complete=$office_complete). Skipping desktop on scheduled dev run so CLI/Node ship unblocked; a releaser must dispatch release.yml on dev with engines=only to publish the new engine(s)."
      elif [ "$dry_run" != true ]; then
        require_releaser "Sidecar engine releases to latest"
      fi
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
fi

emit_outputs
