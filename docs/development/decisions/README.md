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

This decision covers loading the saved sign-in. Preservation after successful
loading and account verification for a Tasks read remain
[open design questions](../proposals/credential-preservation.md).
