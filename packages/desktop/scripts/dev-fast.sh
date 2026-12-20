#!/usr/bin/env bash
# Fast edit-compile-run loop for OpenCode (Rune) on macOS/Linux.
# Uses the `dev-fast` profile (`debug = 0` on workspace crates, 64 codegen units, `rune` at `-O2`),
# skips optional stories and the office feature crate via `--no-default-features --features knobs`,
# externalizes non-English locales via `OPENCODE_RUNE_BUNDLE_I18N=1` (~8 MiB less `.rodata` per
# relink while keeping all locales available at runtime), and enables plugin hot reload.
#
# Usage:
#   scripts/dev-fast.sh [app args...]
#   OPENCODE_DEV_OFFICE=1 scripts/dev-fast.sh [app args...]
#   OPENCODE_DEV_SCCACHE=1 scripts/dev-fast.sh [app args...]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
cd "$ROOT"

# Keep English embedded and load the other locales on demand from `target/dev-fast/i18n/`
# without enabling `apps/desktop`'s macOS font-bundle `cfg(bundle_assets)`.
export OPENCODE_RUNE_BUNDLE_I18N="${OPENCODE_RUNE_BUNDLE_I18N:-1}"

# Enable compact unwind tables and cross-crate generic sharing on Apple Silicon when no wrapper
# (such as sccache) is configured via env or OPENCODE_DEV_SCCACHE=1.
if [ "$(uname -sm)" = "Darwin arm64" ] \
  && [ -z "${RUSTC_WRAPPER+x}" ] \
  && [ -z "${CARGO_BUILD_RUSTC_WRAPPER+x}" ] \
  && [ "${OPENCODE_DEV_SCCACHE:-0}" != "1" ] \
  && { [ "${OPENCODE_RUNE_COMPACT_UNWIND:-1}" = "1" ] || [ "${OPENCODE_RUNE_SHARE_GENERICS:-1}" = "1" ]; }; then
  export RUSTC_WRAPPER="$ROOT/apps/desktop/scripts/rustc-compact-unwind.sh"
fi

FEATURES="knobs"
if [ "${OPENCODE_DEV_OFFICE:-0}" = "1" ]; then
  FEATURES="knobs,office"
fi
# Keep build-time plugin embedding available when an env override requires it (matches dev.sh).
if [ "${OPENCODE_RUNE_EMBED_PLUGINS:-}" = "1" ] \
  || [ "${OPENCODE_RUNE_PACKAGED:-}" = "1" ] \
  || [ "${OPENCODE_RUNE_BUILD_CHANNEL:-local}" != "local" ]; then
  FEATURES="${FEATURES},embed-plugins"
fi

CARGO_ARGS=(run --profile dev-fast -p opencode-desktop --no-default-features --features "$FEATURES")

if [ "${OPENCODE_DEV_SCCACHE:-0}" = "1" ]; then
  CARGO_HOME_DIR="${CARGO_HOME:-$HOME/.cargo}"
  CARGO_CFG=""
  if [ -f "$CARGO_HOME_DIR/config" ]; then
    CARGO_CFG="$CARGO_HOME_DIR/config"
  elif [ -f "$CARGO_HOME_DIR/config.toml" ]; then
    CARGO_CFG="$CARGO_HOME_DIR/config.toml"
  fi
  CFG_HAS_BASEDIRS="0"
  CFG_BASEDIRS=""
  CFG_HAS_VERBATIM="0"
  CFG_VERBATIM=""
  CFG_HAS_BUILD_RF="0"
  CFG_UNPARSEABLE="0"

  if [ -n "$CARGO_CFG" ]; then
    # Parse user Cargo config with a spec-compliant TOML 1.0 parser (bun or python3 tomllib);
    # if neither is available or parsing fails, skip injection rather than dropping user settings.
    TOML_LINES=""
    if command -v bun >/dev/null 2>&1; then
      TOML_LINES="$(bun -e '
        const fs = require("fs");
        const cfg = Bun.TOML.parse(fs.readFileSync(process.argv[1], "utf8"));
        const env = (cfg && typeof cfg.env === "object" && cfg.env !== null) ? cfg.env : {};
        const readEnv = (k) => {
          if (!Object.prototype.hasOwnProperty.call(env, k)) return [false, "", true];
          const v = env[k];
          if (typeof v === "string") return [true, v, true];
          if (v && typeof v === "object" && typeof v.value === "string" && !v.force && !v.relative) return [true, v.value, true];
          return [true, "", false];
        };
        const [hasBd, bd, okBd] = readEnv("SCCACHE_BASEDIRS");
        const [hasVb, vb, okVb] = readEnv("SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS");
        const hasBrf = !!(cfg && typeof cfg.build === "object" && cfg.build !== null && Object.prototype.hasOwnProperty.call(cfg.build, "rustflags"));
        if (!okBd || !okVb || bd.includes("\n") || vb.includes("\n")) { console.log("UNPARSEABLE\t1"); process.exit(0); }
        if (hasBrf) console.log("HAS_BUILD_RF\t1");
        if (hasBd) console.log("BASEDIRS\t" + bd);
        if (hasVb) console.log("VERBATIM\t" + vb);
      ' "$CARGO_CFG" 2>/dev/null)" || CFG_UNPARSEABLE="1"
    elif command -v python3 >/dev/null 2>&1; then
      TOML_LINES="$(python3 -c '
import sys, tomllib
with open(sys.argv[1], "rb") as f:
    cfg = tomllib.load(f)
