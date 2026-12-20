<h1 align="center">gws</h1>

**One CLI for all of Google Workspace — built for humans and AI agents.**<br>
Drive, Gmail, Calendar, and every Workspace API. Zero boilerplate. Structured JSON output. 40+ agent skills included.

> [!NOTE]
> This is **not** an officially supported Google product.

<p>
  <a href="https://www.npmjs.com/package/@googleworkspace/cli"><img src="https://img.shields.io/npm/v/@googleworkspace/cli" alt="npm version"></a>
  <a href="https://github.com/googleworkspace/cli/blob/main/LICENSE"><img src="https://img.shields.io/github/license/googleworkspace/cli" alt="license"></a>
  <a href="https://github.com/googleworkspace/cli/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/googleworkspace/cli/ci.yml?branch=main&label=CI" alt="CI status"></a>
  <a href="https://www.npmjs.com/package/@googleworkspace/cli"><img src="https://img.shields.io/npm/unpacked-size/@googleworkspace/cli" alt="install size"></a>
</p>
<br>

⬇️ **[Download the latest release for your OS](https://github.com/googleworkspace/cli/releases)**

`gws` doesn't ship a static list of commands. It reads Google's own [Discovery Service](https://developers.google.com/discovery) at runtime and builds its entire command surface dynamically. When Google Workspace adds an API endpoint or method, `gws` picks it up automatically.

> [!IMPORTANT]
> This project is under active development. Expect breaking changes as we march toward v1.0.

## Contents

- [Prerequisites](#prerequisites)
- [Installation](#installation)
- [Quick Start](#quick-start)
- [Why gws?](#why-gws)
- [Authentication](#authentication)
- [AI Agent Skills](#ai-agent-skills)
- [Advanced Usage](#advanced-usage)
- [Environment Variables](#environment-variables)
- [Exit Codes](#exit-codes)
- [Architecture](#architecture)
- [Troubleshooting](#troubleshooting)
- [Development](#development)

## Prerequisites

- **Node.js 18+** — for `npm install` (or download a pre-built binary from [GitHub Releases](https://github.com/googleworkspace/cli/releases))
- **A Google Cloud project** — required for OAuth credentials. You can create one via the [Google Cloud Console](https://console.cloud.google.com/) or with the [`gcloud` CLI](https://cloud.google.com/sdk/docs/install) or with the `gws auth setup` command.
- **A Google account** with access to Google Workspace

## Installation

The recommended way to install `gws` is to download the pre-built binary for your OS and architecture from the **[GitHub Releases](https://github.com/googleworkspace/cli/releases)** page. Extract the archive and place the `gws` binary in your `$PATH`.

For convenience, you can also use `npm` to automate downloading the appropriate binary from GitHub Releases:

```bash
npm install -g @googleworkspace/cli
```

Or build from source:

```bash
cargo install --git https://github.com/googleworkspace/cli --locked
```

A Nix flake is also available at `github:googleworkspace/cli`

```bash
nix run github:googleworkspace/cli
```

On macOS and Linux, you can also install via [Homebrew](https://brew.sh/):

```bash
brew install googleworkspace-cli
```

## Quick Start

```bash
gws auth setup     # walks you through Google Cloud project config
gws auth login     # subsequent OAuth login
gws drive files list --params '{"pageSize": 5}'
```

## Why gws?

**For humans** — stop writing `curl` calls against REST docs. `gws` gives you `--help` on every resource, `--dry-run` to preview requests, and auto‑pagination.

**For AI agents** — every response is structured JSON. Pair it with the included agent skills and your LLM can manage Workspace without custom tooling.

```bash
# List the 10 most recent files
gws drive files list --params '{"pageSize": 10}'

# Create a spreadsheet
gws sheets spreadsheets create --json '{"properties": {"title": "Q1 Budget"}}'

# Send a Chat message
gws chat spaces messages create \
  --params '{"parent": "spaces/xyz"}' \
  --json '{"text": "Deploy complete."}' \
  --dry-run

# Introspect any method's request/response schema
gws schema drive.files.list

# Stream paginated results as NDJSON
gws drive files list --params '{"pageSize": 100}' --page-all | jq -r '.files[].name'
```

## Authentication

The CLI supports multiple auth workflows so it works on your laptop, in CI, and on a server.

### Named profiles in this fork

Put `--profile NAME` or `--profile=NAME` first. A normal build keeps the
authentication behavior below when you omit the flag. Build with
`cargo build --release --features require-profile` to require a profile
even when no profiles exist. Only top-level help and version work without one
in that build.

Create a private directory at `~/.config/gws-fork/NAME` for each account.
Use ASCII letters, digits, underscores and hyphens, starting with a letter or
digit. Match the directory name exactly and avoid names differing only by
case. Use real directories throughout the path from your home directory.
Place the following regular files in each directory.

- `account` contains just the expected primary Google email address.
- `safety-policy` contains just `standard`. See
  [Workspace write safeguards](#optional-workspace-write-safeguards).
- `client_secret.json` holds your desktop OAuth client for login. Follow
  [manual OAuth setup](#manual-oauth-setup-google-cloud-console) and place
  the downloaded file here. Named profiles skip gcloud and do not support
  `auth setup`.

The first two files may have one final newline. Both are required before
running any profile command. For example, after preparing a profile named
`work`, run these commands.

```bash
gws --profile work auth login
gws --profile work auth status
gws --profile work tasks +open
gws --profile=work calendar +agenda
```

Login verifies the Google email before saving `credentials.enc`. Workspace
requests use only that profile's encrypted user credentials. The CLI checks
the verified UserInfo email before using a token, including when a subscription
renews it. It ignores saved token caches and shares the verified token within
a command. Helpers use the bound address for `--account` and reject a
different address. Discovery and timezone caches stay in the profile.
The OS keyring backend uses the existing shared encryption key.

Named commands skip `.env`. Unset `GOOGLE_APPLICATION_CREDENTIALS` and
the `GOOGLE_WORKSPACE_CLI_` variables `CONFIG_DIR`, `TOKEN`,
`CREDENTIALS_FILE`, `CLIENT_ID` and `CLIENT_SECRET` before selecting a profile.
Keep profile files, Discovery caches and the home directory trusted.
Protect the output of `auth status` and `auth export` as sensitive data.

### Which setup should I use?

| I have… | Use |
|---|---|
| `gcloud` installed and authenticated | [`gws auth setup`](#interactive-local-desktop) (fastest) |
| A GCP project but no `gcloud` | [Manual OAuth setup](#manual-oauth-setup-google-cloud-console) |
| An existing OAuth access token | [`GOOGLE_WORKSPACE_CLI_TOKEN`](#pre-obtained-access-token) |
| Existing Credentials | [`GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE`](#service-account-server-to-server) |

### Interactive (local desktop)

Credentials are encrypted at rest (AES-256-GCM) with the key stored in your OS keyring (or `~/.config/gws/.encryption_key` when `GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND=file`).

```bash
gws auth setup       # one-time: creates a Cloud project, enables APIs, logs you in
gws auth login       # subsequent scope selection and login
```

> `gws auth setup` requires the [`gcloud` CLI](https://cloud.google.com/sdk/docs/install). If you don't have `gcloud`, use the [manual setup](#manual-oauth-setup-google-cloud-console) below instead.

> [!WARNING]
> **Scope limits in testing mode:** If your OAuth app is unverified (testing mode),
> Google limits consent to ~25 scopes. The `recommended` scope preset includes 85+
> scopes and **will fail** for unverified apps (especially for `@gmail.com` accounts).
> Choose individual services instead to filter the scope picker:
> ```bash
> gws auth login -s drive,gmail,sheets
> ```


### Manual OAuth setup (Google Cloud Console)

Use this when `gws auth setup` cannot automate project/client creation, or when you want explicit control.

1. Open Google Cloud Console in the target project:
   - OAuth consent screen: `https://console.cloud.google.com/apis/credentials/consent?project=<PROJECT_ID>`
   - Credentials: `https://console.cloud.google.com/apis/credentials?project=<PROJECT_ID>`
2. Configure OAuth branding/audience if prompted:
   - App type: **External** (testing mode is fine)
3. Add your account under **Test users**
4. Create an OAuth client:
   - Type: **Desktop app**
5. Download the client JSON and save it to:
   - `~/.config/gws/client_secret.json`

> [!IMPORTANT]
> **You must add yourself as a test user.** In the OAuth consent screen, click
> **Test users → Add users** and enter your Google account email. Without this,
> login will fail with a generic "Access blocked" error.

Then run:

```bash
gws auth login
```

### Browser-assisted auth (human or agent)

You can complete OAuth either manually or with browser automation.

- **Human flow**: run `gws auth login`, open the printed URL, approve scopes.
- **Agent-assisted flow**: the agent opens the URL, selects account, handles consent prompts, and returns control once the localhost callback succeeds.

If consent shows **"Google hasn't verified this app"** (testing mode), click **Continue**.
If scope checkboxes appear, select required scopes (or **Select all**) before continuing.

### Headless / CI (export flow)

1. Complete interactive auth on a machine with a browser.
2. Export credentials:
   ```bash
   gws auth export --unmasked > credentials.json
   ```
3. On the headless machine:
   ```bash
   export GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE=/path/to/credentials.json
   gws drive files list   # just works
   ```

### Service Account (server-to-server)

Point to your key file; no login needed.

```bash
export GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE=/path/to/service-account.json
gws drive files list
```

### Pre-obtained Access Token

Useful when another tool (e.g. `gcloud`) already mints tokens for your environment.

```bash
export GOOGLE_WORKSPACE_CLI_TOKEN=$(gcloud auth print-access-token)
```

### Precedence

| Priority | Source                 | Set via                                 |
| -------- | ---------------------- | --------------------------------------- |
| 1        | Access token           | `GOOGLE_WORKSPACE_CLI_TOKEN`            |
| 2        | Credentials file       | `GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE` |
| 3        | Encrypted credentials  | `gws auth login`                        |
| 4        | Plaintext credentials  | `~/.config/gws/credentials.json`        |

If `credentials.enc` is missing, `gws` tries plaintext credentials and then
Application Default Credentials (ADC). If `gws` cannot read or decrypt the file
or parse its contents, authentication stops to avoid switching accounts.
Check file permissions and access to the original encryption key. The saved
credentials and token caches are left in place.

Environment variables can also live in a `.env` file.

## AI Agent Skills

The repo ships 100+ Agent Skills (`SKILL.md` files) — one for every supported API, plus higher-level helpers for common workflows and 50 curated recipes for Gmail, Drive, Docs, Calendar, and Sheets. See the full [Skills Index](docs/skills.md) for the complete list.

```bash
# Install all skills at once
npx skills add https://github.com/googleworkspace/cli

# Or pick only what you need
npx skills add https://github.com/googleworkspace/cli/tree/main/skills/gws-drive
npx skills add https://github.com/googleworkspace/cli/tree/main/skills/gws-gmail
```

<details>
<summary>OpenClaw setup</summary>

```bash
# Symlink all skills (stays in sync with repo)
ln -s $(pwd)/skills/gws-* ~/.openclaw/skills/

# Or copy specific skills
cp -r skills/gws-drive skills/gws-gmail ~/.openclaw/skills/
```

The `gws-shared` skill includes an `install` block so OpenClaw auto-installs the CLI via `npm` if `gws` isn't on PATH.

</details>

## Gemini CLI Extension

1. Authenticate the CLI first:

   ```bash
   gws auth setup
   ```

2. Install the extension into the Gemini CLI:
   ```bash
   gemini extensions install https://github.com/googleworkspace/cli
   ```

Installing this extension gives your Gemini CLI agent direct access to all `gws` commands and Google Workspace agent skills. Because `gws` handles its own authentication securely, you simply need to authenticate your terminal once prior to using the agent, and the extension will automatically inherit your credentials.

## Advanced Usage

### Optional Workspace write safeguards

To enable the policy for one configuration directory, create a regular file
named `safety-policy` there containing only `standard` with an optional final
newline. Use `GOOGLE_WORKSPACE_CLI_CONFIG_DIR` if set. Otherwise use
`~/.config/gws` or the existing legacy configuration directory. A missing
file leaves the usual behavior in place. An invalid or unreadable marker
stops writes through the request executor and Calendar batch workflow.

| Service | Blocked | Requires terminal approval |
| --- | --- | --- |
| Gmail | Permanent message, thread and draft deletion, including batch deletion | Sending mail or drafts, including send, reply and forward helpers |
| Calendar | ACL writes, clearing or deleting a calendar | Guest changes, automatic declines, notifications and event changes with uncertain notification behavior |
| Drive | Deleting files, revisions or shared drives and emptying trash | Public grants, ownership transfers, ambiguous permission changes, revision updates and replacement uploads |
| People | — | Bulk contact deletion, including deleting contacts with a group |
| Sheets, Slides and Docs | — | Deleting tabs, replacing text, appends without explicit `INSERT_ROWS` (including `+append`), clearing or overwriting multiple cells and other potentially destructive batches |

The CLI checks every item before dispatching a batch. Only recognized
additive edits such as inserting text or adding a sheet avoid approval.
Creating a draft, moving a file to trash, updating a single cell and deleting
a Tasks list remain available without an extra prompt. For Calendar, a new
event without guests or automatic declines can omit notification flags. Use
`"sendUpdates":"none"` on ordinary guest-free patches. Raw event deletions
and full replacements always require approval because they can remove guests.

With `workflow +calendar-apply`, a quiet deletion can proceed unattended
only when preflight finds a single event with no guests and no indication
of hidden or incomplete attendee data. Recurring events and individual
instances require approval. A batch that sends updates asks once up front
for both notifications and any deletions. Denying approval stops the entire
batch before any writes.

Review the command and target before typing the fresh code printed on the
terminal. Approval applies to that invocation only. Redirecting stdin or
stderr prevents approval, as does `--non-interactive` on `+calendar-apply`.
The prompt omits message contents and cannot verify recipients inside raw mail.
Use `--dry-run` to preview the protected operations without sending the write.
Discovery and authentication may still run. Some unrelated helpers, including
`gmail +watch`, `workflow +email-to-task` and `workflow +file-announce`, can
still make changes with `--dry-run`.

This is a safeguard against mistakes in this CLI. It relies on trusted
Discovery documents, configuration and terminal access. Other profiles,
clients, scripts and indirect actions through other services are outside its
scope. Keep account permissions appropriately limited.

### Multipart Uploads

```bash
gws drive files create --json '{"name": "report.pdf"}' --upload ./report.pdf
```

### Pagination

| Flag                | Description                                    | Default |
| ------------------- | ---------------------------------------------- | ------- |
| `--page-all`        | Auto-paginate, one JSON line per page (NDJSON) | off     |
| `--page-limit <N>`  | Max pages to fetch                             | 10      |
| `--page-delay <MS>` | Delay between pages                            | 100 ms  |

With `--page-all`, reaching the page limit with another cursor prints a
warning on stderr. An invalid or repeated cursor stops pagination with an
error. Pages already written remain available.

### Google Sheets — Shell Escaping

Sheets ranges use `!` which bash interprets as history expansion. Always wrap values in **single quotes**:

```bash
# Read cells A1:C10 from "Sheet1"
gws sheets spreadsheets values get \
  --params '{"spreadsheetId": "SPREADSHEET_ID", "range": "Sheet1!A1:C10"}'

# Append rows
gws sheets spreadsheets values append \
  --params '{"spreadsheetId": "ID", "range": "Sheet1!A1", "valueInputOption": "USER_ENTERED"}' \
  --json '{"values": [["Name", "Score"], ["Alice", 95]]}'
```

### Helper Commands

Some services ship hand-crafted helper commands alongside the auto-generated Discovery surface. Helper commands are prefixed with `+` so they are visually distinct and never collide with Discovery-generated method names.

Time-aware helpers (`+agenda`, `+standup-report`, `+weekly-digest`, `+meeting-prep`) automatically use your **Google account timezone** (fetched from Calendar Settings API and cached for 24 hours). Override with `--timezone`/`--tz` on `+agenda`, or set the `--timezone` flag for explicit control.

Run `gws <service> --help` to see both Discovery methods and helper commands together.

```bash
gws gmail --help      # shows +send, +reply, +reply-all, +forward, +triage, +watch …
gws calendar --help   # shows +insert, +agenda …
gws drive --help      # shows +upload …
```

**Full helper reference:**

| Service | Command | Description |
|---------|---------|-------------|
| `gmail` | `+send` | Send an email |
| `gmail` | `+reply` | Reply to a message (handles threading automatically) |
| `gmail` | `+reply-all` | Reply-all to a message |
| `gmail` | `+forward` | Forward a message to new recipients |
| `gmail` | `+triage` | Show unread inbox summary (sender, subject, date) |
| `gmail` | `+watch` | Watch for new emails and stream them as NDJSON |
| `sheets` | `+append` | Append a row to a spreadsheet |
| `sheets` | `+read` | Read values from a spreadsheet |
| `docs` | `+write` | Append text to a document |
| `chat` | `+send` | Send a message to a space |
| `drive` | `+upload` | Upload a file with automatic metadata |
| `calendar` | `+insert` | Create a new event |
| `calendar` | `+agenda` | Show upcoming events (uses Google account timezone; override with `--timezone`) |
| `script` | `+push` | Replace all files in an Apps Script project with local files |
| `tasks` | `+open` | Read open tasks across lists for a verified account |
| `workflow` | `+standup-report` | Today's meetings + open tasks as a standup summary |
| `workflow` | `+meeting-prep` | Prepare for your next meeting: agenda, attendees, and linked docs |
| `workflow` | `+search` | Search Gmail, Calendar, Drive, Docs and Sheets for a verified account |
| `workflow` | `+freebusy` | Check availability across selected calendars |
| `workflow` | `+calendar-apply` | Preview or apply independent changes to one calendar |
| `workflow` | `+email-to-task` | Convert a Gmail message into a Google Tasks entry |
| `workflow` | `+weekly-digest` | Weekly summary: this week's meetings + unread email count |
| `workflow` | `+file-announce` | Announce a Drive file in a Chat space |
| `events` | `+subscribe` | Subscribe to Workspace events and stream them as NDJSON |
| `events` | `+renew` | Renew/reactivate Workspace Events subscriptions |
| `modelarmor` | `+sanitize-prompt` | Sanitize a user prompt through a Model Armor template |
| `modelarmor` | `+sanitize-response` | Sanitize a model response through a Model Armor template |
| `modelarmor` | `+create-template` | Create a new Model Armor template |

**Examples:**

```bash
# Send an email
gws gmail +send --to alice@example.com --subject "Hello" --body "Hi there"

# Reply to a message
gws gmail +reply --message-id MESSAGE_ID --body "Thanks!"

# Append a row to a spreadsheet
gws sheets +append --spreadsheet SPREADSHEET_ID --values "Alice,95"

# Show today's calendar agenda
gws calendar +agenda

# Upload a file to Drive
gws drive +upload ./report.pdf --name "Q1 Report"

# Morning standup summary
gws workflow +standup-report

# Show today's agenda in a specific timezone
gws calendar +agenda --today --timezone America/New_York
```

#### Search Gmail for a verified account

```bash
gws workflow +search --account reader@example.invalid --services gmail \
  --query 'is:unread newer_than:7d' --max 50 --group-by-thread --dry-run
```

Remove `--dry-run` to verify the signed-in email and search. The preview is
local and omits the email and query. Use a user token authorized for email
verification and Gmail search (for example, `openid email` and
`https://www.googleapis.com/auth/gmail.readonly`). Search uses one token
without writing token caches. Use `--non-interactive` to require silent
credential access and `--request-timeout-secs N` to limit each HTTP request.
Set `GOOGLE_WORKSPACE_CLI_LOG=gws::read::timing=debug` for stage durations.

The default limit is 20 matching messages. Search follows pages in Gmail
order, then fetches From, Subject and Date in batches of up to 50.
`--ids-only` skips metadata. Grouping keeps only matching messages and
orders threads by first match. Use `gws gmail +read --id MESSAGE_ID` for
a body after checking the active account separately.

Inspect `services.gmail` in the JSON report. Only `complete` exits successfully.
`truncated` means more matches may exist beyond the limit. A `partial` or
`blocked` report includes errors and a separate truncation flag. Authentication
errors stop before Gmail. Search and triage reject Model Armor.

`gmail +triage` retains its existing sign-in and success output. It now
follows pages, preserves message order, warns when capped and returns a
nonzero status with a JSON report if any reads fail. Its dry run is local.

#### Search Calendar and check availability

```bash
gws workflow +search --account reader@example.invalid --services gmail,calendar \
  --query planning --calendar-id primary --date 2026-03-08 --days 2 \
  --timezone America/New_York --dry-run

gws workflow +freebusy --account reader@example.invalid --calendar-id primary \
  --calendar-id team@example.invalid --date 2026-03-08 --dry-run
```

Remove `--dry-run` to verify the account and read Calendar. Use email verification
and Calendar read access, plus Gmail access when searching both. Each service
interprets the same query using its own search syntax. For an agenda, select
`--services calendar` and omit the query. The default Calendar window covers
today in the verified account's timezone. The date and day count apply only
to Calendar, with each boundary at local midnight.

Repeat `--calendar-id` to read known IDs directly. Without IDs, search pages
through CalendarList. It expands recurring events and merges results in start
order before applying `--max` (20 by default, separately for each service).
Availability requires IDs and checks up to 50 at once. Inspect
`services.calendar.errors` before treating an empty schedule as free.
Incomplete reads exit nonzero. The existing `calendar +agenda` now follows
all calendar and event pages and reports incomplete reads too.

#### Search files and selected content

```bash
gws workflow +search --account reader@example.invalid --services drive,docs,sheets \
  --query planning --folder-id FOLDER_ID --max 10 --dry-run

gws workflow +search --account reader@example.invalid --services docs \
  --query planning --document-id DOCUMENT_ID --dry-run

gws workflow +search --account reader@example.invalid --services sheets \
  --query planning --spreadsheet-id SPREADSHEET_ID \
  --range 'Current!B2:E20' --range 'Archive!A1:C10' --dry-run
```

Remove `--dry-run` to read. Combine any of the five services in one
comma-separated list to share account verification. Use a token with email
verification and read access to each API in the preview. The preview omits
your account, query, IDs and ranges.

Drive, Docs and Sheets default to Drive index searches. Each returns file
metadata in `services.<service>.files`. Docs and Sheets filter by file type.
The default uses Drive's `fullText` search. Use `--name-prefix` for a file name
prefix, `--folder-id` for direct children or `--drive-id` for a shared drive.
Drive keeps shortcuts separate. Add `--resolve-shortcuts` to fetch missing
target metadata. Search results omit resource keys and file links.
An indexed match can come from metadata, and the index can miss content.

- `--docs-content` searches indexed Docs candidates. Repeat `--document-id`
  to skip Drive and search known documents directly. Each matching paragraph
  includes a tab, heading, location and excerpt. The search includes nested
  tabs and tables in the document body.
- Repeat `--range` to search bounded A1 ranges in each indexed spreadsheet.
  Repeat `--spreadsheet-id` to bypass Drive. An unnamed range such as
  `A1:E20` uses the first visible sheet. Each spreadsheet gets one request
  for all ranges. Results include cell addresses. Use `--formulas` to
  search formulas instead of formatted values.

If Sheets returns a smaller rectangle starting at the requested cell, the
helper keeps matches within `returnedRange` and reports `rangeClipped`.
Even an empty clipped range makes the read partial and exits nonzero.
`rangesRead` counts fully covered ranges and `rangesClipped` counts shorter
ones across spreadsheets. A shifted, expanded or wrong-tab response
contributes no matches. Missing trailing empty cells within the returned
bounds are normal.

Content search uses a case-insensitive substring of each paragraph or
cell and puts hits in `matches`. The per-service `--max` limits both candidate
files and returned hits (20 each by default). Only `complete` exits zero.
Check each service's `status`, `truncated` and `errors` before interpreting
an empty result. A Drive `incompleteSearch` makes the read incomplete even
when the API returned no files.

#### Track changed IDs for one account

```bash
gws workflow +changes --account reader@example.invalid --service gmail --baseline --dry-run
gws workflow +changes --account reader@example.invalid --service gmail --resume < checkpoint.json
```

Remove `--dry-run` to start tracking. The preview skips stdin and authentication.
Choose `gmail`, `drive` or `calendar`. For Calendar, include one
`--calendar-id` (such as `primary`) on both calls. Use a sign-in with verified
email and read access to the service. The command supports `--non-interactive`
and `--request-timeout-secs`, requires JSON output and rejects Model Armor.

A baseline returns an empty `changedIds` array and a starting `checkpoint`.
Gmail and Drive request current cursors. Calendar must page through all
events, including deleted entries, to obtain a sync token. It requests only
IDs and pagination fields and discards those initial IDs.

Save only the `checkpoint` object as private JSON for the next call.
The CLI stores no checkpoint or index. Feed the object to `--resume` on
stdin with the same account, service and calendar. A scope fingerprint
detects accidental mix-ups. Use only trusted checkpoints because anyone
can recompute the fingerprint. Delete your copy to stop tracking.

A complete resume covers only changes visible under the current permissions.
For Drive, reuse the same credentials, app and permissions. Start a fresh
baseline if the app or the scopes granted to the sign-in change.
The result lists distinct message, file or event IDs, including
IDs that may have been removed or become inaccessible. Drive uses the
user change feed with its default shared drive settings. Calendar keeps
recurring series unexpanded. Look up individual IDs for current state.
Replace the checkpoint only after processing a successful result. On
failure keep the previous checkpoint and retry. For `resync-required`,
reconcile any local data separately and establish a fresh baseline.
A new baseline alone cannot recover changes missing from an expired feed.

#### Preview and apply independent Calendar changes

```bash
gws workflow +calendar-apply --account reader@example.invalid --calendar-id primary \
  --operations '[{"op":"patch","id":"abcde","target":"single","sendUpdates":"all","fields":{"summary":"Planning"}}]' \
  --dry-run
```

The local preview lists targets and field names without reading events.
Replace `--dry-run` with `--apply` only after reviewing the input. Applying
requires email verification and Calendar event write access. Supply one
calendar and an array of distinct event IDs. Choose `single`, `series` or
`instance` for each target and `all`, `externalOnly` or `none` for
`sendUpdates`. Choosing `none` can prevent synchronization with external
calendars and cause some attendees to lose the event. A series change
affects the entire series.

- `patch` accepts strings for `summary`, `description` and `location`.
- `delete` takes no fields.
- `insert` creates a single event. Supply a stable, unique ID of 5–1024
  characters from `0-9` and `a-v`. Include `start` and `end` in `fields`,
  each like `{"dateTime":"2026-03-08T10:00:00Z"}`.

The helper checks recurrence and the current ETag before edits and deletes.
It skips unchanged patches and rejects combined series and instance changes.
Batches are independent and can partly succeed. Check every operation when
the command exits nonzero. A `conflict` needs review. A `reconciled` result
means a follow-up read found the intended state. For `unknown`, inspect
Calendar before taking further action. The helper never resends a write.

#### Read open Google Tasks

```bash
gws tasks +open --account reader@example.invalid
gws tasks +open --account reader@example.invalid --list LIST_ID
gws tasks +open --account reader@example.invalid --dry-run
gws tasks +open --account reader@example.invalid --non-interactive --request-timeout-secs 30
```

Use a user access token or authorized-user credentials with
`openid`, `https://www.googleapis.com/auth/userinfo.email` and
`https://www.googleapis.com/auth/tasks.readonly` (or the full Tasks scope).
The helper checks the verified Google UserInfo email against `--account`
before reading any lists. Matching ignores case and preserves dots and
aliases. The flag checks the active credentials and never switches accounts.
Service account files are unsupported.

The helper refreshes user credentials in memory once per invocation and
uses the same token for all pages. It leaves saved keys, credentials and
token caches untouched. A rejected token stops further requests. Normal
Discovery startup still applies, including for `--dry-run`, which prints the
request plan without loading credentials or contacting UserInfo or Tasks.

Use `--request-timeout-secs` with a positive whole number to limit each
HTTP attempt, including its response body. It applies to Discovery,
refresh, UserInfo and Tasks. The existing connection timeout still applies.
Retries, backoff, pagination and credential access can make the full read
take longer. Omitting the option preserves the existing timeouts.

For unattended reads, `--non-interactive` suppresses macOS Keychain
interaction during the saved-key lookup. If access needs a prompt, the read
fails. On Linux, the default backend can read an existing file key without
contacting the keyring. Other platforms refuse native keyring lookups.
Explicit tokens, user credential files and profiles already configured for
file key storage work without native prompts. The option never changes
the storage backend. If a key is unavailable, check access interactively
with the intended executable before retrying.

By default the helper reads every list and requests assigned tasks too.
When it discovers two or more lists, it sends the first page GETs in
multipart POSTs to `https://tasks.googleapis.com/batch`, up to 50 per batch.
Each GET still counts toward quota. A single list and all later pages use
individual GETs. `--list` skips list discovery and reads one ID.

Each batch has at most four sends total. Outer HTTP 429 responses,
connection failures and timeouts before headers share that budget with
individual 429 parts. After a successful envelope only throttled parts
are resent. The retry waits for the longest applicable delay, using numeric
`Retry-After` seconds capped at 60 or a fallback of 1, 2 and 4 seconds.
A missing or malformed part can hide a token rejection, so the helper
stops further requests and reports incomplete results. If a part cannot
be assigned to a list, the report includes `batchError` even when all
expected pages were received. The helper does not switch to individual
requests when a batch fails.

To time a read, set `GOOGLE_WORKSPACE_CLI_LOG=gws::tasks::timing=debug`.
The CLI writes elapsed milliseconds to stderr for each stage it runs.
`discovery` covers CLI startup document loading, `credentials` includes
saved key access, and `refresh` covers the token request. `userinfo`,
`list_discovery` and `task_fetch` measure identity verification, list
enumeration and reading task pages, including retries. The timing messages
omit account, list and task data.

JSON groups open tasks by list and excludes completed, hidden and
deleted tasks. Only
`"status": "complete"` (exit 0) establishes an empty result. On exit 1,
`partial` or `blocked` reports include available results and reasons for
`partial` or `unread` lists. A `discoveryError` means more lists may exist.
An authentication or identity failure returns `authError` (exit 2) before
the first Tasks request. Non-JSON formats and configured Model Armor
templates are rejected (exit 3) to preserve status and avoid sending task
data through a separate authentication flow.

#### Include Tasks in a standup report

```bash
gws workflow +standup-report
gws workflow +standup-report --account reader@example.invalid
```

Add `--dry-run` in either mode to validate the arguments and print a local
plan without loading credentials or making requests. Standup rejects
configured Model Armor templates before accessing data.

The default report uses ordinary authentication and reads all pages of
the default list. Pass `--account` to verify the user and include every
list with the same credentials and scopes as `tasks +open`. Both modes
include assigned tasks and require Calendar read access
(`https://www.googleapis.com/auth/calendar.readonly` or equivalent).
One token covers both services. The meeting section retains its 25-event
limit. Verified reports require a successful Calendar timezone and events
read. The default mode retains its warning and empty meeting section if
events are unavailable.

An incomplete Tasks scan stops the report before Calendar. The command
exits 1 and prints JSON with `status`, `reason` and any available task
titles and due dates, without a `taskCount`. Use `tasks +open` for
per-list diagnostics. Only a successful report can establish a zero count
for the selected scope.

### Model Armor (Response Sanitization)

Integrate [Google Cloud Model Armor](https://cloud.google.com/security/products/model-armor) to scan API responses for prompt injection before they reach your agent.

```bash
gws gmail users messages get --params '...' \
  --sanitize "projects/P/locations/L/templates/T"
```

| Variable                                 | Description                  |
| ---------------------------------------- | ---------------------------- |
| `GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE` | Default Model Armor template |
| `GOOGLE_WORKSPACE_CLI_SANITIZE_MODE`     | `warn` (default) or `block`  |

## Environment Variables

All variables are optional. See [`.env.example`](.env.example) for a copy-paste template.

| Variable | Description |
|---|---|
| `GOOGLE_WORKSPACE_CLI_TOKEN` | Pre-obtained OAuth2 access token (highest priority) |
| `GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE` | Path to OAuth credentials JSON (user or service account) |
| `GOOGLE_WORKSPACE_CLI_CLIENT_ID` | OAuth client ID (alternative to `client_secret.json`) |
| `GOOGLE_WORKSPACE_CLI_CLIENT_SECRET` | OAuth client secret (paired with `CLIENT_ID`) |
| `GOOGLE_WORKSPACE_CLI_CONFIG_DIR` | Override config directory (default: `~/.config/gws`) |
| `GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE` | Default Model Armor template |
| `GOOGLE_WORKSPACE_CLI_SANITIZE_MODE` | `warn` (default) or `block` |
| `GOOGLE_WORKSPACE_CLI_LOG` | Log level for stderr (e.g., `gws=debug`). Off by default. |
| `GOOGLE_WORKSPACE_CLI_LOG_FILE` | Directory for JSON log files with daily rotation. Off by default. |
| `GOOGLE_WORKSPACE_PROJECT_ID` | GCP project ID override for quota/billing and fallback for helper commands |

Environment variables can also be set in a `.env` file (loaded via [dotenvy](https://crates.io/crates/dotenvy)).

## Exit Codes

`gws` uses structured exit codes so scripts can branch on the failure type without parsing error output.

| Code | Meaning | Example cause |
|------|---------|---------------|
| `0` | Success | Command completed normally |
| `1` | API error | Google returned a 4xx/5xx response |
| `2` | Auth error | Credentials missing, expired, or invalid |
| `3` | Validation error | Bad arguments, unknown service, invalid flag |
| `4` | Discovery error | Could not fetch the API schema document |
| `5` | Internal error | Unexpected failure |

```bash
gws drive files list --params '{"fileId": "bad"}'
echo $?   # 1 — API error

gws unknown-service files list
echo $?   # 3 — validation error (unknown service)
```

## Architecture

`gws` uses a **two-phase parsing** strategy:

1. Read `argv[1]` to identify the service (e.g. `drive`)
2. Fetch the service's Discovery Document (cached 24 h). Invalid cached JSON triggers a refetch. Only a successfully parsed response replaces the cache entry.
3. Build a `clap::Command` tree from the document's resources and methods
4. Re-parse the remaining arguments
5. Authenticate, build the HTTP request, execute

All output — success, errors, download metadata — is structured JSON.

## Troubleshooting

### "Access blocked" or 403 during login

Your OAuth app is in **testing mode** and your account is not listed as a test user.

**Fix:** Open the [OAuth consent screen](https://console.cloud.google.com/apis/credentials/consent) in your GCP project → **Test users** → **Add users** → enter your Google account email. Then retry `gws auth login`.

### "Google hasn't verified this app"

Expected when your app is in testing mode. Click **Advanced** → **Go to \<app name\> (unsafe)** to proceed. This is safe for personal use; verification is only required to publish the app to other users.

### Too many scopes / consent screen error

Unverified (testing mode) apps are limited to ~25 OAuth scopes. The `recommended` scope preset includes many scopes and will exceed this limit.

**Fix:** Select only the scopes you need:

```bash
gws auth login --scopes drive,gmail,calendar
```

### `gcloud` CLI not found

`gws auth setup` requires the `gcloud` CLI to automate project creation. You have three options:

1. [Install gcloud](https://cloud.google.com/sdk/docs/install) and use `gcloud` directly.
2. Re-run `gws auth setup` which wraps `gcloud` calls.
3. Skip `gcloud` entirely — set up OAuth credentials manually in the [Cloud Console](#manual-oauth-setup-google-cloud-console)

### `redirect_uri_mismatch`

The OAuth client was not created as a **Desktop app** type. In the [Credentials](https://console.cloud.google.com/apis/credentials) page, delete the existing client, create a new one with type **Desktop app**, and download the new JSON.

### API not enabled — `accessNotConfigured`

If a required Google API is not enabled for your GCP project, you will see a
403 error with reason `accessNotConfigured`:

```json
{
  "error": {
    "code": 403,
    "message": "Gmail API has not been used in project 549352339482 ...",
    "reason": "accessNotConfigured",
    "enable_url": "https://console.developers.google.com/apis/api/gmail.googleapis.com/overview?project=549352339482"
  }
}
```

`gws` also prints an actionable hint to **stderr**:

```
💡 API not enabled for your GCP project.
   Enable it at: https://console.developers.google.com/apis/api/gmail.googleapis.com/overview?project=549352339482
   After enabling, wait a few seconds and retry your command.
```

**Steps to fix:**

1. Click the `enable_url` link (or copy it from the `enable_url` JSON field).
2. In the GCP Console, click **Enable**.
3. Wait ~10 seconds, then retry your `gws` command.

> [!TIP]
> You can also run `gws auth setup` which walks you through enabling all required
> APIs for your project automatically.

## Development

```bash
cargo build                       # dev build
cargo clippy -- -D warnings       # lint
cargo test                        # unit tests
./scripts/coverage.sh             # HTML coverage report → target/llvm-cov/html/
```

## License

Apache-2.0

## Disclaimer

> [!CAUTION]
> This is **not** an officially supported Google product.
