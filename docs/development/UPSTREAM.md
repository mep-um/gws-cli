# Upstream maintenance

## Repositories and branches

The `origin` remote is the public fork
[`mep-um/gws-cli`](https://github.com/mep-um/gws-cli). The `upstream` remote is
[`googleworkspace/cli`](https://github.com/googleworkspace/cli). The maintained
branch is `fork`, based on upstream `v0.22.5` at
[`705fb0ec`](https://github.com/googleworkspace/cli/tree/705fb0ecac6f4249679958f6325b809b63fdde17).
The fork's `main` branch tracks `googleworkspace/cli`. Fork-specific work
belongs on the maintained branch.

For an upgrade, fetch upstream tags and review changes since the recorded
base. Test the candidate on a separate branch against the same synthetic
profiles as the current fork. Check for fixes that supersede local changes.
Update the recorded base here and in [AGENTS.md](../../AGENTS.md) after
integration.

For an approved upstream contribution, start from the upstream target branch
and cherry-pick only the relevant changes, tests and changeset. Review the
diff for fork-only material before opening a pull request. Follow the upstream
[contribution guide](https://github.com/googleworkspace/cli/blob/main/docs/CONTRIBUTING.md).

## Related upstream work

### Status on 2026-12-19

- [Issue 886](https://github.com/googleworkspace/cli/issues/886), about
  credential deletion in an authentication failure path, and
  [issue 780](https://github.com/googleworkspace/cli/issues/780), about
  reuse of a previous account's cached token after login, were open.
- Upstream merged [pull request 435](https://github.com/googleworkspace/cli/pull/435)
  to recover from stale credentials after upgrades by removing unreadable files.
- [Pull request 937](https://github.com/googleworkspace/cli/pull/937), which
  proposed stopping on a credential error, and
  [pull request 1007](https://github.com/googleworkspace/cli/pull/1007), which
  proposed keeping fallback behavior, were closed without merge.
- The [`auth.rs` file on upstream `main`](https://github.com/googleworkspace/cli/blob/main/crates/google-workspace-cli/src/auth.rs)
  matched the file at the `v0.22.5` baseline.

These statuses are context for future work. Review current upstream history
again before making an implementation decision.

## Fork CI and inherited workflows

Target `fork` explicitly in the fork repository when opening a PR. Check
the [Fork checks](../../.github/workflows/fork-checks.yml) results on the
current commit before merging. See [testing](TESTING.md) for the jobs and
coverage artifact. A topic branch push alone does not run these checks.

The inherited [CI workflow](../../.github/workflows/ci.yml) runs on pushes to
`main` and pull requests targeting `main`. A push to `fork` does not run that
workflow, and the target branch matters for pull-request CI. Its path filters
also leave some jobs out when the relevant source areas did not change.
The [coverage](../../.github/workflows/coverage.yml) and
[policy](../../.github/workflows/policy.yml) workflows also target `main`.

Keep the inherited skill verification and API smoke jobs out of fork CI.
Skill verification uses Discovery data and the smoke job uses CI credentials
for live Drive, Gmail, Calendar and Slides requests.

Before pushing an older topic branch, bring in the workflow guards from
`fork`. The [skill-generation workflow](../../.github/workflows/generate-skills.yml)
on older branches can contact Google and push generated files on a topic
branch push. The guarded job runs only in the upstream repository.
Review the default branch separately for scheduled and manual workflows.

The separate [skills publication workflow](../../.github/workflows/publish-skills.yml)
includes scheduled and manual publication to ClawHub.

The inherited [changeset release workflow](../../.github/workflows/release-changesets.yml)
is tied to `main` and manual dispatch. The
[tag release workflow](../../.github/workflows/release.yml) excludes pull
requests targeting `fork`. A stable semantic-version tag triggers GitHub
release creation and publication to npm and crates.io. Pre-release tags skip
the stable publication jobs.

The inherited package metadata still names the upstream project. The
[npm installer](../../npm/install.js) downloads binaries from upstream
releases. Review workflow permissions, package destinations and release
ownership before creating a fork tag or dispatching release automation.
