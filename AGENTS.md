# Repository instructions

## Git identity

Use the repository owner's Git identity for both the author and committer of every commit: `quyxishi <78678868+quyxishi@users.noreply.github.com>`.

Before committing, check the effective identities with `git var GIT_AUTHOR_IDENT` and `git var GIT_COMMITTER_IDENT`. If either differs, use the owner's identity for the commit through the `GIT_AUTHOR_NAME`, `GIT_AUTHOR_EMAIL`, `GIT_COMMITTER_NAME`, and `GIT_COMMITTER_EMAIL` environment variables. Leave global Git settings unchanged.

## Commit by stage

- Use the stages and substages in the task plan as commit boundaries. If a stage has substages, commit each completed substage separately. Otherwise, make one commit for the completed stage.
- Before moving on, run the checks relevant to the completed work and review `git diff --cached` to confirm that the commit contains only changes for that stage or substage. Keep unrelated changes out of the commit.
- Use subject-only commits in the form `type(scope): subject`. Use `type: subject` for dependency chores, formatting, and CI.
- Choose a scope that identifies the affected area. Write the subject in the imperative mood, start it with a lowercase letter, and omit the final period.
- Examples include `chore: update uuid to 1.30.0`, `style: apply Lynceus Rust formatting`, `ci: run Rust checks on Linux`, `feat(cli): parse arguments via clap`, and `fix(config): reject invalid node settings`.
