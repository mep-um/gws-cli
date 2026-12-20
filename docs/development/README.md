# Development

This guide tracks development on the public fork. It describes the inherited
CLI, open Tasks work, proposed behavior, test evidence, and upstream maintenance.

- [Architecture](ARCHITECTURE.md) explains current command and request flow.
- [Open problems](TODO.md) records user-visible concerns.
- [Tasks experiments](experiments/tasks.md) separates reported measurements
  from questions that still need evidence.
- [Decisions](decisions/README.md) explains the shared authentication
  policy and the account and storage guarantees for `tasks +open`.
- [Workspace search](proposals/workspace-search.md) outlines phased service support.
- The [Tasks proposal](proposals/tasks.md) and
  [credential preservation proposal](proposals/credential-preservation.md)
  preserve the alternatives considered during design.
- [Testing](TESTING.md) covers fork CI, isolated local checks and the
  separate approvals needed for native and live tests.
- [Upstream maintenance](UPSTREAM.md) records branch relationships,
  contribution paths, and inherited workflow limits.

Proposals do not describe shipped behavior. Experimental observations do not
establish causes or acceptance criteria on their own.
