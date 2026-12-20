# Testing

Use isolated profiles for workspace tests and CLI checks. The sections below
describe what these checks cover and which claims require separate native
or live verification.

## Fork checks

[Fork checks](../../.github/workflows/fork-checks.yml) runs on pull requests
targeting `fork` and pushes to `fork`. Linux and macOS jobs check formatting,
run strict Clippy, build the workspace and run the tests. The Linux coverage
job runs the tests with instrumentation and uploads `lcov.info` as the
`fork-coverage` artifact. It uses no Codecov token and sets no coverage
threshold.

Workspace checks use stable Rust. Only coverage uses Rust 1.99.0 because
`cargo-llvm-cov` 0.8.4 ran the tests but could not find their binaries
after [Cargo's layout change](https://doc.rust-lang.org/cargo/reference/build-cache.html)
in 1.100. Remove the pin when coverage on stable produces a populated LCOV
report for both crates.

The runner downloads the toolchain and locked dependencies first. The
[CI launcher](../../scripts/fork-ci.sh) then runs Cargo with a disposable
home and offline dependencies. Leave the keyring backend variable unset.
The test build forces file storage when obtaining keys and separately tests
the default backend setting. The launcher allows loopback servers and
restricts external connections with a network namespace on Linux and a
sandbox profile on macOS.

The policy job checks workspace dependencies for generated Google API
crates. Every PR, including documentation changes, needs a new regular
Markdown file in `.changeset/` with the package, release type and summary
from the [contribution guide](../CONTRIBUTING.md).

## Inherited automated checks

The inherited [CI workflow](../../.github/workflows/ci.yml) runs workspace
tests, formatting and lint checks, dependency checks, builds, and skill checks
according to its event and path filters. The actual workflow is authoritative
for which jobs run on a given change. See [upstream maintenance](UPSTREAM.md)
for the branch-trigger limitation.

Existing unit tests cover the command builder, pagination defaults,
authentication and credential storage. Read their setup before extending
them, especially where tests change process environment or paths.

## Isolate local test runs

If Rust is installed under the checkout's ignored `target/rust-tools/`
directory, set `CARGO_HOME` to its `cargo` directory and `RUSTUP_HOME` to
its `rustup` directory using absolute paths. Put `$CARGO_HOME/bin` first on
the test process's `PATH`. Keep these settings local to that process.
Removing the entire `target/` directory also removes this toolchain and cache.

Start the test process with a clean environment. Give it a disposable
`HOME`, a temporary directory for fixtures and an empty
`GOOGLE_WORKSPACE_CLI_CONFIG_DIR` under that home. Use `.config/gws` as
the relative path because [a configuration test](../../crates/google-workspace-cli/src/auth_commands.rs)
checks the final directory name. Clear credential and Application Default
Credentials (ADC) overrides such as `GOOGLE_WORKSPACE_CLI_TOKEN`,
`GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE`, and
`GOOGLE_APPLICATION_CREDENTIALS` so tests do not inherit a user's sign-in. The
test build's [file backend](../../crates/google-workspace-cli/src/credential_store.rs)
can write an encryption key. Some tests change the configuration override
during the run, so isolating the home directory matters too. When invoking
the CLI, check for inherited `.env` files. Even `--dry-run` can authenticate.

With the locked dependencies already cached, run the following from the
repository root inside the isolated environment.

```sh
cargo fmt --all -- --check
cargo build --workspace --locked --offline
cargo test --workspace --locked --offline
cargo clippy --workspace --locked --offline -- -D warnings
```

Restrict outbound connections separately from Cargo's offline mode. Allow
loopback for the [Gmail watch](../../crates/google-workspace-cli/src/helpers/gmail/watch.rs)
and [Events subscription](../../crates/google-workspace-cli/src/helpers/events/subscribe.rs)
tests, which start local HTTP servers. Check the results for both crates
and the documentation tests. Inspect the disposable directories for files
left behind, then remove only the test-owned state.

## Baseline at `v0.22.5`

At fork revision `fe4d468`, the Rust sources, manifests and lockfile matched
upstream `705fb0ec`. On macOS arm64 with Rust 1.100.1, the isolated offline
build and formatting checks passed. The checkout binary reported `gws 0.22.5`.
All 82 library tests and 698 CLI tests passed with no ignored or filtered
tests. Cargo discovered no documentation tests.

Strict Clippy reported one `clippy::collapsible_match` error in
[`process_file`](../../crates/google-workspace-cli/src/helpers/script.rs)
at line 173. The file matched the upstream tag. Cargo separately warned about
duplicate homepage and repository URLs in both manifests and unused CLI
dependencies `hostname` and `sha2`. After the match guard change in
`bb9f020`, formatting, strict Clippy, the build and all 780 tests passed.
The manifest warnings remained.

The [baseline authentication tests](https://github.com/googleworkspace/cli/blob/v0.22.5/crates/google-workspace-cli/src/auth.rs)
include two cases that expect deletion of unreadable encrypted credentials.
One also expects fallback to plaintext. The fork replaces both expectations
under the [shared loader decision](decisions/README.md).

## Encrypted credential loading

At `5935e99`, running `gws tasks tasklists list --dry-run` with a cached
synthetic Discovery document, the file backend, damaged `credentials.enc`,
two token caches and no key returned success. It removed all three files
and created a new key. Use a disposable profile even for a dry run.

At `1ce7454`, the same command returned exit code 2 and a JSON `authError`.
A malformed key, invalid ciphertext with a valid key, a dangling credential
symlink and encrypted invalid JSON also stopped authentication. The file
contents, modes and modification times stayed unchanged.

The dry run succeeded with a valid encrypted sign-in and cached token, with
an explicit token, and with no encrypted entry. Explicit logout removed both
synthetic credential files and both token caches. In a separate run, logout
also removed a dangling credential symlink. With no refresh token or project
ID, `auth status` reported whether it could decrypt the credentials with a
present or missing key. Both status checks left the profile unchanged.

The [loader tests](../../crates/google-workspace-cli/src/auth.rs) use
separate keys for each encrypted fixture. A shared process key can hide
a missing key or make the result depend on which test ran first.
[Credential store tests](../../crates/google-workspace-cli/src/credential_store.rs)
use a mock keyring. On macOS arm64, formatting, strict Clippy, the offline
build and all 786 workspace tests passed. These checks do not establish
native access or verify state after token refresh or a later API failure.

## Synthetic Tasks checks

The [Tasks tests](../../crates/google-workspace-cli/src/helpers/tasks.rs)
inspect requests before transmission and supply synthetic responses. Check
the order of requests and the bearer token on each one. A failed identity
check must leave the recorded Tasks request count at zero. Include assigned
work and pagination at both levels, including a later page failure and a
repeated continuation token. Verify that the configured quota project
reaches each Tasks page and stays out of identity and refresh requests.

Compare a valid empty collection with a malformed page. Put valid entries
on either side of a malformed item and check that both survive in the
incomplete report. Verify that a list failure identifies the unread list
and a discovery failure leaves the set of lists unknown. A valid list ID
must remain visible even when its title is missing. Compare credentials,
keys and both caches before and after refresh, verification and page failures.

Use [multipart fixtures](../../crates/google-workspace-cli/src/helpers/read/batch.rs)
to check reordered, duplicate, missing and malformed response parts.
For HTTP 429, check exactly which lists enter each retry, how long the
client waits and what happens when the retry budget runs out. Include a
rejected token alongside a throttled part. No further request should start
after rejection.

For CLI checks, seed a disposable Discovery cache with a synthetic Tasks
document and block external connections. Check help, account and list
validation, the all-list and single-list dry runs and an existing raw method.
Inspect the JSON, exit code and profile contents together.

At `6f25686`, formatting, strict Clippy, the offline build and all 796
workspace tests passed on macOS. Eleven CLI checks covered the cases above,
unsupported output and sanitization options, unreadable encrypted credentials
and an invalid bearer token. File contents, modes and modification times
were unchanged. The incomplete report and its exit code were checked in
Rust tests with synthetic data. The CLI checks did not exercise a live
or partially successful scan.

### Offline startup and dry runs

Seed a disposable profile with valid cached Tasks Discovery JSON and
confirm that `tasks +open --account reader@example.invalid --dry-run`
succeeds offline. Truncate the cache entry and repeat with
`--request-timeout-secs 1` and a loopback-only HTTPS proxy that accepts
CONNECT and then stalls. Observe an actual CONNECT, a Discovery error
near the requested deadline and an unchanged truncated entry after the
failed fetch. With an empty profile, `workflow +standup-report --dry-run`
must succeed offline both with and without `--account reader@example.invalid`.

## Workspace search and Calendar changes

Use the isolated workspace suite above. The search fixtures exercise
message order, nested Docs tabs, shortcut keys and Sheets cell addresses.
Calendar fixtures check the requests sent as well as the final report.
An unchanged event needs no write. A failed precondition or a lost response
must never cause a second write. Checkpoint tests must show that partial
reads leave the caller without a replacement checkpoint.

Run the README workflow previews with an empty profile and external
networking blocked. Check invalid inputs the same way. Exercise both debug
and release binaries. A missing search option used to distinguish
`+freebusy` from `+search` behaved differently in optimized builds. Confirm
the availability preview names `freeBusy.query` in both builds.

For raw pagination,
use a loopback server that repeats a cursor. Parse each stdout line as a
page and check for a nonzero exit and a diagnostic on stderr.

For an approved live search, follow the native checks below first. Record
the build, selected services, result limits and content scope. Enable
`GOOGLE_WORKSPACE_CLI_LOG=gws::read::timing=debug` and separate credential
time from service time. A stage can finish without sending a request
after an earlier failure. Check service status and successful content
reads before interpreting timings. Keep queries, IDs, account details,
checkpoints and real results out of test records.

## Native and live evidence

With separate approval for native access, have the intended executable read
a disposable credential-store item before using a saved account. Repeat with
the rebuilt executable when testing an upgrade. Record the build, outcome
and cleanup without recording the item's contents.

### Checking macOS Keychain access

Keep the temporary `HOME` for automated tests. For an approved native check,
keep the user's normal `HOME` and isolate `GOOGLE_WORKSPACE_CLI_CONFIG_DIR`
instead. Use a clean working directory without an inherited `.env` file.
Set `GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND=keyring` in the child process
and check that `auth status` reports that backend.

1. Prepare a synthetic encrypted profile with a recognizable test client ID,
   no refresh token and no file key. Give the child process a unique `USER`
   value so the [key lookup](../../crates/google-workspace-cli/src/credential_store.rs)
   targets a disposable account under the `gws-cli` service.
2. Verify in Keychain that the disposable item is absent. With external
   connections blocked, run the checkout binary's `auth status` and confirm
   that `encryption_valid` is false. Create a new item without overwriting an
   existing one. Grant access to the intended executable. Confirm that the same command
   now reports valid encryption and the expected synthetic client ID.
3. Remove only the disposable item. Verify its absence and repeat the negative
   check. Remove the temporary profile even if the positive check failed.

On macOS at `0993896`, the same executable and disposable item failed the
decryption check with a temporary `HOME` and passed with the normal `HOME`.
The file backend decrypted the same fixture. Removing the item restored the
negative result. This comparison does not establish the cause of earlier
credential-store failures or predict access after an upgrade.

### Checking access across a signed upgrade

With approval for signing and native access, use copies of both builds.
Check that each satisfies the other's designated code requirement. Record
whether their code hashes differ. Agree in advance which disposable item
and executable the operator may approve and when to stop.

During step 2 of the [Keychain check](#checking-macos-keychain-access),
repeat the successful read in a fresh process. Replace the executable at
the same path with the candidate, leaving the item and profile unchanged.
Check the candidate's first read and a repeat in a fresh process. Record
prompts separately from decryption results. A successful read after manual
approval cannot establish unattended access. Finish with step 3 even if
the upgrade fails.

### Checking a live Tasks read

Live Google requests require their own approval. Use the normal macOS user
and the expected email supplied by the user. Start with a clean child
environment and no inherited `.env` file. Leave `GOOGLE_WORKSPACE_CLI_TOKEN`,
`GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE` and `GOOGLE_APPLICATION_CREDENTIALS`
unset. Verify that the isolated configuration points to the selected
profile's `credentials.enc` and client configuration. Isolate the Discovery cache,
block writes to the saved profile and check its file metadata before and
after the read. Keep account identifiers and real responses out of test
records.

The same checkout binary at `0993896` verified the selected account and
returned `complete` with exit code 0. Every discovered list reported
`complete`. The saved profile's file metadata was unchanged, no local
token caches were created and the temporary profile was removed. This
exercise covered a successful read. Synthetic tests cover partial results
and failures.

### Timing Tasks reads

Set `GOOGLE_WORKSPACE_CLI_LOG=gws::tasks::timing=debug` for the child
process. Record elapsed milliseconds for CLI Discovery, credential loading,
token refresh, identity verification, list discovery and task retrieval.
Only executed stages emit a timing. Keep the first invocation separate from
repeat runs. Record any interactive prompt and the time spent waiting for
it separately when known. Credential loading includes any wait for the
native store. A slow credential stage alone cannot identify the cause.

Measure whole-process elapsed time as well. A dry run with a fresh isolated
cache can measure Discovery before using the saved account. Confirm that the
cache stays unchanged between subsequent reads and that timing output stays
on stderr. Keep only the stage names and durations from the diagnostic stream.

For an approved live comparison, time the checkout binary from process
start through exit. If measuring a first read with an empty Discovery
cache, use a separate isolated profile directory for that sample.
With a populated cache, compare a full read
with sequential `--list` invocations for the same lists. Repeat the full
read and compare the list IDs and open task IDs grouped by list in memory.
Report individual wall-clock samples for complete reads with matching
results. Network load and retries can affect the timings even when the
results match.

The full read discovers lists and verifies identity once. Separate reads
start with known list IDs and verify identity for each process. This
comparison measures the cost of those two ways of invoking the same
binary. It cannot isolate the cost of token refresh or establish how
an older binary would perform.

### Skill generation

Generating skills can contact Google. The fork skips the automatic job
on guarded branches. Check [workflow triggers](UPSTREAM.md) before pushing
an older branch or running the generator.
