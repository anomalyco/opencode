#!/usr/bin/env bash
# publish.sh <catalogs-dir>: run from a checkout of dev. Validates generated TS and Rust catalog JSON files in
# <catalogs-dir>/{ts,rs}, commits them on `catalog-refresh` on top of dev, opens or updates the pull request into dev,
# and dispatches CI workflows on the branch. Closes the pull request instead when dev already has these catalogs.
# Never enables auto-merge and never runs repository code.
set -euo pipefail
shopt -s nullglob

new=$(realpath "$1")
branch=catalog-refresh
title="chore(ai): refresh models.dev catalogs"
ts_dir=packages/ai/src/providers/catalog
rs_dir=packages/ai-rs/crates/opencode-ai/catalog
: "${GH_REPO:?}"
git=(git -c core.hooksPath=/dev/null -c user.name='github-actions[bot]' -c user.email='41898282+github-actions[bot]@users.noreply.github.com')

fail() {
  echo "::error::$*" >&2
  exit 1
}

[ -d "$new/ts" ] && [ -d "$new/rs" ] || fail "expected ts/ and rs/ subdirectories in $new"

ts_files=("$new"/ts/*.json)
rs_files=("$new"/rs/*.json)
[ "${#ts_files[@]}" -gt 0 ] || fail "no catalog JSON files in $new/ts"
[ "${#ts_files[@]}" -eq "${#rs_files[@]}" ] || fail "TS and Rust catalog file counts differ"

names=()
for ts_file in "${ts_files[@]}"; do
  name=$(basename "$ts_file")
  [[ "$name" =~ ^[a-z0-9-]+\.json$ ]] || fail "unexpected catalog filename: $name"
  rs_file="$new/rs/$name"
  [ -f "$ts_file" ] && [ ! -L "$ts_file" ] || fail "$ts_file: not a regular file"
  [ -f "$rs_file" ] && [ ! -L "$rs_file" ] || fail "$rs_file: not a regular file"
  jq -se 'length == 1 and (.[0] | type == "object" and length > 0)' "$ts_file" > /dev/null 2>&1 ||
    fail "$name: expected a single non-empty JSON object"
  cmp -s "$ts_file" "$rs_file" || fail "$name: TS and Rust copies are not byte-for-byte identical"
  names+=("$name")
done

"${git[@]}" fetch --no-tags --depth=1 origin "+refs/heads/dev:refs/remotes/origin/dev"

# Only a same-repository pull request is the bot's; a fork can use the same branch name.
find_pr() {
  gh pr list --repo "$GH_REPO" --base dev --head "$branch" --state open --json number,isCrossRepository \
    --jq 'map(select(.isCrossRepository | not)) | .[0].number // empty'
}
pr=$(find_pr)

"${git[@]}" checkout -B "$branch" origin/dev

for name in "${names[@]}"; do
  cp "$new/ts/$name" "$ts_dir/$name"
  cp "$new/rs/$name" "$rs_dir/$name"
done

"${git[@]}" add -- "$ts_dir" "$rs_dir"

if "${git[@]}" diff --cached --quiet; then
  echo "dev already has these catalogs"
  if [ -n "$pr" ]; then
    gh pr close "$pr" --repo "$GH_REPO" --delete-branch --comment "dev already has these catalogs."
  fi
  echo "### models.dev catalogs" >> "${GITHUB_STEP_SUMMARY:-/dev/null}"
  echo "Status: dev already up to date" >> "${GITHUB_STEP_SUMMARY:-/dev/null}"
  exit 0
fi

# Skip force-pushing and re-dispatching CI if an open PR already has the exact same catalogs and merges cleanly.
if [ -n "$pr" ]; then
  if "${git[@]}" fetch --no-tags --depth=1 origin "+refs/heads/$branch:refs/remotes/origin/$branch" 2>/dev/null; then
    mergeable=$(gh pr view "$pr" --repo "$GH_REPO" --json mergeable --jq .mergeable 2>/dev/null || true)
    if [ "$mergeable" = "MERGEABLE" ] && "${git[@]}" diff --cached --quiet "origin/$branch" -- "$ts_dir" "$rs_dir"; then
      echo "PR #$pr already has these catalogs"
      echo "### models.dev catalogs" >> "${GITHUB_STEP_SUMMARY:-/dev/null}"
      echo "Status: pull request #$pr already up to date" >> "${GITHUB_STEP_SUMMARY:-/dev/null}"
      exit 0
    fi
  fi
fi

"${git[@]}" commit --no-verify -m "$title"

changed=$("${git[@]}" diff --name-only origin/dev HEAD)
[ -n "$changed" ] || fail "the commit changes no files"
while IFS= read -r changed_file; do
  [[ "$changed_file" =~ ^packages/(ai/src/providers|ai-rs/crates/opencode-ai)/catalog/[a-z0-9-]+.json$ ]] ||
    fail "the commit changes an unexpected file: $changed_file"
done <<< "$changed"

"${git[@]}" push --no-verify --force origin "HEAD:refs/heads/$branch"

if [ -z "$pr" ]; then
  body=$(cat <<'BODY'
Refreshes the bundled models.dev provider catalogs for both `@opencode/ai` (`packages/ai/src/providers/catalog/*.json`) and `opencode-ai` (`packages/ai-rs/crates/opencode-ai/catalog/*.json`) using `bun run --cwd packages/ai catalog`.

Auto-merge is disabled; an agent or human merges this PR once CI is green.
BODY
)
  gh pr create --repo "$GH_REPO" --base dev --head "$branch" --title "$title" --body "$body"
  pr=$(find_pr)
fi

# Pushes and pull requests made with GITHUB_TOKEN start no workflows; dispatches do. These run the checks
# dev requires plus the Rust catalog drift check on the new head. check-test is scoped to the packages that
# read the bundled catalogs so a daily refresh skips Windows, builds, and browser suites while still
# reporting the required unit (linux) check.
for workflow in check.yml check-ai-rs.yml check-ai-blood.yml check-bot-scope.yml; do
  gh workflow run "$workflow" --repo "$GH_REPO" --ref "$branch"
done
gh workflow run check-test.yml --repo "$GH_REPO" --ref "$branch" -f packages="@opencode/ai @opencode/core"

echo "### models.dev catalogs" >> "${GITHUB_STEP_SUMMARY:-/dev/null}"
echo "Updated pull request #$pr" >> "${GITHUB_STEP_SUMMARY:-/dev/null}"
