#!/usr/bin/env bash
# publish-worker.sh <opencode-link-binaries dir>: uploads the standalone opencode-link binaries
# to opencode.ai/files and registers the link update artifact for OPENCODE_CHANNEL / OPENCODE_VERSION.
. "$(dirname "$0")/lib.sh"

dir=$1
binaries=(
  "$dir/opencode-link-linux-x86_64"
  "$dir/opencode-link-linux-aarch64"
  "$dir/opencode-link-darwin-arm64"
  "$dir/opencode-link-darwin-x86_64"
  "$dir/opencode-link-windows-x86_64.exe"
)

files=$(upload_files "${binaries[@]}")
publish_update link opencode "$(jq -n --argjson files "$files" '{files: $files}')"
