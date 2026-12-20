// Copyright 2026 Google LLC
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Caller-managed change feeds. Only a complete scan returns a checkpoint.
use super::{calendar::reads, modelarmor::SanitizeConfig, read::*, search::verified_command};
use crate::{auth, error::GwsError, validate};
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashSet};

pub(super) fn command() -> Command {
    verified_command("+changes")
        .about("Start tracking changes or read changed IDs from a checkpoint")
        .arg(
            Arg::new("service")
                .long("service")
                .required(true)
                .value_parser(clap::value_parser!(Service)),
        )
        .arg(
            Arg::new("calendar-id")
                .long("calendar-id")
                .required_if_eq("service", "calendar")
                .help("One calendar ID, only for Calendar"),
        )
        .arg(
            Arg::new("baseline")
                .long("baseline")
                .action(ArgAction::SetTrue)
                .required_unless_present("resume")
                .conflicts_with("resume")
                .help("Start tracking now without returning existing items"),
        )
        .arg(
            Arg::new("resume")
                .long("resume")
                .action(ArgAction::SetTrue)
                .help("Read the previous checkpoint JSON object from stdin"),
        )
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
#[value(rename_all = "lower")]
enum Service {
    Gmail,
    Calendar,
    Drive,
}

#[derive(Serialize)]
struct Scope {
    version: u8,
    service: Service,
    account: String,
    calendar_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    scope: String,
    cursor: String,
}

fn resume(input: impl std::io::Read, scope: &Scope) -> Result<String, GwsError> {
    let invalid = || GwsError::Validation("Invalid checkpoint or mismatched scope.".into());
    let checkpoint: Checkpoint = serde_json::from_reader(input).map_err(|_| invalid())?;
    if checkpoint.scope != scope.fingerprint() || !scope.service.valid_cursor(&checkpoint.cursor) {
        return Err(invalid());
    }
    Ok(checkpoint.cursor)
}

pub(super) async fn handle(args: &ArgMatches, sanitize: &SanitizeConfig) -> Result<(), GwsError> {
    let scope = Scope {
        version: 1,
        service: *args.get_one::<Service>("service").unwrap(),
        account: args
            .get_one::<String>("account")
            .unwrap()
            .to_ascii_lowercase(),
        calendar_id: args.get_one::<String>("calendar-id").cloned(),
    };
    if !valid_account(&scope.account)
        || (scope.service == Service::Calendar) != scope.calendar_id.is_some()
        || scope
            .calendar_id
            .as_deref()
            .is_some_and(|id| !reads::valid_id(id))
    {
        return Err(GwsError::Validation(
            "Provide a valid --account and use --calendar-id only with Calendar.".into(),
        ));
    }
    if sanitize.template.is_some()
        || args
            .get_one::<String>("format")
            .is_some_and(|f| f != "json")
    {
        return Err(GwsError::Validation(
            "workflow +changes requires JSON and does not support Model Armor.".into(),
        ));
    }
    let baseline = args.get_flag("baseline");
    if args.get_flag("dry-run") {
        println!(
            "{}",
            json!({"dry_run":true,"verify":USERINFO,"service":scope.service,"baseline":baseline,"checkpointFromStdin":!baseline})
        );
        return Ok(());
    }
    let start = if baseline {
        None
    } else {
        Some(resume(std::io::stdin().lock(), &scope)?)
    };
    let client = read_client(request_timeout(args))?;
    let token = verified_token(
        &client,
        &Google,
        &scope.account,
        args.get_flag("non-interactive"),
    )
    .await?;
    let quota = auth::get_quota_project();
    let mut session = Session::new(&client, &Google, &token, quota.as_deref());
    let report = scan(&mut session, scope, start.as_deref())
        .await
        .map_err(|report| GwsError::Other(IncompleteRead(report).into()))?;
    println!("{report}");
    Ok(())
}

fn valid_token(value: &str) -> bool {
    !value.is_empty() && !value.contains(char::is_control) && !value.contains(char::is_whitespace)
}

impl Service {
    fn valid_cursor(self, value: &str) -> bool {
        valid_token(value)
            && (self != Service::Gmail
                || (value.bytes().all(|b| b.is_ascii_digit())
                    && value.parse::<u64>().is_ok_and(|n| n > 0)))
    }
}

impl Scope {
    fn fingerprint(&self) -> String {
        let scope = serde_json::to_vec(self).expect("serializable scope");
        format!("{:x}", Sha256::digest(scope))
    }

    fn request(
        &self,
        client: &reqwest::Client,
        start: Option<&str>,
        page: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let request = match (self.service, start) {
            (Service::Gmail, None) => client
                .get("https://gmail.googleapis.com/gmail/v1/users/me/profile")
                .query(&[("fields", "historyId")]),
            (Service::Gmail, Some(id)) => client
                .get("https://gmail.googleapis.com/gmail/v1/users/me/history")
                .query(&[
                    ("startHistoryId", id),
                    ("fields", concat!(
                        "history(messages(id),messagesAdded(message(id)),messagesDeleted(message(id)),",
                        "labelsAdded(message(id)),labelsRemoved(message(id))),nextPageToken,historyId"
                    )),
                ]),
            (Service::Drive, None) => client
                .get("https://www.googleapis.com/drive/v3/changes/startPageToken")
                .query(&[("fields", "startPageToken")]),
            (Service::Drive, Some(token)) => client
                .get("https://www.googleapis.com/drive/v3/changes")
                .query(&[
                    ("pageToken", page.unwrap_or(token)),
                    (
                        "fields",
                        "changes(changeType,fileId),nextPageToken,newStartPageToken",
                    ),
                ]),
            (Service::Calendar, token) => {
                let id = validate::encode_path_segment(self.calendar_id.as_deref().unwrap());
                let request = client
                    .get(format!("{}/calendars/{id}/events", reads::BASE))
                    .query(&[
                        ("showDeleted", "true"),
                        ("singleEvents", "false"),
                        ("fields", "items(id),nextPageToken,nextSyncToken"),
                    ]);
                if let Some(token) = token {
                    request.query(&[("syncToken", token)])
                } else {
                    request
                }
            }
        };
        match page {
            Some(token) if self.service != Service::Drive => request.query(&[("pageToken", token)]),
            _ => request,
        }
    }
}

fn collect_history(record: &Value, ids: &mut BTreeSet<String>) -> Result<(), &'static str> {
    // A record may repeat the same message in the generic and typed collections.
    let mut found = false;
    for field in [
        "messages",
        "messagesAdded",
        "messagesDeleted",
        "labelsAdded",
        "labelsRemoved",
    ] {
        let Some(entries) = record.get(field) else {
            continue;
        };
        for entry in entries.as_array().ok_or(MALFORMED)? {
            let message = if field == "messages" {
                entry
            } else {
                &entry["message"]
            };
            let id = message["id"]
                .as_str()
                .filter(|id| valid_token(id))
                .ok_or(MALFORMED)?;
            ids.insert(id.to_owned());
            found = true;
        }
    }
    found.then_some(()).ok_or(MALFORMED)
}

