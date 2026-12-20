# Testing

This guide separates checks already inherited from upstream from evidence that
future Tasks work still needs. No new Tasks test results are claimed here.

## Inherited automated checks

The inherited [CI workflow](../../.github/workflows/ci.yml) runs workspace
tests, formatting and lint checks, dependency checks, builds, and skill checks
according to its event and path filters. The actual workflow is authoritative
for which jobs run on a given change. See [upstream maintenance](UPSTREAM.md)
for the branch-trigger limitation.

The inherited workspace checks include `cargo test --workspace --verbose`,
`cargo fmt --all -- --check`, and `cargo clippy --workspace -- -D warnings`.
These describe CI behavior and do not claim that a local run occurred.

Existing unit tests cover the command builder, pagination defaults,
authentication and credential storage. Read their setup before extending
them, especially where tests change process environment or paths.

## Isolate local test runs

Set `HOME` and `GOOGLE_WORKSPACE_CLI_CONFIG_DIR` to disposable directories
in the test process. Clear credential and Application Default Credentials (ADC)
overrides such as `GOOGLE_WORKSPACE_CLI_TOKEN`,
`GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE`, and
`GOOGLE_APPLICATION_CREDENTIALS` so tests do not inherit a user's sign-in. The
test build's [file backend](../../crates/google-workspace-cli/src/credential_store.rs)
can write an encryption key. Some tests change the configuration override
during the run, so isolating the home directory matters too. When invoking
the CLI, check for inherited `.env` files. Even `--dry-run` can authenticate.

## Synthetic Tasks coverage to add

Use synthetic profiles, fake credentials and mocked identity and Tasks
responses. Verify that a missing or mismatched identity stops the read
before the first Tasks request.

Exercise pagination during list discovery and within each list. Include a
remaining token at the page cap, a later page failure, an unreadable list,
an assigned task, a malformed response and a valid empty collection. Check
that only a complete scan can report no open work.

Credential tests should observe credential files, encryption keys, and token
caches before and after authentication and API failures. A successful tool
exit alone does not show that the account was verified, all pages were read,
or stored state was preserved.

## Native and live evidence

With separate approval for native access, have the intended executable read
a disposable credential-store item before using a saved account. Repeat with
the rebuilt executable when testing an upgrade. Record the build, outcome
and cleanup without recording the item's contents.

Live Google requests require their own approval. Use an isolated test profile
and report whether account verification and the read succeeded. Keep account
identifiers and real responses out of test records.

The inherited non-main skill-generation workflow can make requests to Google
while generating skills. Review its behavior before triggering it.
