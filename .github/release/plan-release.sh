#!/usr/bin/env bash
# plan-release.sh: decides version, channel, npm dist-tag, desktop build settings, and auto-checked
# sidecar engine build flags from event, ref, dispatch inputs, and the 4 declarative engine version
# files. Writes outputs to $GITHUB_OUTPUT.
#
#   schedule or plain dev dispatch (mode=release, bump=none, version="")
#     -> dev      0.0.0-dev-<run>    npm tag dev; desktop builds only when sidecar engines are already live
#   releaser dispatch on dev with bump!=none or version!="" (mode=release)
#     -> latest   x.y.z              npm tag latest, desktop + any missing sidecar engines; notes + verify required
#   releaser dispatch on dev with mode=engines-only (notes required)
#     -> dev      0.0.0-dev-<run>    builds, verifies, and publishes new sidecar engine revision to latest; verify required
#   releaser dispatch on dev with mode=desktop-recovery + version=x.y.z + notes
#     -> latest   x.y.z              rebuilds & publishes desktop from existing tag v<x.y.z> (no npm/tag mutation,
#                                    no sidecar promotion, verifies tag's own engine pins, requires verify gate);
#                                    if latest desktop ALREADY equals x.y.z AND a draft v<x.y.z> GitHub release exists,
#                                    enters attach-only recovery (desktop_attach_only=true) to verify & attach published
#                                    desktop files from metadata.files and finalize without rebuilding or re-POSTing.
#   releaser dispatch on dev with mode=set-staging + version=x.y.z + staging_percentage=0|5|25|50|100
#     -> latest   x.y.z              updates ONLY stagingPercentage across all 4 desktop*.yml manifests on live
#                                    latest/desktop/opencode (releasers only, ~5s, no build, no services/update edit)
#   push or dispatch on beta
#     -> beta     0.0.0-beta-<run>   no-op
#   pull_request
#     -> pr       0.0.0-pr-<run>     everything, dry run
#
# Every latest publication (CLI, desktop, sidecar engines, desktop-recovery) requires an allowlisted
# releaser, non-blank reviewed release notes, and the verify release gate.
. "$(dirname "$0")/lib.sh"

require_releaser() {
  local reason=${1:-"Stable releases"}
  local actor=${GITHUB_TRIGGERING_ACTOR:-${GITHUB_ACTOR:-}}
  [ -n "$actor" ] || die "$reason can only be started by releasers; the triggering actor is unknown"
  if ! (shopt -s nocasematch; [[ "$actor" = thdxr || "$actor" = Hona || "$actor" = rekram1-node ]]); then
    die "$actor is not allowed to start $reason"
  fi
}

UPDATE_BASE_URL=${OPENCODE_UPDATE_BASE_URL:-https://opencode.ai/update}
UPDATE_BASE_URL=${UPDATE_BASE_URL%/}

# Normalize neutral interactive choice defaults ("none" for bump, "default" for staging_percentage, "release" for mode).
bump_input=${INPUT_BUMP:-}
[ "$bump_input" != none ] || bump_input=""
case "$bump_input" in
  "" | patch | minor | major) ;;
  *) die "Invalid bump input '$bump_input' (expected none, patch, minor, or major)" ;;
esac

version_input=${INPUT_VERSION:-}

mode_input=${INPUT_MODE:-release}
[ -n "$mode_input" ] || mode_input=release
case "$mode_input" in
  release | engines-only | desktop-recovery | set-staging) ;;
  *) die "Invalid mode input '$mode_input' (expected release, engines-only, desktop-recovery, or set-staging)" ;;
esac

staging_input=${INPUT_STAGING_PERCENTAGE:-}
[ "$staging_input" != default ] || staging_input=""
if [ -n "$staging_input" ]; then
  [[ "$staging_input" =~ ^([0-9]|[1-9][0-9]|100)$ ]] || die "Invalid staging_percentage '$staging_input' (expected default or 0-100)"
fi

versioned=false
if [ -n "$bump_input" ] || [ -n "$version_input" ]; then versioned=true; fi

# Reject non-default dispatch inputs outside workflow_dispatch on refs/heads/dev.
if [ "$mode_input" != release ] && { [ "$GITHUB_EVENT_NAME" != workflow_dispatch ] || [ "$GITHUB_REF" != refs/heads/dev ]; }; then
  die "mode=$mode_input can only be dispatched on refs/heads/dev"
