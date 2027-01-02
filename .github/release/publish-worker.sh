#!/usr/bin/env bash
# publish-worker.sh <opencode-worker-binaries dir>: uploads the standalone opencode-worker binaries
# to opencode.ai/files and registers the worker update artifact for OPENCODE_CHANNEL / OPENCODE_VERSION.
. "$(dirname "$0")/lib.sh"

dir=$1
worker=(
  "$dir/opencode-worker-linux-x86_64"
  "$dir/opencode-worker-linux-aarch64"
  "$dir/opencode-worker-darwin-arm64"
  "$dir/opencode-worker-darwin-x86_64"
)

files=$(upload_files "${worker[@]}")
publish_update worker opencode "$(jq -n --argjson files "$files" '{files: $files}')"
