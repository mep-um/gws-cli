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

//! Verified search across explicitly selected services.
use super::calendar::reads;
use super::{modelarmor::SanitizeConfig, read::*};
use crate::{auth, error::GwsError, validate};
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

mod files;

const MESSAGES: &str = "https://gmail.googleapis.com/gmail/v1/users/me/messages";
const BATCH: &str = "https://gmail.googleapis.com/batch/gmail/v1";

pub(super) fn command() -> Command {
    files::options(reads::options(
        verified_command("+search")
            .about("Search selected services for one verified account")
            .arg(
                Arg::new("services")
                    .long("services")
                    .required(true)
                    .value_delimiter(',')
                    .value_parser(["gmail", "calendar", "drive", "docs", "sheets"]),
            )
            .arg(
                Arg::new("query")
                    .long("query")
                    .help("Search expression sent to each service, optional only for Calendar"),
            )
            .arg(
                Arg::new("max")
                    .long("max")
                    .default_value("20")
                    .value_parser(clap::value_parser!(u32).range(1..))
                    .help("Maximum matches per service"),
            )
            .arg(
                Arg::new("ids-only")
                    .long("ids-only")
                    .action(ArgAction::SetTrue)
                    .help("Skip Gmail metadata reads"),
            )
            .arg(
                Arg::new("group-by-thread")
                    .long("group-by-thread")
                    .action(ArgAction::SetTrue)
                    .help("Group matching messages by first thread occurrence"),
            ),
        false,
    ))
}

pub(super) fn freebusy_command() -> Command {
    reads::options(
        verified_command("+freebusy").about("Check availability across known calendars"),
        true,
    )
}

pub(super) fn verified_command(name: &'static str) -> Command {
    Command::new(name)
        .arg(
            Arg::new("account")
                .long("account")
                .required(true)
                .value_name("EMAIL"),
        )
        .arg(
            Arg::new("non-interactive")
                .long("non-interactive")
                .action(ArgAction::SetTrue)
                .help("Block if silent credential access is unavailable"),
        )
        .arg(
            Arg::new("request-timeout-secs")
                .long("request-timeout-secs")
                .value_parser(clap::value_parser!(u32).range(1..))
                .help("Deadline for each HTTP request including its response body"),
        )
}

pub(super) async fn handle(args: &ArgMatches, sanitize: &SanitizeConfig) -> Result<(), GwsError> {
    run(args, sanitize, false).await
}

pub(super) async fn freebusy(args: &ArgMatches, sanitize: &SanitizeConfig) -> Result<(), GwsError> {
    run(args, sanitize, true).await
}

async fn run(args: &ArgMatches, sanitize: &SanitizeConfig, busy: bool) -> Result<(), GwsError> {
    let account = args.get_one::<String>("account").unwrap();
    let (services, query, max) = if busy {
        (vec!["calendar"], None, 20)
    } else {
        let services = args
            .get_many::<String>("services")
            .unwrap()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let query = args.get_one::<String>("query").map(String::as_str);
        let max = *args.get_one::<u32>("max").unwrap() as usize;
        (services, query, max)
    };
    let gmail = services.contains(&"gmail");
    let calendar = services.contains(&"calendar");
    let ids_only = !busy && args.get_flag("ids-only");
    let group = !busy && args.get_flag("group-by-thread");
    if !valid_account(account)
        || gmail && query.is_none()
        || query.is_some_and(|q| q.trim().is_empty() || q.contains(char::is_control))
        || !gmail && (ids_only || group)
        || !calendar
            && ["days", "date", "timezone", "calendar-id"]
                .iter()
                .any(|k| args.contains_id(k))
    {
        return Err(GwsError::Validation(
            "Check --account, --query and service-specific options. Gmail requires a query.".into(),
        ));
    }
    let plans = if busy {
        vec![]
    } else {
        files::plans(args, &services, query, max)?
    };
    let scope = calendar.then(|| reads::Scope::parse(args)).transpose()?;
    if sanitize.template.is_some()
        || args
            .get_one::<String>("format")
            .is_some_and(|f| f != "json")
    {
        return Err(GwsError::Validation(
            "workflow +search requires JSON and does not support Model Armor.".into(),
        ));
    }
    if args.get_flag("dry-run") {
        let mut plan = json!({"dry_run":true,"verify":USERINFO});
        if let Some(scope) = &scope {
            plan["calendar"] = scope.preview(busy);
            if !busy {
                plan["calendar"]["max"] = json!(max)
            }
        }
        if gmail {
            plan["gmail"] =
                json!({"list":MESSAGES,"max":max,"idsOnly":ids_only,"groupByThread":group});
            if !ids_only {
                plan["gmail"]["metadata"] = json!({"batch":BATCH,"maxParts":batch::BATCH_SIZE,"headers":["From","Subject","Date"]});
            }
        }
        for file in &plans {
            plan[file.service()] = file.preview();
        }
        println!("{plan}");
        return Ok(());
    }
    let client = read_client(request_timeout(args))?;
    let token = verified_token(&client, &Google, account, args.get_flag("non-interactive")).await?;
    let quota = auth::get_quota_project();
    let mut session = Session::new(&client, &Google, &token, quota.as_deref());
    let mut results = json!({});
    if gmail {
        let mut found = timed(
            "gmail",
            gmail_search(&mut session, query.unwrap(), max, ids_only, false),
        )
        .await;
        if group {
            group_threads(&mut found)
        }
        results["gmail"] = found;
    }
    if let Some(scope) = scope {
        results["calendar"] = timed("calendar", scope.run(&mut session, query, max, busy)).await;
    }
    for file in plans {
        results[file.service()] = timed(file.service(), file.run(&mut session)).await;
    }
    let report = summarize(results)?;
    println!("{report:#}");
    Ok(())
}