env = cfg.get("env") if isinstance(cfg.get("env"), dict) else {}
def read_env(k):
    if k not in env: return (False, "", True)
    v = env[k]
    if isinstance(v, str): return (True, v, True)
    if isinstance(v, dict) and isinstance(v.get("value"), str) and not v.get("force") and not v.get("relative"): return (True, v["value"], True)
    return (True, "", False)
has_bd, bd, ok_bd = read_env("SCCACHE_BASEDIRS")
has_vb, vb, ok_vb = read_env("SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS")
build = cfg.get("build")
has_brf = isinstance(build, dict) and "rustflags" in build
if not ok_bd or not ok_vb or "\n" in bd or "\n" in vb:
    print("UNPARSEABLE\t1")
    sys.exit(0)
if has_brf: print("HAS_BUILD_RF\t1")
if has_bd: print("BASEDIRS\t" + bd)
if has_vb: print("VERBATIM\t" + vb)
' "$CARGO_CFG" 2>/dev/null)" || CFG_UNPARSEABLE="1"
    else
      CFG_UNPARSEABLE="1"
    fi

    if [ "$CFG_UNPARSEABLE" = "0" ] && [ -n "$TOML_LINES" ]; then
      while IFS=$'\t' read -r k v; do
        case "$k" in
          HAS_BUILD_RF) CFG_HAS_BUILD_RF="1" ;;
          UNPARSEABLE)  CFG_UNPARSEABLE="1" ;;
          BASEDIRS)     CFG_HAS_BASEDIRS="1"; CFG_BASEDIRS="$v" ;;
          VERBATIM)     CFG_HAS_VERBATIM="1"; CFG_VERBATIM="$v" ;;
        esac
      done <<< "$TOML_LINES"
    fi
  fi

  EXPLICIT_EMPTY_BASEDIRS="0"
  if [ -n "${SCCACHE_BASEDIRS+x}" ] && [ -z "$SCCACHE_BASEDIRS" ]; then
    EXPLICIT_EMPTY_BASEDIRS="1"
  elif [ -z "${SCCACHE_BASEDIRS+x}" ] && [ "$CFG_HAS_BASEDIRS" = "1" ] && [ -z "$CFG_BASEDIRS" ]; then
    EXPLICIT_EMPTY_BASEDIRS="1"
  fi

  if [ "$CFG_UNPARSEABLE" = "1" ]; then
    echo "dev-fast: user Cargo config cannot be safely merged (unsupported/forced [env] entry or missing bun/python3 >= 3.11); skipping OPENCODE_DEV_SCCACHE injection to preserve settings." >&2
  elif [ "$EXPLICIT_EMPTY_BASEDIRS" = "1" ]; then
    echo "dev-fast: SCCACHE_BASEDIRS is explicitly empty; skipping basedir and --remap-path-prefix injection." >&2
  else
    BASEDIRS="$ROOT"
    for src in "${SCCACHE_BASEDIRS:-}" "$CFG_BASEDIRS"; do
      [ -z "$src" ] && continue
      IFS=':' read -r -a parts <<< "$src"
      for p in "${parts[@]}"; do
        [ -z "$p" ] && continue
        case ":$BASEDIRS:" in
          *":$p:"*) ;;
          *) BASEDIRS="$BASEDIRS:$p" ;;
        esac
      done
    done
    export SCCACHE_BASEDIRS="$BASEDIRS"

    # Merge shell + Cargo [env] verbatim env-deps and ensure CARGO_MANIFEST_DIR/PATH stay verbatim.
    VERBATIM=""
    for src in "${SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS:-}" "$CFG_VERBATIM" "CARGO_MANIFEST_DIR,CARGO_MANIFEST_PATH"; do
      [ -z "$src" ] && continue
      IFS=',' read -r -a items <<< "$src"
      for item in "${items[@]}"; do
        item="$(printf '%s' "$item" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')"
        [ -z "$item" ] && continue
        case ",$VERBATIM," in
          *",$item,"*) ;;
          *) VERBATIM="${VERBATIM:+$VERBATIM,}$item" ;;
        esac
      done
    done
    export SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS="$VERBATIM"

    if [ -n "${RUSTFLAGS+x}" ] || [ -n "${CARGO_ENCODED_RUSTFLAGS+x}" ] || [ -n "${CARGO_BUILD_RUSTFLAGS+x}" ] || [ "$CFG_HAS_BUILD_RF" = "1" ]; then
      echo "dev-fast: RUSTFLAGS / CARGO_ENCODED_RUSTFLAGS / build.rustflags is set; skipping --remap-path-prefix injection." >&2
    else
      HOST_TRIPLE="$(rustc -vV | sed -n 's/^host: //p')"
      RF_VAR="CARGO_TARGET_$(printf '%s' "$HOST_TRIPLE" | tr '[:lower:]-.' '[:upper:]__')_RUSTFLAGS"
      if [ -n "${!RF_VAR+x}" ]; then
        echo "dev-fast: $RF_VAR is set; skipping --remap-path-prefix injection." >&2
      else
        ESCAPED_ROOT="$(printf '%s' "$ROOT" | sed 's/\\/\\\\/g; s/"/\\"/g')"
        CARGO_ARGS+=(--config "target.${HOST_TRIPLE}.rustflags=[\"--remap-path-prefix=${ESCAPED_ROOT}=/w\"]")
      fi
    fi
  fi
fi

exec cargo "${CARGO_ARGS[@]}" -- --live --plugin-hot "$@"
