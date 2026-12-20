# Preserve credentials during read failures

**Draft proposal**

The common authentication loader can remove undecryptable credentials and
token caches before trying another source. [Upstream issue 886](https://github.com/googleworkspace/cli/issues/886)
tracks this independently of any Tasks reader. Since Tasks work uses the common
loader before making API requests, the failure can affect a Tasks read before
the Tasks service is contacted. The broader loader issue and any new reader
should be considered separately.

## Fallback choices

The current CLI has ordered credential sources. Its keyring backend falls back
to a file on Linux. macOS and Windows use their native credential stores without
that file fallback.

One option is to stop on a credential error and preserve the failing source and
token caches. Another is to preserve fallback behavior and continue to a lower
priority source while leaving existing credentials and caches untouched. The
first favors a clear failure over compatibility. The second retains more
current behavior and can select another account. Upstream
[pull request 937](https://github.com/googleworkspace/cli/pull/937) proposed
stopping on credential errors, while
[pull request 1007](https://github.com/googleworkspace/cli/pull/1007) proposed
keeping fallback behavior. Neither was merged. No option is selected here.

## Account verification

Verify the intended account before sending a Tasks request. The verification
and Tasks calls should use the same access token so that account identity cannot
change between the check and the read. The identity endpoint and presentation
remain undecided.

## State after failures

For failed or incomplete reads, the proposal is to preserve saved credentials,
key material, and token caches. The implementation would need to account for
mutations during token refresh as well as cleanup in credential loading. A
failed authentication, identity check, list request, task page, or response
parse would leave that state unchanged.

This does not change the meaning of an explicit `gws auth logout`. Logout is
an intentional credential-removal operation and remains distinct from cleanup
triggered by a failed read.

## Evidence needed

Synthetic tests should snapshot credential, key, and token-cache state before
each failure case and compare it afterward. Use fake identity and Tasks
responses, including wrong-account results and failures at both pagination
levels. The current tests
`test_load_credentials_corrupt_encrypted_file_is_removed` and
`test_load_credentials_corrupt_encrypted_falls_through_to_plaintext` expect
deletion and fallback. They conflict with preserving state in the common
loader. That conflict must be resolved explicitly. A Tasks-only change should
keep existing CLI behavior unchanged.

Native credential-store access and live account evidence are separate. See the
[testing guide](../TESTING.md) and the broader [Tasks proposal](tasks.md).
