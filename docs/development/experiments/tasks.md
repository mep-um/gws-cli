# Tasks experiment notes

These observations and fixture reports came from earlier exploratory work.
They are not results from this checkout and do not establish timeout values,
causes, native access, or live-account behavior.

## Reported timing observations

One proxy-routed environment showed successful Google requests taking 7–9
seconds. The evidence did not separate time spent in the proxy, connection
setup, token refresh, or the API. It does not establish a useful timeout for
other environments.

A separate experimental reader returned `AuthUnavailable` in under 0.1 seconds
before any Google request. A later attempt reported credential-store access
denial. These are distinct observations. Neither explains the slower network
requests, and the reason for the denial remains unknown.

The observed multi-list workflow launched the CLI once per list and refreshed
an access token in each invocation. This needs confirmation with isolated
fixtures and measurements that separate process startup, token work, and API
requests.

## Earlier fixture and snapshot experiments

An earlier Python fixture reported 15 offline tests. It exercised one CLI
subprocess per list, fixture-based list and task pagination, and continuation
recovery after a transient failure. It was fixture-only and did not use saved
credentials, a native credential store, or Google services.

A separate Rust snapshot candidate for upstream `v0.22.5` used one token
refresh and one shared HTTP client per account read. It checked identity and
then read Tasks with the same access token. A historical read-only Keychain
revision reported 39 snapshot tests and five selected credential-compatibility
tests passing offline with a fake provider and synthetic profiles. Those
results apply to that reported revision only. There is no evidence that they
extend to the 30-second, diagnostic, or count-only variants. No native
credential-store access or live-account read was established.

## Questions for future evidence

- Can the reader verify the selected account before any Tasks request, using
  the same access token for verification and the subsequent read?
- How many list-discovery and per-list task pages are needed for a complete
  result, including assigned tasks?
- Which failures leave a known list unread, and which make the list set itself
  unknown?
- Can tests reliably distinguish a valid empty response from malformed,
  partial, and blocked results?
- Does any failed read change saved credentials, keys, or token caches?
- How does a one-process helper compare with one subprocess per list when
  Discovery lookup and token work are included?

The [testing guide](../TESTING.md) describes synthetic coverage. The
[proposals](../proposals/tasks.md) and
[credential-preservation proposal](../proposals/credential-preservation.md)
capture the options considered before the [decisions](../decisions/README.md).
