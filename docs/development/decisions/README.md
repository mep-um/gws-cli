# Decisions

## Stop authentication when saved encrypted credentials cannot be loaded

**Accepted for the shared authentication loader.** At the
[`v0.22.5` baseline](../TESTING.md), a temporary failure to obtain a key
could erase a saved sign-in and both token caches. Falling back to another
credential source could then select a different account. See
[upstream issue 886](https://github.com/googleworkspace/cli/issues/886).

Keep explicit token and credential-file overrides first. When the loader
reaches `credentials.enc`, continue to default plaintext credentials or
Application Default Credentials only if the encrypted entry is absent.
If inspection or loading fails, return an authentication error. Leave the
credentials, keys and token caches unchanged. Explicit logout still removes
credentials and caches.

This follows the approach in [upstream PR 937](https://github.com/googleworkspace/cli/pull/937).
[PR 1007](https://github.com/googleworkspace/cli/pull/1007) retained fallback,
which helps callers recover from a stale key but can hide an account switch.
Callers who relied on automatic fallback now need to restore access or select
another credential source explicitly.

This decision covers loading the saved sign-in. Other commands can still
update their caches after a successful load.

## Verify one account for the entire Tasks read

Use a single opt-in helper for the multi-step read. The required
`--account` value specifies the expected email address. It does not
select a different credential store or switch the active account.
Compare the address with the verified email from
[Google UserInfo](https://developers.google.com/identity/openid-connect/openid-connect#obtainuserinfo).
Do not try aliases or guess a default. A missing or mismatched identity
blocks the first Tasks request.

Use one bearer token throughout the read. Keep refreshed tokens in memory
and skip key-file maintenance and token-cache access. An expired token
cannot silently change the identity midway through pagination. Avoid
restoring snapshots, which could undo a concurrent logout. This tradeoff
can require a refresh on each invocation, while sharing it across lists.
See [issue 572](https://github.com/googleworkspace/cli/issues/572) and
[issue 780](https://github.com/googleworkspace/cli/issues/780) for prior
reports of cached tokens selecting the wrong account.

## Report incomplete Tasks reads

Treat list discovery and each list's pages as separate operations. An
incomplete discovery leaves the full set of lists unknown. A failed task
page leaves a known list incomplete. Keep valid entries when another item
on the page is malformed, and follow any valid continuation token. Report
the error even if later pages succeed. Only a complete scan of the requested
scope can establish that there are no open tasks. The helper requests
assigned tasks explicitly because
[tasks.list](https://developers.google.com/workspace/tasks/reference/rest/v1/tasks/list)
omits them by default.

## Batch initial task pages across lists

The [comparison](../experiments/tasks.md#comparing-reads-across-lists)
favored HTTP batching over sequential and concurrent reads for the
tested workload. Group the independent first-page requests after
identity verification and list discovery. Keep a direct GET for a
single list and for each continuation, which depends on a cursor from
the previous page.

Treat a batch as a collection of independent results. An HTTP success
for the outer request says nothing about individual lists. Match each
response to its list by Content-ID. Retry rate-limited parts without
replaying successful siblings. Preserve usable data and mark any missing
or ambiguous result incomplete. A rejected token stops new requests.
