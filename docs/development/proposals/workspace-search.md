# Workspace reads and search

Proposed sequence, with each phase usable independently where possible.

1. Reuse a client across pages, detect cursor cycles and surface truncation.
   Share the Tasks identity check, read-only credentials and batch protocol.
2. Start verified search with Gmail. List IDs before fetching selected
   metadata in batches. Keep bodies behind an explicit message read.
3. Page Calendar agendas across selected calendars and time windows.
4. Keep mutations separate. Preview the target, verify account and current
   event version and require confirmation before applying an edit.
5. Search the Drive index and report incomplete searches and scope.
6. Read selected Docs directly across tabs when indexed results cannot
   answer a content question.
7. Read explicit Sheets ranges together, preserving range attribution.
8. Compose service reports under one verified identity. Distinguish empty,
   blocked, partial and truncated results for every requested scope.

The opt-in [change reader](../ARCHITECTURE.md#incremental-reads) uses
caller-managed checkpoints. Persistent caching and automatic indexing
remain deferred pending evidence of a benefit and a design for account
isolation, invalidation, deletion and recovery.
