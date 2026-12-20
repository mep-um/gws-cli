# Development

This guide tracks development on the public fork. It describes the inherited
CLI, open Tasks work, proposed behavior, test evidence, and upstream maintenance.

- [Architecture](ARCHITECTURE.md) explains current command and request flow.
- [Open problems](TODO.md) records user-visible concerns.
- [Tasks experiments](experiments/tasks.md) separates reported measurements
  from questions that still need evidence.
- [Tasks proposal](proposals/tasks.md) and
  [credential preservation proposal](proposals/credential-preservation.md)
  describe unapproved behavior.
- [Decisions](decisions/README.md) explains why authentication stops when
  encrypted credentials cannot be loaded.
- [Testing](TESTING.md) distinguishes inherited CI from planned and separately
  authorized evidence.
- [Upstream maintenance](UPSTREAM.md) records branch relationships,
  contribution paths, and inherited workflow limits.

Proposals do not describe shipped behavior. Experimental observations do not
establish causes or acceptance criteria on their own.
