#!/usr/bin/env bash
set -euo pipefail

# Start at the parent so the new tag cannot select itself.
previous=$(git describe --tags --abbrev=0 HEAD^ 2>/dev/null || true)
range=HEAD
if [[ -n "$previous" ]]; then
    range="refs/tags/$previous..HEAD"
fi

repo_url="$GITHUB_SERVER_URL/$GITHUB_REPOSITORY"
echo "## What's Changed"
git log --reverse --abbrev=7 --format="* %s ([\`%h\`]($repo_url/commit/%H))" "$range" |
    sed -E 's/^\* ([[:alnum:]_-]+(\([^)]+\))?!?): /* **\1**: /'

if [[ -n "$previous" ]]; then
    printf '\n%s/compare/%s...%s\n' "$repo_url" "$previous" "$GITHUB_REF_NAME"
fi
