# Open problems with Google Tasks

## Request latency is not yet explained

Some proxy-routed Google requests have been reported as slow. Available
observations do not isolate proxy, connection, token, or API time, and do not
identify a cause.

## Repeated Keychain prompts can delay reads

On macOS, repeated reads with the same executable can prompt for
Keychain access. In two observed runs, loading the saved sign-in took
longer than all Google requests combined. An interactive prompt can
also leave an unattended read waiting for a response.

## A saved sign-in may not be available to a reader

An experimental reader stopped before listing tasks and initially returned an
unspecific authentication error. A later attempt reported denial from the
credential store. The reason remains unknown. These observations are recorded
separately in the [experiment notes](experiments/tasks.md).

## Cached tokens can belong to the wrong account

A successful read from a different signed-in account can still look valid and
mislead the person who asked. This risk is tracked in
[upstream issue 780](https://github.com/googleworkspace/cli/issues/780).

## Independent API calls can change cached tokens

Token refresh can update a shared cache before a later Tasks request fails.
Other commands using that profile can see changed state even when the person
received no usable result.

## Standup summaries can omit work or report a misleading zero

The existing `workflow +standup-report` reads one page of the default list.
Work on other lists or later pages and assigned tasks can be missing. The
summary can also show zero when the request fails or the response is malformed.

## Keychain prompts can interrupt reads after an upgrade

During a [signed upgrade check](experiments/tasks.md#keychain-access-across-a-signed-upgrade)
on macOS, Keychain prompted twice. An unattended read after an upgrade
may block even when the previous build could read the same item.
