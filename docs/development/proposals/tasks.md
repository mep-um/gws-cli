# Read open tasks on demand

**Draft proposal**

The goal is a current view of open tasks for an explicitly selected account and,
when requested, one list. The existing Tasks API commands remain the baseline.
This proposal does not authorize changing their behavior or introducing a
default-account guess.

## Candidate behavior

- Verify the selected account before reading task lists, then use that same
  access token for the Tasks requests.
- Read all pages of task-list discovery and all pages of tasks within each
  readable list. Include assigned tasks in the coverage review.
- Report known unread lists and distinguish them from lists whose status is
  unknown because discovery or validation failed.
- Distinguish a complete empty result from partial results, blocked reads, and
  malformed responses. Do not present incomplete data as a complete answer.
- Preserve credentials, key material, and token caches on failures, as
  described in the [credential-preservation proposal](credential-preservation.md).
- Keep the behavior opt-in so the existing CLI is not changed by accident.

## Orchestration options

The existing [`Helper` trait](../../../crates/google-workspace-cli/src/helpers/mod.rs)
offers a single-process option for multi-step work. One helper could acquire
a token, verify identity, discover task lists and read their task pages
using a shared HTTP client. The normal CLI startup still
resolves the service and loads Discovery before dispatching the helper, so the
helper does not remove that startup work.

A per-list subprocess approach can use the existing dynamic Tasks commands and
keeps each list request in a separate process. Each invocation goes through
startup and Discovery resolution before dispatch. It cannot share an in-memory
token provider or HTTP client with the other invocations, and may repeat token
work. The reported timing does not show how much of the cost comes from
Discovery, process startup, authentication, or the API.

The implementation, output shape, selection interface and retry behavior are
open decisions. The [shared loader decision](../decisions/README.md) applies
before a Tasks read begins. The [experiment notes](../experiments/tasks.md)
record the observations and questions that should inform those choices. The
[testing guide](../TESTING.md) lists synthetic coverage to add before relying
on a result.
