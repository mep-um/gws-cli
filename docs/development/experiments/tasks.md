# Tasks experiment notes

## Comparing reads across lists

An optimized prototype based on `2e14ae2` compared three ways to fetch
open tasks after verifying one identity and discovering its lists.

| Strategy | First page of each list |
| --- | --- |
| Sequential | Finish one list before starting the next. |
| Concurrent | Read up to four lists at once. |
| Batch | Send groups of up to 50 GET requests in a multipart POST. |

The comparison used one executable and one isolated Discovery cache.
After a separate batch preflight, three rounds rotated the starting
strategy so each ran first once. Each timed read completed with the
same list IDs and the same open task IDs within each list. Batching
finished fastest in all three rounds. This small sample describes one
workload. It cannot predict latency for other accounts or networks.

An initial parser rejected a leading blank line before the first MIME
boundary. A request with synthetic list IDs and no credentials reproduced
the framing. The corrected parser accepts the optional leading CRLF.
The failed read was excluded from timing comparisons.

The successful batch preflight spent most of its time outside task
retrieval. Its timing did not separate credential access, token refresh,
identity verification and list discovery. See the
[timing procedure](../TESTING.md#timing-tasks-reads) for how to measure
these stages independently.

## Timing the default batch reader

At `611d3e6`, the optimized build passed a disposable Keychain check before
two approved reads on macOS. A dry run populated an isolated Discovery cache. Both
reads completed with matching list IDs and matching open task IDs within
each list. The saved profile's file metadata stayed unchanged.

In both reads, credential loading accounted for more than 90% of elapsed
time. Interactive Keychain prompts were observed during verification.
The credential timer includes file reads, native key access, decryption
and parsing. It cannot count prompts or attribute time to individual
dialogs. This result locates the delay for these reads only. Earlier
proxy-related observations remain unexplained.

## Keychain access across a signed upgrade

In an [offline upgrade check](../TESTING.md#checking-access-across-a-signed-upgrade)
on macOS, locally signed copies of `2e14ae2` and `28c937f` satisfied each
other's designated code requirement. Their code hashes differed. The
candidate replaced the earlier executable at the same path.

Both builds decrypted the same synthetic profile on the first read and
on relaunch. The operator saw two prompts during the sequence. Each build's
first read took longer than its repeat, consistent with one prompt per
build. The timing cannot identify which read triggered each prompt.
The check did not establish unattended access across upgrades. Decryption
failed as expected before creating the disposable item and after removal.

## Earlier exploratory work

The following observations and fixture reports predate this checkout.
They do not establish timeout values, causes, native access or live-account
behavior for this build.

### Reported timing observations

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

### Earlier fixture and snapshot experiments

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