fn summarize(results: Value) -> Result<Value, GwsError> {
    let statuses: Vec<_> = results
        .as_object()
        .unwrap()
        .values()
        .map(|v| v["status"].as_str().unwrap())
        .collect();
    let status = if statuses.iter().all(|s| *s == "blocked") {
        "blocked"
    } else if statuses.contains(&"partial") || statuses.contains(&"blocked") {
        "partial"
    } else if statuses.contains(&"truncated") {
        "truncated"
    } else {
        "complete"
    };
    let report = json!({"status":status,"services":results});
    if report["status"] != "complete" {
        return Err(GwsError::Other(IncompleteRead(report).into()));
    }
    Ok(report)
}

fn group_threads(report: &mut Value) {
    let mut groups: Vec<Value> = vec![];
    let mut indices = HashMap::new();
    let messages = report.as_object_mut().unwrap().remove("messages").unwrap();
    for message in messages.as_array().unwrap() {
        let id = message["threadId"].as_str().unwrap();
        let index = *indices.entry(id).or_insert_with(|| {
            groups.push(json!({"threadId":id,"messages":[]}));
            groups.len() - 1
        });
        groups[index]["messages"]
            .as_array_mut()
            .unwrap()
            .push(message.clone());
    }
    report["threads"] = Value::Array(groups);
}

fn safe_id(value: &Value) -> Result<&str, &'static str> {
    value
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
        .ok_or(MALFORMED)
}

#[derive(Default)]
struct Matches {
    messages: Vec<Value>,
    estimate: Option<u64>,
    truncated: bool,
    errors: Vec<Value>,
}

