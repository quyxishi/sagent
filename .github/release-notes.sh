#!/usr/bin/env bash
set -euo pipefail

# Start at the parent so the new tag cannot select itself.
previous=$(git describe --tags --abbrev=0 HEAD^ 2>/dev/null || true)
range=HEAD
if [[ -n "$previous" ]]; then
    range="refs/tags/$previous..HEAD"
fi

echo "## What's Changed"
git log --reverse --format='* %s (%H)' "$range" |
    sed -E 's/^\* ([[:alnum:]_-]+(\([^)]+\))?!?): /* **\1**: /'

if [[ -n "$previous" ]]; then
    printf '\n%s/%s/compare/%s...%s\n' "$GITHUB_SERVER_URL" "$GITHUB_REPOSITORY" "$previous" "$GITHUB_REF_NAME"
fi
