# Preserve state after credential loading

**Historical proposal.** The [Tasks decision](../decisions/README.md)
records the chosen approach.

The [shared loader decision](../decisions/README.md) covers failures while
loading encrypted credentials. Once credentials load successfully, token
refresh can update the cache before identity verification or a Tasks request
fails. This raised the question of how to preserve state across the read.

## Account verification

Verify the intended account before sending a Tasks request. Use the same
access token for verification and retrieval. Decide how to verify identity
and what to do if the token expires during pagination.

## State after failures

A blocked or incomplete read should leave saved credentials, key material and
token caches unchanged. The design needs to handle refresh without overwriting
changes made by a concurrent login, logout or another command.

## Evidence needed

Compare synthetic credentials, keys and token caches before and after each
failure. Include token refresh, a mismatched identity, failures at both
pagination levels and malformed responses. Check that an intervening explicit
logout stays effective. See the [testing guide](../TESTING.md) and the
[Tasks proposal](tasks.md).