async fn list_messages(
    session: &mut Session<'_, impl Transport>,
    query: &str,
    max: usize,
    found: &mut Matches,
) -> Result<(), &'static str> {
    let mut cursors = HashSet::new();
    let mut ids = HashSet::new();
    let mut cursor = None;
    loop {
        let remaining = max - found.messages.len();
        let mut request = session.client.get(MESSAGES).query(&[
            ("q", query),
            ("maxResults", &remaining.min(500).to_string()),
            (
                "fields",
                "messages(id,threadId),nextPageToken,resultSizeEstimate",
            ),
        ]);
        if let Some(token) = cursor {
            request = request.query(&[("pageToken", token)]);
        }
        let page = session.get(request).await?;
        if !page.is_object() || page.get("error").is_some() {
            return Err(MALFORMED);
        }
        if let Some(estimate) = page.get("resultSizeEstimate") {
            found
                .estimate
                .get_or_insert(estimate.as_u64().ok_or(MALFORMED)?);
        }
        if let Some(items) = page.get("messages") {
            for item in items.as_array().ok_or(MALFORMED)? {
                if found.messages.len() == max {
                    found.truncated = true;
                    break;
                }
                match (safe_id(&item["id"]), safe_id(&item["threadId"])) {
                    (Ok(id), Ok(thread)) if ids.insert(id.to_owned()) => {
                        found.messages.push(json!({"id":id,"threadId":thread}))
                    }
                    _ => found
                        .errors
                        .push(json!({"stage":"list","reason":"invalid or duplicate message"})),
                }
            }
        } else if page.get("nextPageToken").is_none() && page["resultSizeEstimate"] != 0 {
            return Err(MALFORMED);
        }
        let Some(next) = page.get("nextPageToken") else {
            return Ok(());
        };
        let next = next
            .as_str()
            .filter(|s| !s.trim().is_empty() && !s.contains(char::is_control))
            .ok_or(MALFORMED)?;
        if !cursors.insert(next.to_owned()) {
            return Err("repeated page token");
        }
        if found.messages.len() == max {
            found.truncated = true;
            return Ok(());
        }
        cursor = Some(next.to_owned());
    }
}

fn metadata(item: &Value, response: Value, labels: bool) -> Response {
    if response.get("error").is_some()
        || response["id"] != item["id"]
        || response["threadId"] != item["threadId"]
    {
        return Err(MALFORMED);
    }
    let mut result =
        json!({"id":item["id"],"threadId":item["threadId"],"from":"","subject":"","date":""});
    let payload = response["payload"].as_object().ok_or(MALFORMED)?;
    if let Some(headers) = payload.get("headers") {
        for header in headers.as_array().ok_or(MALFORMED)? {
            let name = header["name"]
                .as_str()
                .ok_or(MALFORMED)?
                .to_ascii_lowercase();
            if matches!(name.as_str(), "from" | "subject" | "date") {
                result[name] = json!(header["value"].as_str().ok_or(MALFORMED)?);
            }
        }
    }
    if labels {
        let values = response.get("labelIds").cloned().unwrap_or(json!([]));
        if !values
            .as_array()
            .is_some_and(|v| v.iter().all(Value::is_string))
        {
            return Err(MALFORMED);
        }
        result["labels"] = values;
    }
    Ok(result)
}

pub(super) async fn gmail_search(
    session: &mut Session<'_, impl Transport>,
    query: &str,
    max: usize,
    ids_only: bool,
    labels: bool,
) -> Value {
    let mut found = Matches::default();
    if let Err(reason) = timed("gmail_list", list_messages(session, query, max, &mut found)).await {
        if reason == MALFORMED {
            session.stop_reason = Some(reason);
        }
        found.errors.push(json!({"stage":"list","reason":reason}));
    }
    if !ids_only {
        timed("gmail_metadata", async {
            for chunk in found.messages.chunks_mut(batch::BATCH_SIZE) {
                let responses = session
                    .batch_pages(BATCH, chunk.len(), |s, index| {
                        let id = validate::encode_path_segment(safe_id(&chunk[index]["id"])?);
                        let fields = if labels {
                            "id,threadId,payload(headers),labelIds"
                        } else {
                            "id,threadId,payload(headers)"
                        };
                        Ok(s.client.get(format!("{MESSAGES}/{id}")).query(&[
                            ("format", "metadata"),
                            ("metadataHeaders", "From"),
                            ("metadataHeaders", "Subject"),
                            ("metadataHeaders", "Date"),
                            ("fields", fields),
                        ]))
                    })
                    .await;
                for (message, response) in chunk.iter_mut().zip(responses) {
                    match response.and_then(|value| metadata(message, value, labels)) {
                        Ok(entry) => *message = entry,
                        Err(reason) => {
                            if reason == MALFORMED {
                                session.stop_reason.get_or_insert(reason);
                            }
                            found.errors.push(
                                json!({"stage":"metadata","id":message["id"],"reason":reason}),
                            );
                            message["error"] = json!(reason);
                        }
                    }
                }
                if let Some(reason) = session.batch_error.take() {
                    found.errors.push(json!({"stage":"batch","reason":reason}));
                }
            }
        })
        .await;
    }
    let status = if !found.errors.is_empty() {
        if found.messages.iter().any(|m| m.get("error").is_none()) {
            "partial"
        } else {
            "blocked"
        }
    } else if found.truncated {
        "truncated"
    } else {
        "complete"
    };
    json!({"status":status,"truncated":found.truncated,"messages":found.messages,"errors":found.errors,"resultSizeEstimate":found.estimate.unwrap_or(found.messages.len() as u64)})
}

