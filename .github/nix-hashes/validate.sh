#!/usr/bin/env bash
# validate.sh <file>: fails unless <file> has the exact canonical shape of nix/hashes.json, so the hashes bot can only
# ever publish SRI SHA-256 hashes. Used by bot-nix-hashes.yml before it commits, by check-bot-scope.yml on the bot's
# pull request, and by check-nix.yml on every pull request.
# Adding a system to the flake means adding it to SYSTEMS here.
set -euo pipefail

file=${1:?usage: validate.sh <file>}
SYSTEMS='["aarch64-darwin","aarch64-linux","x86_64-linux"]'

fail() {
  echo "::error::$file: $*" >&2
  exit 1
}

if [ ! -f "$file" ] || [ -L "$file" ]; then fail "not a regular file"; fi
[ "$(wc -c < "$file")" -lt 4096 ] || fail "4096 bytes or larger"
jq -se 'length == 1' "$file" > /dev/null 2>&1 || fail "not a single JSON value"
jq -e --argjson systems "$SYSTEMS" '
  def sri:
    type == "string" and test("\\Asha256-[A-Za-z0-9+/]{42}[AEIMQUYcgkosw048]=\\z");
  def sys_hashes:
    type == "object" and keys == $systems and all(.[]; sri);
  def cargo_git_key:
    type == "string"
    and test("\\Ahttps://[A-Za-z0-9.-]+(/[A-Za-z0-9_.-]+)+#[0-9a-f]{40}\\z")
    and (contains(".git#") | not)
    and (contains("..") | not);

  type == "object"
  and keys == ["desktop", "nodeModules"]
  and (.nodeModules | sys_hashes)
  and (.desktop | type == "object")
  and (.desktop | keys == ["cargoGit", "ghosttyVtTarball", "ghosttyVtZigCache", "zig"])
  and (.desktop.ghosttyVtTarball | sri)
  and (.desktop.ghosttyVtZigCache | sri)
  and (.desktop.zig | sys_hashes)
  and (.desktop.cargoGit | type == "object")
  and (.desktop.cargoGit | length >= 1 and length <= 16)
  and (.desktop.cargoGit | to_entries | all(.[]; (.key | cargo_git_key) and (.value | sri)))
' "$file" > /dev/null || fail "invalid nix/hashes.json schema"
# The canonical form rules out duplicate keys and anything else jq would drop on parse.
jq -S . "$file" | cmp -s - "$file" || fail "not formatted as jq -S . prints it"
echo "$file: valid"
