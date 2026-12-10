#!/usr/bin/env bash
set -euo pipefail

: "${TAP_NAME:?Missing Homebrew tap name}"
: "${GITHUB_SHA:?Missing checked-out commit}"
: "${GITHUB_STEP_SUMMARY:?Missing Actions summary path}"

branch=$(git symbolic-ref HEAD)
verify_checkout() {
  local head current_branch remote_head status
  head=$(git rev-parse HEAD)
  current_branch=$(git symbolic-ref -q HEAD) || current_branch=''
  remote_head=$(git rev-parse refs/remotes/origin/HEAD)
  status=$(git status --porcelain --untracked-files=all)
  if [[ "$head" != "$GITHUB_SHA" || "$remote_head" != "$GITHUB_SHA" ||
        "$current_branch" != "$branch" || -n "$status" ]]; then
    echo "::error::Tap checkout drifted from the clean default-branch commit; stopped before another formula."
    return 1
  fi
}
verify_checkout

files=$(git ls-files -- 'Formula/*.rb')
if [[ -z "$files" ]]; then
  echo "::error::No tracked tap formulas found."
  exit 1
fi

log=$(mktemp)
trap 'rm -f -- "$log"' EXIT
result=0
while IFS= read -r file; do
  name=${file##*/}
  name="$TAP_NAME/${name%.rb}"
  echo "::group::$name"
  if ! spec=$(timeout --kill-after=5s 30s brew ruby -e \
      'require "formulary"; puts Formulary.from_path(ARGV.fetch(0)).stable ? "stable" : "head-only"' "$PWD/$file"); then
    outcome=failed
    result=1
  elif [[ "$spec" == head-only ]]; then
    outcome='HEAD-only; stable release check not applicable'
  elif [[ "$spec" != stable ]]; then
    echo "::error::Unexpected formula specification."
    outcome=failed
    result=1
  elif timeout --kill-after=5s 120s brew bump --no-fork --open-pr --formulae --full-name --bump-synced "$name" 2>&1 | tee "$log" &&
       ! grep -Eq '^(Latest livecheck version:| +[[:alnum:]_-]+:) +(error:|unable to get versions)' "$log"; then
    outcome=completed
  else
    outcome=failed
    result=1
  fi
  echo "::endgroup::"
  printf -- '- %s — %s\n' "$name" "$outcome" >> "$GITHUB_STEP_SUMMARY"
  if [[ "$outcome" == failed ]]; then
    echo "::warning::$name could not complete its upstream check or PR update."
  fi
  verify_checkout
done <<< "$files"
exit "$result"