#[cfg(test)]
mod tests {
    use super::*;
    mod file_tests;
    use reqwest::RequestBuilder;
    use std::{collections::VecDeque, sync::Mutex};
    struct Mock {
        pages: Mutex<VecDeque<Response>>,
        batches: Mutex<VecDeque<Vec<u8>>>,
        requests: Mutex<Vec<reqwest::Request>>,
    }
    impl Mock {
        fn new(pages: Vec<Response>, batches: Vec<Vec<u8>>) -> Self {
            Self {
                pages: Mutex::new(pages.into()),
                batches: Mutex::new(batches.into()),
                requests: Mutex::new(Vec::new()),
            }
        }
        fn record(&self, request: RequestBuilder) {
            let request = request.build().unwrap();
            assert_eq!(request.headers()["authorization"], "Bearer synthetic");
            self.requests.lock().unwrap().push(request);
        }
    }
    impl Transport for Mock {
        async fn send(&self, request: RequestBuilder, retry: bool) -> Response {
            assert!(retry);
            self.record(request);
            self.pages.lock().unwrap().pop_front().unwrap()
        }
        async fn batch(&self, request: RequestBuilder) -> batch::Envelope {
            self.record(request);
            Ok((
                "multipart/mixed; boundary=test".into(),
                self.batches.lock().unwrap().pop_front().unwrap(),
            ))
        }
    }
    fn reply(parts: &[(usize, u16, &str)]) -> Vec<u8> {
        let mut response = String::new();
        for (index, status, id) in parts {
            let body = json!({"id":id,"threadId":"t","payload":{"headers":[{"name":"SUBJECT","value":id}]},"labelIds":["INBOX"]});
            response.push_str(&format!("--test\r\nContent-Type: application/http\r\nContent-ID: <response-item-{index}>\r\n\r\nHTTP/1.1 {status} Status\r\n\r\n{body}\r\n"));
        }
        response.push_str("--test--\r\n");
        response.into_bytes()
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn verification_precedes_paged_search_and_correlated_metadata() {
        let _token = auth::tests::EnvVarGuard::set("GOOGLE_WORKSPACE_CLI_TOKEN", "synthetic");
        let client = read_client(None).unwrap();
        let account = "reader@example.invalid";
        let identity = json!({"email":account,"email_verified":true});
        let mock = Mock::new(vec![Ok(identity.clone())], vec![]);
        assert!(
            verified_token(&client, &mock, "other@example.invalid", true)
                .await
                .is_err()
        );
        assert_eq!(mock.requests.lock().unwrap().len(), 1);
        let mock = Mock::new(
            vec![
                Ok(identity),
                Ok(json!({"messages":[{"id":"a","threadId":"t"}],"nextPageToken":"next"})),
                Ok(json!({"messages":[{"id":"b","threadId":"t"}]})),
            ],
            vec![reply(&[(1, 200, "b"), (0, 200, "a")])],
        );
        let token = verified_token(&client, &mock, account, true).await.unwrap();
        let mut session = Session::new(&client, &mock, &token, Some("example"));
        let mut result = gmail_search(&mut session, "a & b", 2, false, true).await;
        assert_eq!(result["status"], "complete");
        assert_eq!(result["messages"][0]["subject"], "a");
        assert_eq!(result["messages"][1]["labels"][0], "INBOX");
        group_threads(&mut result);
        assert_eq!(result["threads"][0]["messages"][1]["id"], "b");
        let requests = mock.requests.lock().unwrap();
        assert_eq!(requests.len(), 4);
        assert_eq!(requests[0].url().as_str(), USERINFO);
        assert!(requests[0].headers().get("x-goog-user-project").is_none());
        for req in &requests[1..] {
            assert_eq!(req.headers()["x-goog-user-project"], "example");
        }
        let pairs: HashMap<_, _> = requests[2].url().query_pairs().collect();
        assert_eq!(pairs["pageToken"], "next");
        assert_eq!(pairs["maxResults"], "1");
        assert_eq!(pairs["q"], "a & b");
        assert_eq!(requests[3].url().as_str(), BATCH);
        let body = std::str::from_utf8(requests[3].body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(body.matches("format=metadata").count(), 2);
        assert!(body.contains("metadataHeaders=From") && !body.contains("synthetic"));
    }

    #[tokio::test]
    async fn ids_only_distinguishes_empty_truncated_and_incomplete() {
        let client = read_client(None).unwrap();
        let page = json!({"messages":[{"id":"a","threadId":"t"}],"nextPageToken":"next"});
        for (pages, max, status) in [
            (vec![Ok(json!({"resultSizeEstimate":0}))], 20, "complete"),
            (vec![Ok(json!({}))], 20, "blocked"),
            (vec![Ok(page.clone())], 1, "truncated"),
            (vec![Ok(page.clone()), Err(REJECTED)], 20, "partial"),
            (vec![Ok(page.clone()), Ok(page.clone())], 20, "partial"),
            (
                vec![Ok(json!({"messages":[{"id":"../bad","threadId":"t"}]}))],
                20,
                "blocked",
            ),
        ] {
            let mock = Mock::new(pages, vec![]);
            let mut session = Session::new(&client, &mock, "synthetic", None);
            let result = gmail_search(&mut session, "query", max, true, false).await;
            assert_eq!(result["status"], status);
            assert_eq!(result["truncated"], status == "truncated");
        }
    }

    #[tokio::test]
    async fn rejection_blocks_followup_search() {
        let client = read_client(None).unwrap();
        let mock = Mock::new(vec![Err(REJECTED)], vec![]);
        let mut session = Session::new(&client, &mock, "synthetic", None);
        for _ in 0..2 {
            let result = gmail_search(&mut session, "query", 1, true, false).await;
            assert_eq!(result["status"], "blocked");
        }
        assert_eq!(mock.requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn uncertain_batch_stops_later_chunks_and_retains_valid_parts() {
        let client = read_client(None).unwrap();
        let messages: Vec<_> = (0..51)
            .map(|id| json!({"id":id.to_string(),"threadId":"t"}))
            .collect();
        let mock = Mock::new(
            vec![Ok(json!({"messages":messages}))],
            vec![reply(&[
                (0, 200, "0"),
                (1, 401, "1"),
                (2, 429, "2"),
                (51, 200, "unknown"),
            ])],
        );
        let mut session = Session::new(&client, &mock, "synthetic", None);
        let result = gmail_search(&mut session, "query", 51, false, false).await;
        assert_eq!(result["status"], "partial");
        assert_eq!(result["messages"][0]["subject"], "0");
        assert_eq!(result["messages"][50]["error"], REJECTED);
        assert_eq!(
            result["errors"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|error| error["stage"] == "batch")
                .count(),
            1
        );
        assert!(session.batch_error.is_none());
        assert_eq!(mock.requests.lock().unwrap().len(), 2);
    }
    #[tokio::test]
    async fn preview_is_local_and_validates_options() {
        let doc = crate::discovery::RestDescription {
            name: "workflow".into(),
            ..Default::default()
        };
        let cli = crate::commands::build_cli(&doc);
        let base = [
            "gws",
            "+search",
            "--account",
            "reader@example.invalid",
            "--services",
            "gmail",
            "--query",
            "test",
            "--dry-run",
        ];
        let parse = |extra: Vec<&str>| {
            cli.clone()
                .try_get_matches_from(base.into_iter().chain(extra))
        };
        for option in ["--request-timeout-secs", "--max"] {
            assert!(parse(vec![option, "0"]).is_err());
        }
        let args = parse(vec!["--non-interactive", "--request-timeout-secs", "2"]).unwrap();
        let args = args.subcommand_matches("+search").unwrap();
        handle(args, &SanitizeConfig::default()).await.unwrap();
        assert!(handle(
            args,
            &SanitizeConfig {
                template: Some("test".into()),
                ..Default::default()
            }
        )
        .await
        .is_err());
    }
}
