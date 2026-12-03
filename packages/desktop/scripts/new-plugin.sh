#!/usr/bin/env bash
# 5-second scaffolder for OpenCode (Rune) PsychoScript plugins (.ts, .tsx, or .js).
# Thin wrapper around scripts/new-plugin.mjs using Bun (preferred) or Node.js >= 18.
# Usage: scripts/new-plugin.sh <name> [--ts|--tsx|--js] [--dir <parent-dir>] [--force]
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
exec bash "$ROOT/scripts/guardrails/run-js.sh" "$ROOT/scripts/new-plugin.mjs" "$@"