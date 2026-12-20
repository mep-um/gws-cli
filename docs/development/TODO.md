# Open problems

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

## Keychain prompts can interrupt reads after an upgrade

During a [signed upgrade check](experiments/tasks.md#keychain-access-across-a-signed-upgrade)
on macOS, Keychain prompted twice. An unattended read after an upgrade
may block even when the previous build could read the same item.

## Search results can miss content

A Drive index search can miss text in a document or spreadsheet. A file
name or metadata match can also appear when the requested text is absent
from the body. A search limited to indexed candidates cannot establish
that no other accessible file contains the text.

## Permission changes can hide updates

A change feed can cover different files after a user switches OAuth
clients or grants different permissions to the same account. The account
identity alone cannot establish that the visible set stayed the same.
