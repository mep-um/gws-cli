# Open problems with Google Tasks

People asking what open work they have may not get a complete answer tied to
the intended account. The current CLI exposes Tasks API methods, while a
consolidated read across lists and pages remains an open problem.

## Request latency is not yet explained

Some proxy-routed Google requests have been reported as slow. Available
observations do not isolate proxy, connection, token, or API time, and do not
identify a cause.

## Reading multiple lists repeats startup work

The observed workflow starts the CLI once for each list. In that run, each
invocation refreshed an access token. Authentication work therefore repeated
across lists even when requests succeeded.

## A saved sign-in may not be available to a reader

An experimental reader stopped before listing tasks and initially returned an
unspecific authentication error. A later attempt reported denial from the
credential store. The reason remains unknown. These observations are recorded
separately in the [experiment notes](experiments/tasks.md).

## Results can belong to the wrong account

A successful read from a different signed-in account can still look valid and
mislead the person who asked. This risk is tracked in
[upstream issue 780](https://github.com/googleworkspace/cli/issues/780).

## A read failure can affect saved credentials

[Upstream issue 886](https://github.com/googleworkspace/cli/issues/886) reports
credential deletion in an authentication failure path. If a read failure
removes a saved sign-in, the person may need to authenticate again and other
workflows using that sign-in may stop.

## Assigned work can be omitted

The [`gws-tasks` skill](../../skills/gws-tasks/SKILL.md) notes that tasks
assigned from Docs and Chat Spaces are omitted by default. A person checking
for all open work may therefore miss assigned items.

## Incomplete or malformed results can look empty

Task lists and tasks can each have multiple pages. A later page failure or an
unreadable list can leave a plausible but incomplete result. A malformed
response can also look like a legitimate empty response. People cannot tell
whether a zero count means no tasks, a partial result, a blocked read, or lists
that could not be checked.

## Upgrades may affect native credential access

An upgraded executable may be treated differently by a native credential
store. It remains unknown whether a future reader will retain access after an
upgrade or require another prompt.