fi
if [ -n "$staging_input" ] && { [ "$GITHUB_EVENT_NAME" != workflow_dispatch ] || [ "$GITHUB_REF" != refs/heads/dev ]; }; then
  die "staging_percentage can only be dispatched on refs/heads/dev"
fi
if [ "$mode_input" = release ] && [ -n "$staging_input" ] && [ "$versioned" = false ]; then
  die "staging_percentage with mode=release requires bump or version (use mode=set-staging with version and staging_percentage to adjust a live release)"
fi

# Defaults for all outputs
version=""
channel=""
npm_tag=""
dry_run=false
staging_percentage=100
cli=false
desktop=false
node=false
release=false
desktop_recovery=false
desktop_attach_only=false
set_staging=false
tag_ref=""
tag_sha=""
need_verify=false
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
    echo "staging_percentage=$staging_percentage"
    echo "cli=$cli"
    echo "desktop=$desktop"
    echo "node=$node"
    echo "release=$release"
    echo "desktop_recovery=$desktop_recovery"
    echo "desktop_attach_only=$desktop_attach_only"
    echo "set_staging=$set_staging"
    echo "tag_ref=$tag_ref"
    echo "tag_sha=$tag_sha"
    echo "need_verify=$need_verify"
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

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

browser_lock="packages/desktop/apps/browser-engine/Cargo.lock"
browser_installer="packages/desktop/crates/browser-pane/src/installer.rs"
office_lock="packages/desktop/apps/office-engine/Cargo.lock"
office_installer="packages/desktop/features/office/src/engine/installer.rs"

# Mode 1: engines-only production promotion on dev (releasers only + non-blank release_notes + verify gate).
if [ "$mode_input" = engines-only ]; then
  [ "$versioned" = false ] && [ -z "$staging_input" ] ||
    die "mode=engines-only cannot be combined with bump, version, or staging_percentage"
  [ -n "${INPUT_RELEASE_NOTES//[[:space:]]/}" ] ||
    die "Sidecar engine promotion to latest requires non-blank reviewed release_notes"
  require_releaser "Sidecar engine releases to latest"
  channel=dev
  need_verify=true
  version="0.0.0-dev-$GITHUB_RUN_NUMBER"
  if [ "${GITHUB_RUN_ATTEMPT:-1}" != 1 ]; then version="$version.$GITHUB_RUN_ATTEMPT"; fi

