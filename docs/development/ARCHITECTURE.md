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

The CLI caches Discovery documents for 24 hours. Invalid cached JSON is
a miss. Parsing precedes publication, and each writer uses a unique
temporary file in the destination directory before atomic replacement.
The Tasks helper can set a per-request deadline before Discovery using
the same static argument definition as the final command. The deadline
also covers refresh, UserInfo and Tasks response bodies.

In
[`auth.rs`](../../crates/google-workspace-cli/src/auth.rs),
authorized-user credentials use `reqwest` to refresh when a proxy is
configured. Without a proxy, the OAuth library's encrypted token storage can
cache the token. Starting a process for each list can repeat token work on the
proxy-enabled path. The reported request latency does not show how much time
belongs to the proxy, token refresh, or the Google API.

The [`+standup-report` helper](../../crates/google-workspace-cli/src/helpers/workflows.rs)
uses the Tasks scan before Calendar. Ordinary authentication keeps the
default-list scope. With `--account`, the helper verifies one user token
for all lists and reuses it for Calendar without the shared timezone cache.
Only verified Tasks reads use the configured quota project. Both paths
project tasks to title and due date. Incomplete scans exit
without a count or raw task records.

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

For a non-interactive verified read, macOS Keychain interaction is disabled
only during synchronous key lookup. The guard restores interaction on
drop if it was enabled on entry. On Linux, unattended reads bypass the
mock provider and use only an existing file key. Other native backends
fail closed before lookup. Tests use the file backend, so native behavior needs separate
verification with an authorized disposable item.

## Verified Workspace reads

[Shared reads](../../crates/google-workspace-cli/src/helpers/read.rs)
use a redirect-free client, one read-only token and verified UserInfo email.
The quota project applies only to service requests. The shared multipart
reader correlates parts by Content-ID and stops on uncertain responses.
[Search](../../crates/google-workspace-cli/src/helpers/search.rs) pages Gmail
message IDs before requesting metadata. Triage uses the same query and batch
logic with its ordinary Gmail token. Workflow commands and valid triage
previews can start without fetching Discovery.

## Incremental reads

[`workflow +changes`](../../crates/google-workspace-cli/src/helpers/changes.rs)
uses the verified read session. The caller owns the cursor. A SHA-256
fingerprint binds the serialized scope version, service, normalized email
and optional calendar ID to the checkpoint for accidental mismatch detection.
It provides no authentication. Change the version when request semantics
change. No background refresh or local index runs.

Gmail keeps the original history ID and Calendar keeps the original sync
token across all pages. Drive advances the request page token instead.
Only a complete traversal publishes the final cursor. An unsupported
Drive change, invalid response or repeated page token fails the scan.
Gmail history HTTP 404 and Calendar sync HTTP 410 require resynchronization.

## Calendar workflows

[Calendar reads](../../crates/google-workspace-cli/src/helpers/calendar/reads.rs)
use the shared verified session for Calendar settings, calendar discovery,
event pages and availability. Explicit IDs skip discovery. Local date
boundaries use timezone rules at each midnight. The legacy agenda shares the
event reader and keeps its ordinary authentication and success format.

[Calendar changes](../../crates/google-workspace-cli/src/helpers/calendar/apply.rs)
use one calendar per invocation. Independent preflight GETs share the read
batcher. The write path reuses multipart correlation with a separate status
parser and a single send per envelope. Conditional updates use the fetched
ETag. Ambiguous results trigger read-back, and a missing resource alone
cannot confirm deletion. A malformed envelope or unresolved outcome stops
later write batches. No rollback is implied.

## Reading open tasks

The [Tasks helper](../../crates/google-workspace-cli/src/helpers/tasks.rs)
runs alongside the Discovery commands. Normal service startup can still
fetch or cache the Discovery document. The helper's dry run stops before
credential loading, identity verification and task retrieval.

The helper verifies the expected account before accessing Tasks. It follows
continuation tokens for [list discovery](https://developers.google.com/workspace/tasks/reference/rest/v1/tasklists/list)
and independently for each list's tasks. A single list uses direct GETs.
For multiple lists the [batch reader](../../crates/google-workspace-cli/src/helpers/read/batch.rs)
groups up to 50 first-page GETs in a multipart POST to the Tasks API.
Continuation pages use direct GETs. The same verified token and quota
project apply throughout task retrieval.

The reader checks the outer HTTP result and each response part separately.
It matches Content-IDs to the original list order and retries throttled
parts using the [shared retry policy](../../crates/google-workspace/src/client.rs).
The batch reader owns the retry counter. Each transport call sends once,
so a mix of envelope and part failures cannot multiply retry budgets.
A read scoped to one list does not establish anything about other lists. See the
[decisions](decisions/README.md) for the limits of a complete result and
the differences between this read and ordinary token storage.

## File search

[File search](../../crates/google-workspace-cli/src/helpers/search/files.rs)
builds one plan for each selected file service before authentication.
Separate Drive queries keep the Docs and Sheets MIME filters and page limits
independent. The reader follows continuation tokens in order, keeps the
first occurrence of each file ID and records incomplete index responses.
Shortcut enrichment reuses target metadata in the result set and batches
remaining IDs that need no resource key. A keyed target gets a direct GET
with a validated, sensitive resource-key header. The result includes only
selected metadata fields and omits resource keys and links.

Explicit IDs bypass the index for that service. [Docs](../../crates/google-workspace-cli/src/helpers/search/files/docs.rs)
reads the document once with tab content enabled, then joins text runs
within each body paragraph. [Sheets](../../crates/google-workspace-cli/src/helpers/search/files/sheets.rs)
sends all distinct ranges together for each spreadsheet and checks the
returned range coordinates before attributing hits. Repeated IDs and
overlapping cell matches are deduplicated within the invocation. No file
or content cache persists.

Service, index and content timings use the existing `gws::read::timing`
target with static stage names. A rejected token stops further requests.
Each service retains its own errors and truncation flag. The combined
report exits nonzero whenever any selected service is incomplete.
