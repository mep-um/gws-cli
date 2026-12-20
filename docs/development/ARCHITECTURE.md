# Architecture

## Current CLI

The CLI builds most API commands from Google's Discovery documents at runtime.
The service registry maps `tasks` to the Tasks API in
[`services.rs`](../../crates/google-workspace/src/services.rs). Discovery
documents are fetched and parsed in
[`discovery.rs`](../../crates/google-workspace/src/discovery.rs), then
[`commands.rs`](../../crates/google-workspace-cli/src/commands.rs) builds the
command tree. [`main.rs`](../../crates/google-workspace-cli/src/main.rs)
resolves the method and delegates request execution to
[`executor.rs`](../../crates/google-workspace-cli/src/executor.rs).

The existing `--page-all` option follows continuation tokens for one API method
call and emits one JSON record per page. Its default page cap is ten, so a
response with a continuation token after page ten is not a complete read. It
does not coordinate task-list discovery with a separate paginated task request
for each list. The `tasks +open` helper handles that orchestration.
The existing helpers are documented in
[`src/helpers/README.md`](../../crates/google-workspace-cli/src/helpers/README.md).

The CLI caches Discovery documents for 24 hours. In
[`auth.rs`](../../crates/google-workspace-cli/src/auth.rs),
authorized-user credentials use `reqwest` to refresh when a proxy is
configured. Without a proxy, the OAuth library's encrypted token storage can
cache the token. Starting a process for each list can repeat token work on the
proxy-enabled path. The reported request latency does not show how much time
belongs to the proxy, token refresh, or the Google API.

The [`+standup-report` helper](../../crates/google-workspace-cli/src/helpers/workflows.rs)
makes one request for the `@default` task list. It can emit a warning and
report a zero count when that request or its output is unavailable. That count
does not show that other lists or assigned work were checked.

## Authentication and stored state

[`auth.rs`](../../crates/google-workspace-cli/src/auth.rs) chooses a token and
credential source. [`credential_store.rs`](../../crates/google-workspace-cli/src/credential_store.rs)
resolves encryption keys and reads or writes encrypted credentials. Explicit
token and credential-file overrides take priority. If the encrypted entry is
absent, the loader can try default plaintext credentials and Application
Default Credentials. An error inspecting or loading an existing entry
[stops authentication](decisions/README.md) and preserves stored state.

Reading encrypted credentials requires an existing key. The default backend
uses the native store on macOS and Windows. Linux also allows an existing
file key when the keyring cannot supply one. Reading that fallback leaves
an empty keyring untouched. The explicit file backend uses only the file.

The loader reuses the key for [token storage](../../crates/google-workspace-cli/src/token_storage.rs)
in the same process. After parsing credentials with a fresh keyring key, it
removes the legacy key file on macOS and Windows or updates the backup on
Linux. Status, export and setup previews skip that maintenance and leave the
key cache for a later login untouched. Token caches use scopes as their
lookup key within a profile.

## Reading open tasks

The [Tasks helper](../../crates/google-workspace-cli/src/helpers/tasks.rs)
runs alongside the Discovery commands. Normal service startup can still
fetch or cache the Discovery document. The helper's dry run stops before
credential loading, identity verification and task retrieval.

The helper verifies the expected account before accessing Tasks. It follows
continuation tokens for [list discovery](https://developers.google.com/workspace/tasks/reference/rest/v1/tasklists/list)
and independently for each list's tasks. A single list uses direct GETs.
For multiple lists the [batch reader](../../crates/google-workspace-cli/src/helpers/tasks/batch.rs)
groups up to 50 first-page GETs in a multipart POST to the Tasks API.
Continuation pages use direct GETs. The same verified token and quota
project apply throughout task retrieval.

The reader checks the outer HTTP result and each response part separately.
It matches Content-IDs to the original list order and retries throttled
parts using the [shared retry policy](../../crates/google-workspace/src/client.rs).
A read scoped to one list does not establish anything about other lists. See the
[decisions](decisions/README.md) for the limits of a complete result and
the differences between this read and ordinary token storage.