# Mode 2: desktop-recovery for the active latest CLI release whose desktop assets failed.
# Requires releaser, non-blank release_notes, verify gate, exact tag resolution, live CLI match,
# missing desktop targets for that version, and pre-published engine dependencies (never promotes engines).
elif [ "$mode_input" = desktop-recovery ]; then
  [ -z "$bump_input" ] || die "mode=desktop-recovery requires explicit version, not bump"
  [ -n "$version_input" ] || die "mode=desktop-recovery requires version (e.g. 2.6.0)"
  [ -n "${INPUT_RELEASE_NOTES//[[:space:]]/}" ] ||
    die "mode=desktop-recovery requires non-blank reviewed release_notes"
  if ! [[ "$version_input" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || [[ "$version_input" == 0.0.0-* ]]; then
    die "Invalid recovery version: $version_input"
  fi
  require_releaser "Desktop recovery releases"

  # 1. Verify this version matches the current active latest CLI and does not already have live Rune desktop targets.
  cli_live="$work/cli-live.json"
  cli_status=$(curl -sS --retry 3 --connect-timeout 15 --max-time 30 -w '%{http_code}' \
    "$UPDATE_BASE_URL/api/latest/cli/opencode" -o "$cli_live" || echo "000")
  [ "$cli_status" = 200 ] || die "Could not verify active latest CLI on $UPDATE_BASE_URL (HTTP $cli_status)."
  live_cli_ver=$(jq -r '.version // ""' "$cli_live" 2>/dev/null || true)
  [ "$live_cli_ver" = "$version_input" ] ||
    die "Desktop recovery is only allowed for the current active latest CLI release (live CLI is '$live_cli_ver', requested '$version_input'); refusing to reactivate an older version."

  desktop_live="$work/desktop-live.json"
  desktop_status=$(curl -sS --retry 3 --connect-timeout 15 --max-time 30 -w '%{http_code}' \
    "$UPDATE_BASE_URL/api/latest/desktop/opencode" -o "$desktop_live" || echo "000")
  if [ "$desktop_status" = 200 ]; then
    live_desktop_ver=$(jq -r '.version // ""' "$desktop_live" 2>/dev/null || true)
    has_targets=$(jq -r 'if (.metadata.targets | type) == "object" then "true" else "false" end' "$desktop_live" 2>/dev/null || echo "false")
    if [ "$live_desktop_ver" = "$version_input" ] && [ "$has_targets" = true ]; then
      # If desktop is already live for this version AND GitHub release v<version> is still a draft,
      # enter attach-only recovery (verify & attach published files from metadata.files without rebuilding).
      gh_is_draft=""
      if [ -n "${OPENCODE_RECOVERY_GH_DRAFT:-}" ]; then
        gh_is_draft=$OPENCODE_RECOVERY_GH_DRAFT
      else
        gh_err="$work/gh-err.txt"
        if gh_is_draft=$(gh release view "v$version_input" --repo "${GITHUB_REPOSITORY:?Missing GITHUB_REPOSITORY}" --json isDraft --jq .isDraft 2>"$gh_err"); then
          :
        elif grep -qi 'release not found' "$gh_err"; then
          gh_is_draft=missing
        else
          die "Could not inspect GitHub release v$version_input: $(cat "$gh_err")"
        fi
      fi
      if [ "$gh_is_draft" = true ]; then
        [ -z "$staging_input" ] || die "Desktop $version_input is already live on $UPDATE_BASE_URL; run attach-only desktop-recovery without staging_percentage, then use mode=set-staging to adjust rollout."
        jq -e '
          (.metadata.files | type == "object")
          and (.metadata.files as $f
               | ["opencode-desktop-mac-arm64.zip","opencode-desktop-mac-arm64.tar.zst","opencode-desktop-mac-arm64.dmg",
                  "opencode-desktop-mac-x64.zip","opencode-desktop-mac-x64.tar.zst","opencode-desktop-mac-x64.dmg",
                  "opencode-desktop-win-x64.zip","opencode-desktop-win-x64.tar.zst","opencode-desktop-win-x64.exe",
                  "opencode-desktop-win-arm64.zip","opencode-desktop-win-arm64.tar.zst","opencode-desktop-win-arm64.exe",
                  "opencode-desktop-linux-x86_64.tar.zst","opencode-desktop-linux-x86_64.AppImage","opencode-desktop-linux-amd64.deb","opencode-desktop-linux-x86_64.rpm",
                  "opencode-desktop-linux-arm64.tar.zst","opencode-desktop-linux-arm64.AppImage","opencode-desktop-linux-arm64.deb","opencode-desktop-linux-aarch64.rpm"]
               | all(. as $k | ($f[$k] | type == "object")
                     and ($f[$k].url | type == "string") and ($f[$k].url | length > 0)
                     and ($f[$k].sha256 | type == "string") and ($f[$k].sha256 | test("^[0-9a-f]{64}$"))
                     and ($f[$k].size | type == "number") and ($f[$k].size > 0)))
        ' "$desktop_live" > /dev/null ||
          die "Live desktop $version_input metadata.files is incomplete; cannot enter attach-only recovery."
        desktop_attach_only=true
      else
        die "Desktop $version_input is already live on $UPDATE_BASE_URL with Rune targets and GitHub release v$version_input is not a draft (isDraft='$gh_is_draft'); ship a new version instead of overwriting an existing desktop release."
      fi
    fi
  elif [ "$desktop_status" != 404 ]; then
    die "Could not check current latest desktop release on $UPDATE_BASE_URL (HTTP $desktop_status)."
  fi

  # 2. Resolve tag v<version> to one immutable commit SHA (and for full rebuild, read its 4 sidecar version files).
  tag_ref="refs/tags/v$version_input"
  if [ -n "${OPENCODE_RECOVERY_TAG_DIR:-}" ]; then
    tag_sha="${GITHUB_SHA:-0000000000000000000000000000000000000000}"
    browser_lock="$OPENCODE_RECOVERY_TAG_DIR/packages/desktop/apps/browser-engine/Cargo.lock"
    browser_installer="$OPENCODE_RECOVERY_TAG_DIR/packages/desktop/crates/browser-pane/src/installer.rs"
    office_lock="$OPENCODE_RECOVERY_TAG_DIR/packages/desktop/apps/office-engine/Cargo.lock"
    office_installer="$OPENCODE_RECOVERY_TAG_DIR/packages/desktop/features/office/src/engine/installer.rs"
  else
    ref_json=$(gh api "repos/${GITHUB_REPOSITORY:?Missing GITHUB_REPOSITORY}/git/ref/tags/v$version_input" 2>/dev/null) ||
      die "Tag v$version_input does not exist; mode=desktop-recovery can only recover an already-tagged stable release."
    obj_type=$(jq -er '.object.type' <<< "$ref_json")
    obj_sha=$(jq -er '.object.sha' <<< "$ref_json")
    if [ "$obj_type" = tag ]; then
      tag_sha=$(gh api "repos/$GITHUB_REPOSITORY/git/tags/$obj_sha" --jq '.object.sha')
    else
      tag_sha=$obj_sha
    fi
    [[ "$tag_sha" =~ ^[0-9a-f]{40}$ ]] || die "Could not resolve tag v$version_input to a commit SHA (got '$tag_sha')."
    if [ "$desktop_attach_only" != true ]; then
      mkdir -p "$work/tag"
      fetch_tag_file() {
        local rel=$1 dst=$2
        gh api "repos/$GITHUB_REPOSITORY/contents/$rel?ref=$tag_sha" --jq '.content' | tr -d '\n\r' | base64 -d > "$dst" ||
          die "Could not fetch $rel at tag v$version_input ($tag_sha)."
      }
      browser_lock="$work/tag/browser-Cargo.lock"
      browser_installer="$work/tag/browser-installer.rs"
      office_lock="$work/tag/office-Cargo.lock"
      office_installer="$work/tag/office-installer.rs"
      fetch_tag_file "packages/desktop/apps/browser-engine/Cargo.lock" "$browser_lock"
      fetch_tag_file "packages/desktop/crates/browser-pane/src/installer.rs" "$browser_installer"
      fetch_tag_file "packages/desktop/apps/office-engine/Cargo.lock" "$office_lock"
      fetch_tag_file "packages/desktop/features/office/src/engine/installer.rs" "$office_installer"
    fi
  fi

  channel=latest
  version=$version_input
  desktop_recovery=true
  if [ "$desktop_attach_only" = true ]; then
    desktop=false
    need_verify=false
  else
    desktop=true
    need_verify=true
    desktop_channel=stable
    desktop_profile=release
    desktop_symbols=1
    staging_percentage=${staging_input:-100}
  fi

# Mode 3: live staging_percentage dial on an already-published latest desktop version (~5s, no rebuild).
elif [ "$mode_input" = set-staging ]; then
  [ -z "$bump_input" ] || die "mode=set-staging requires explicit version, not bump"
  [ -n "$version_input" ] || die "mode=set-staging requires version (e.g. 2.6.0)"
  if ! [[ "$version_input" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || [[ "$version_input" == 0.0.0-* ]]; then
    die "Invalid version for set-staging: $version_input"
  fi
  case "$staging_input" in
    0 | 5 | 25 | 50 | 100) ;;
    *) die "mode=set-staging requires staging_percentage in 0, 5, 25, 50, or 100 (got '${INPUT_STAGING_PERCENTAGE:-}')" ;;
  esac
  require_releaser "Live staging percentage changes"
  channel=latest
  version=$version_input
  staging_percentage=$staging_input
  set_staging=true

# Mode 4: standard release flow
else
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

  if [ "$channel" = latest ] && [ -n "$version_input" ]; then
    version=$version_input
  elif [ "$channel" = latest ]; then
    current=$(curl -fsS https://registry.npmjs.org/-/package/@opencode%2fcli/dist-tags | jq -r .latest)
    [[ "$current" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)$ ]] || die "Unexpected latest version: $current"
    major=${BASH_REMATCH[1]} minor=${BASH_REMATCH[2]} patch=${BASH_REMATCH[3]}
    case "$bump_input" in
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
    [ "$status" != 200 ] || die "@opencode/cli@$version is already published (use mode=desktop-recovery to rebuild desktop only)"
  fi

  case "$channel" in
    latest)
      npm_tag=latest cli=true desktop=true node=false release=true need_verify=true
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

# Only explicit versioned releases (not recovery), mode=engines-only, and PR dry runs may promote sidecars.
can_promote_engines=false
if { [ "$channel" = latest ] && [ "$desktop_recovery" != true ]; } || [ "$mode_input" = engines-only ] || [ "$dry_run" = true ]; then
  can_promote_engines=true
fi

if [ "$desktop" = true ] || [ "$mode_input" = engines-only ]; then
  sidecar_ok=true
  sidecar_err=""
  if [ ! -f "$browser_lock" ] || [ ! -f "$browser_installer" ] || [ ! -f "$office_lock" ] || [ ! -f "$office_installer" ]; then
    sidecar_ok=false
    sidecar_err="Missing declarative sidecar engine version files."
  fi

  if [ "$sidecar_ok" = true ]; then
    cef_version=$((grep -A1 '^name = "cef-dll-sys"$' "$browser_lock" || true) |
      sed -n 's/^version = "[^"]*+\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)"$/\1/p')
    engine_revision=$(sed -n 's/^pub const ENGINE_REVISION: u32 = \([0-9][0-9]*\);$/\1/p' "$browser_installer" || true)
    bo_ver=$((grep -A1 '^name = "betteroffice-opc"$' "$office_lock" || true) |
      sed -n 's/^version = "\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)"$/\1/p')
    office_revision=$(sed -n 's/^pub const OFFICE_ENGINE_REVISION: u32 = \([0-9][0-9]*\);$/\1/p' "$office_installer" || true)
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
    if [ "$channel" = latest ] || [ "$mode_input" = engines-only ]; then
      die "$sidecar_err Refusing to proceed with production release while sidecar state cannot be verified."
    fi
    disable_desktop_keep_cli "$sidecar_err Disabling desktop for this $channel run so CLI/Node continue unblocked."
  else
    browser_complete=$(sed -n 's/^complete=//p' <<< "$browser_state")
    browser_in_history=$(sed -n 's/^in_history=//p' <<< "$browser_state")
    browser_mode=$(sed -n 's/^mode=//p' <<< "$browser_state")
    cef_complete=$(sed -n 's/^cef_complete=//p' <<< "$browser_state")
    live_browser_x64=$(sed -n 's/^linux_x64_sha256=//p' <<< "$browser_state")
    live_browser_arm64=$(sed -n 's/^linux_arm64_sha256=//p' <<< "$browser_state")
    live_cef_x64=$(sed -n 's/^cef_linux_x64_sha256=//p' <<< "$browser_state")
    live_cef_arm64=$(sed -n 's/^cef_linux_arm64_sha256=//p' <<< "$browser_state")

    office_complete=$(sed -n 's/^complete=//p' <<< "$office_state")
    office_in_history=$(sed -n 's/^in_history=//p' <<< "$office_state")
    live_office_x64=$(sed -n 's/^linux_x64_sha256=//p' <<< "$office_state")
    live_office_arm64=$(sed -n 's/^linux_arm64_sha256=//p' <<< "$office_state")

    # Fail fast before building/signing if a requested version already exists in history/live but is revoked/incomplete.
    if [ "$browser_complete" = false ] && [ "$browser_in_history" = true ]; then
      if [ "$channel" = latest ] || [ "$mode_input" = engines-only ]; then
        die "Browser engine $engine_release_version already exists in live/history (revoked or incomplete); bump ENGINE_REVISION instead of republishing."
      fi
      disable_desktop_keep_cli "Browser engine $engine_release_version is revoked/incomplete in history; skipping desktop on $channel."
    elif [ "$office_complete" = false ] && [ "$office_in_history" = true ]; then
      if [ "$channel" = latest ] || [ "$mode_input" = engines-only ]; then
        die "Office engine $office_release_version already exists in live/history (revoked or incomplete); bump OFFICE_ENGINE_REVISION instead of republishing."
      fi
      disable_desktop_keep_cli "Office engine $office_release_version is revoked/incomplete in history; skipping desktop on $channel."
    else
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

      if [ "$mode_input" = engines-only ] && [ "$build_browser_engine" = false ] && [ "$build_office_engine" = false ]; then
        die "Both browser-engine ($engine_release_version) and office-engine ($office_release_version) are already published on opencode.ai/update; bump ENGINE_REVISION or OFFICE_ENGINE_REVISION to publish a new engine."
      fi

      if [ "$desktop_recovery" = true ] && { [ "$build_browser_engine" = true ] || [ "$build_office_engine" = true ]; }; then
        die "Desktop recovery cannot promote missing sidecar engines (browser=$engine_release_version complete=$browser_complete, office=$office_release_version complete=$office_complete); promote them first with mode=engines-only."
      fi

      if [ "$can_promote_engines" != true ] && { [ "$build_browser_engine" = true ] || [ "$build_office_engine" = true ]; }; then
        disable_desktop_keep_cli "Sidecar engine(s) not yet published on opencode.ai/update (browser=$engine_release_version complete=$browser_complete, office=$office_release_version complete=$office_complete). Skipping desktop on $channel run so CLI/Node ship unblocked; a releaser must dispatch release.yml on dev with mode=engines-only and reviewed release_notes to promote the new engine(s)."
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
fi

emit_outputs