fn collect_ids(
    service: Service,
    body: &Value,
    ids: &mut BTreeSet<String>,
    baseline: bool,
) -> Result<(), &'static str> {
    let field = match service {
        Service::Gmail => "history",
        Service::Calendar => "items",
        Service::Drive => "changes",
    };
    // Google omits empty repeated fields, including history on an unchanged mailbox.
    let Some(items) = body.get(field) else {
        return Ok(());
    };
    for item in items.as_array().ok_or(MALFORMED)? {
        if service == Service::Drive && item.get("changeType").is_some_and(|kind| kind != "file") {
            return Err("unsupported Drive change");
        }
        if service == Service::Gmail {
            collect_history(item, ids)?;
            continue;
        }
        let key = if service == Service::Drive {
            "fileId"
        } else {
            "id"
        };
        let id = item[key]
            .as_str()
            .filter(|id| valid_token(id))
            .ok_or(MALFORMED)?;
        if !baseline {
            ids.insert(id.to_owned());
        }
    }
    Ok(())
}

async fn scan(
    session: &mut Session<'_, impl Transport>,
    scope: Scope,
    start: Option<&str>,
) -> Result<Value, Value> {
    let service = scope.service;
    let baseline = start.is_none();
    let failure = |reason: &'static str| {
        let expired = !baseline
            && matches!(
                (service, reason),
                (Service::Gmail, "resource not found") | (Service::Calendar, "resource gone")
            );
        json!({"service":service,"status":if expired {"resync-required"}else{"incomplete"},"reason":reason})
    };
    let mut ids = BTreeSet::new();
    let mut seen = HashSet::new();
    if let (Service::Drive, Some(cursor)) = (service, start) {
        seen.insert(cursor.to_owned());
    }
    let mut history_id = start.and_then(|id| id.parse::<u64>().ok());
    let mut page = None;
    let cursor_key = match (service, baseline) {
        (Service::Gmail, _) => "historyId",
        (Service::Drive, true) => "startPageToken",
        (Service::Drive, false) => "newStartPageToken",
        (Service::Calendar, _) => "nextSyncToken",
    };
    loop {
        let request = scope.request(session.client, start, page.as_deref());
        let body = session.get(request).await.map_err(failure)?;
        if !body.is_object() || body.get("error").is_some() {
            return Err(failure(MALFORMED));
        }
        if !baseline || service == Service::Calendar {
            collect_ids(service, &body, &mut ids, baseline).map_err(failure)?;
        }
        let cursor = body
            .get(cursor_key)
            .map(|value| {
                value
                    .as_str()
                    .filter(|s| service.valid_cursor(s))
                    .ok_or_else(|| failure(MALFORMED))
            })
            .transpose()?;
        if let (Service::Gmail, Some(id)) = (service, cursor) {
            let id = id.parse::<u64>().map_err(|_| failure(MALFORMED))?;
            if history_id.is_some_and(|previous| id < previous) {
                return Err(failure("history ID went backwards"));
            }
            history_id = Some(id);
        }
        if let Some(next) = body.get("nextPageToken") {
            let next = next
                .as_str()
                .filter(|s| valid_token(s))
                .ok_or_else(|| failure(MALFORMED))?;
            if (baseline && service != Service::Calendar)
                || (cursor.is_some() && service != Service::Gmail)
                || !seen.insert(next.to_owned())
            {
                return Err(failure("invalid page sequence"));
            }
            page = Some(next.to_owned());
            continue;
        }
        let cursor = cursor.ok_or_else(|| failure(MALFORMED))?.to_owned();
        let checkpoint = Checkpoint {
            scope: scope.fingerprint(),
            cursor,
        };
        return Ok(
            json!({"status":"complete","baseline":baseline,"changedIds":ids,"checkpoint":checkpoint}),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::VecDeque, sync::Mutex};

    struct Mock {
        pages: Mutex<VecDeque<Response>>,
        urls: Mutex<Vec<reqwest::Url>>,
    }

    impl Transport for Mock {
        async fn send(&self, request: reqwest::RequestBuilder, retry: bool) -> Response {
            assert!(retry);
            let request = request.build().unwrap();
            assert_eq!(request.headers()["authorization"], "Bearer synthetic");
            self.urls.lock().unwrap().push(request.url().clone());
            self.pages.lock().unwrap().pop_front().unwrap()
        }
        async fn batch(&self, _: reqwest::RequestBuilder) -> batch::Envelope {
            panic!("unexpected batch")
        }
    }

    fn scope(service: Service) -> Scope {
        Scope {
            version: 1,
            service,
            account: "reader@example.invalid".into(),
            calendar_id: (service == Service::Calendar).then(|| "a/b".into()),
        }
    }

    async fn run(
        service: Service,
        start: Option<&str>,
        pages: Vec<Response>,
    ) -> (Result<Value, Value>, Vec<reqwest::Url>) {
        let mock = Mock {
            pages: Mutex::new(pages.into()),
            urls: Mutex::new(vec![]),
        };
        let client = read_client(None).unwrap();
        let mut session = Session::new(&client, &mock, "synthetic", None);
        let result = scan(&mut session, scope(service), start).await;
        (result, mock.urls.into_inner().unwrap())
    }

    #[test]
    fn explicit_mode_and_checkpoint_scope() {
        let parse = |extra: &[&str]| {
            command().try_get_matches_from(
                [
                    "+changes",
                    "--account",
                    "reader@example.invalid",
                    "--service",
                    "gmail",
                ]
                .into_iter()
                .chain(extra.iter().copied()),
            )
        };
        assert!(parse(&[]).is_err());
        assert!(parse(&["--baseline", "--resume"]).is_err());
        assert!(parse(&["--resume"]).is_ok());
        let expected = scope(Service::Calendar);
        let checkpoint = json!({"scope":expected.fingerprint(),"cursor":"secret"});
        assert_eq!(
            resume(checkpoint.to_string().as_bytes(), &expected).unwrap(),
            "secret"
        );
        for other in [
            Scope {
                service: Service::Drive,
                ..scope(Service::Calendar)
            },
            Scope {
                version: 2,
                ..scope(Service::Calendar)
            },
            Scope {
                account: "other@example.invalid".into(),
                ..scope(Service::Calendar)
            },
            Scope {
                calendar_id: Some("different".into()),
                ..scope(Service::Calendar)
            },
        ] {
            assert!(resume(checkpoint.to_string().as_bytes(), &other).is_err());
        }
        assert!(resume(checkpoint.to_string().as_bytes(), &scope(Service::Gmail)).is_err());
        assert!(!Service::Gmail.valid_cursor("abc"));
        assert!(!Service::Drive.valid_cursor(" "));
    }

    #[tokio::test]
    async fn baselines_discard_existing_items() {
        for (service, pages) in [
            (Service::Gmail, vec![Ok(json!({"historyId":"42"}))]),
            (Service::Drive, vec![Ok(json!({"startPageToken":"42"}))]),
            (
                Service::Calendar,
                vec![
                    Ok(json!({"items":[{"id":"existing"}],"nextPageToken":"p"})),
                    Ok(json!({"nextSyncToken":"42"})),
                ],
            ),
        ] {
            let (report, urls) = run(service, None, pages).await;
            let report = report.unwrap();
            assert_eq!(report["changedIds"], json!([]));
            assert_eq!(
                resume(report["checkpoint"].to_string().as_bytes(), &scope(service)).unwrap(),
                "42"
            );
            if service == Service::Calendar {
                assert_eq!(urls.len(), 2);
                assert!(urls.iter().all(
                    |url| url.path().contains("a%2Fb") && !url.as_str().contains("syncToken=")
                ));
            }
        }
    }

    #[tokio::test]
    async fn paginate_with_original_scope_and_deduplicate() {
        for (service, first, last) in [
            (
                Service::Gmail,
                json!({"history":[{"messages":[{"id":"a"}]}],"historyId":"56"}),
                json!({"history":[{"messages":[{"id":"b"},{"id":"a"}]}],"historyId":"60"}),
            ),
            (
                Service::Calendar,
                json!({"items":[{"id":"a"}]}),
                json!({"items":[{"id":"b"},{"id":"a"}],"nextSyncToken":"60"}),
            ),
            (
                Service::Drive,
                json!({"changes":[{"fileId":"a"}]}),
                json!({"changes":[{"fileId":"b"},{"fileId":"a"}],"newStartPageToken":"60"}),
            ),
        ] {
            let mut first = first;
            first["nextPageToken"] = json!("p+&");
            let (report, urls) = run(service, Some("42"), vec![Ok(first), Ok(last)]).await;
            let report = report.unwrap();
            assert_eq!(report["changedIds"], json!(["a", "b"]));
            assert_eq!(report["checkpoint"]["cursor"], "60");
            assert_eq!(urls.len(), 2);
            for (i, url) in urls.iter().enumerate() {
                let query = url
                    .query_pairs()
                    .collect::<std::collections::HashMap<_, _>>();
                if i == 1 {
                    assert_eq!(query["pageToken"], "p+&");
                }
                match service {
                    Service::Gmail => assert_eq!(query["startHistoryId"], "42"),
                    Service::Calendar => {
                        assert_eq!(query["syncToken"], "42");
                        assert_eq!(query["showDeleted"], "true");
                        assert_eq!(query["singleEvents"], "false");
                    }
                    Service::Drive if i == 0 => assert_eq!(query["pageToken"], "42"),
                    _ => {}
                }
            }
        }
    }

    #[tokio::test]
    async fn gmail_requests_and_combines_generic_and_typed_message_ids() {
        let page = json!({"historyId":"55","history":[
            {"messagesAdded":[{"message":{"id":"a"}}]},
            {"messagesDeleted":[{"message":{"id":"b"}}]},
            {"labelsAdded":[{"message":{"id":"c"}}],"labelsRemoved":[{"message":{"id":"d"}}]},
            {"messages":[{"id":"e"},{"id":"a"}],"messagesAdded":[{"message":{"id":"a"}}]}
        ]});
        let (report, urls) = run(Service::Gmail, Some("42"), vec![Ok(page)]).await;
        assert_eq!(
            report.unwrap()["changedIds"],
            json!(["a", "b", "c", "d", "e"])
        );
        let fields = urls[0]
            .query_pairs()
            .find(|(key, _)| key == "fields")
            .unwrap()
            .1;
        assert_eq!(fields,"history(messages(id),messagesAdded(message(id)),messagesDeleted(message(id)),labelsAdded(message(id)),labelsRemoved(message(id))),nextPageToken,historyId");
    }

    #[tokio::test]
    async fn gmail_rejects_empty_or_malformed_history_records() {
        for record in [
            json!({}),
            json!({"messages":[],"labelsAdded":[]}),
            json!({"messages":[{"id":"ok"}],"messagesDeleted":null}),
            json!({"messagesAdded":[{}]}),
            json!({"labelsRemoved":[{"message":{"id":12}}]}),
            json!({"messages":[{}],"labelsAdded":[{"message":{"id":"ok"}}]}),
        ] {
            let page = json!({"historyId":"55","history":[record]});
            let error = run(Service::Gmail, Some("42"), vec![Ok(page)])
                .await
                .0
                .unwrap_err();
            assert_eq!(error["status"], "incomplete");
            assert!(error.get("checkpoint").is_none());
        }
    }

    #[tokio::test]
    async fn expiry_and_incomplete_pages_never_issue_a_checkpoint() {
        for (service, status) in [(Service::Gmail, 404), (Service::Calendar, 410)] {
            let reason = check_status(status).unwrap_err();
            let error = run(service, Some("42"), vec![Err(reason)])
                .await
                .0
                .unwrap_err();
            assert_eq!(error["status"], "resync-required");
            assert!(error.get("checkpoint").is_none());
        }
        assert!(run(
            Service::Gmail,
            Some("42"),
            vec![Ok(json!({"historyId":"41"}))]
        )
        .await
        .0
        .is_err());
        for page in [
            Ok(json!({"changes":[{"changeType":"drive"}],"newStartPageToken":"60"})),
            Err(TIMEOUT),
            Ok(json!({})),
            Ok(json!({"changes":null,"newStartPageToken":"60"})),
            Ok(json!({"changes":[{}],"newStartPageToken":"60"})),
            Ok(json!({"nextPageToken":"p"})),
            Ok(json!({"nextPageToken":false})),
            Ok(json!({"nextPageToken":"q","newStartPageToken":"60"})),
        ] {
            let error = run(
                Service::Drive,
                Some("42"),
                vec![
                    Ok(json!({"changes":[{"fileId":"a"}],"nextPageToken":"p"})),
                    page,
                ],
            )
            .await
            .0
            .unwrap_err();
            assert_eq!(error["status"], "incomplete");
            assert!(error.get("checkpoint").is_none());
            assert!(error.get("changedIds").is_none());
        }
        let report = run(
            Service::Drive,
            Some("42"),
            vec![Ok(json!({"newStartPageToken":"60"}))],
        )
        .await
        .0
        .unwrap();
        assert_eq!(report["changedIds"], json!([]));
    }
}
