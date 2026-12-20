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

//! A single verified user session for an entire open Tasks read.

use super::{modelarmor::SanitizeConfig, Helper};
use crate::{auth, client, discovery::RestDescription, error::GwsError, validate};
use clap::{Arg, ArgMatches, Command};
use reqwest::{Client, RequestBuilder};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    pin::Pin,
};

mod batch;

pub(crate) async fn timed<F: Future>(stage: &'static str, operation: F) -> F::Output {
    let start = std::time::Instant::now();
    let result = operation.await;
    log_timing(stage, start.elapsed());
    result
}

pub(crate) fn log_timing(stage: &'static str, elapsed: std::time::Duration) {
    tracing::debug!(target: "gws::tasks::timing", "tasks_timing stage={} elapsed_ms={}", stage, elapsed.as_millis());
}

const USERINFO: &str = "https://openidconnect.googleapis.com/v1/userinfo";
const TASKS: &str = "https://tasks.googleapis.com/tasks/v1";
const RATE_LIMITED: &str = "rate limited";
const REJECTED: &str = "access token rejected";
const MALFORMED: &str = "malformed response";

pub struct TasksHelper;

#[derive(Debug, thiserror::Error)]
#[error("Incomplete Tasks read")]
struct IncompleteRead(Value);

pub(crate) fn incomplete_report(error: &GwsError) -> Option<(&Value, i32)> {
    let GwsError::Other(cause) = error else {
        return None;
    };
    cause
        .downcast_ref::<IncompleteRead>()
        .map(|report| (&report.0, GwsError::EXIT_CODE_API))
}

impl Helper for TasksHelper {
    fn inject_commands(&self, cmd: Command, _: &RestDescription) -> Command {
        cmd.subcommand(
            Command::new("+open")
                .about("Read open tasks for a verified account as JSON")
                .arg(
                    Arg::new("account")
                        .long("account")
                        .value_name("EMAIL")
                        .required(true)
                        .help("Expected verified Google email address"),
                )
                .arg(
                    Arg::new("list")
                        .long("list")
                        .value_name("ID")
                        .help("Read only this task list, skipping list discovery"),
                ),
        )
    }

    fn handle<'a>(
        &'a self,
        _: &'a RestDescription,
        matches: &'a ArgMatches,
        sanitize: &'a SanitizeConfig,
    ) -> Pin<Box<dyn Future<Output = Result<bool, GwsError>> + Send + 'a>> {
        Box::pin(async move {
            let Some(args) = matches.subcommand_matches("+open") else {
                return Ok(false);
            };
            let account = args.get_one::<String>("account").expect("required");
            let list = args.get_one::<String>("list").map(String::as_str);
            if !valid_account(account) || list.is_some_and(|id| !valid_id(id)) {
                return Err(GwsError::Validation(
                    "Provide a valid --account email and a single task list ID for --list.".into(),
                ));
            }
            if sanitize.template.is_some()
                || args
                    .get_one::<String>("format")
                    .is_some_and(|f| f != "json")
            {
                return Err(GwsError::Validation(
                    "tasks +open requires JSON and does not support Model Armor.".into(),
                ));
            }
            if args.get_flag("dry-run") {
                let mut requests = vec![json!(USERINFO)];
                if list.is_none() {
                    requests.push(json!(format!("{TASKS}/users/@me/lists?maxResults=1000")));
                }
                requests.push(json!(format!(
                    "{TASKS}/lists/{}/tasks?maxResults=100&showAssigned=true&showCompleted=false",
                    list.map(validate::encode_path_segment)
                        .unwrap_or_else(|| "{listId}".into())
                )));
                let mut plan =
                    json!({"dry_run":true,"method":"GET","requests":requests,"allPages":true});
                if list.is_none() {
                    plan["batch"] = json!({"method":"POST","url":batch::BATCH,
                        "minimumLists":2,"maxParts":batch::BATCH_SIZE,
                        "firstPageGet":requests.last(),"continuationMethod":"GET"});
                }
                println!("{plan}");
                return Ok(true);
            }
            let client = client::client_builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|_| {
                    GwsError::Auth("Tasks read blocked. Cannot initialize HTTP client.".into())
                })?;
            let report = read(&client, &Google, account, list).await?;
            if report["status"] != "complete" {
                return Err(GwsError::Other(IncompleteRead(report).into()));
            }
            println!("{report:#}");
            Ok(true)
        })
    }
}

fn valid_account(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..")
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".!#$%&'*+-/=?^_`{|}~".contains(&b))
        && domain.contains('.')
        && domain.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn valid_id(id: &str) -> bool {
    validate::validate_resource_name(id).is_ok()
        && id != "."
        && !id.contains(['/', '\\'])
        && !id.contains(char::is_whitespace)
}

type Response = Result<Value, &'static str>;

// Tests inspect the actual request builders, without configurable endpoint overrides.
trait Transport: Sync {
    fn send(&self, request: RequestBuilder, retry: bool) -> impl Future<Output = Response> + Send;
    fn batch(&self, request: RequestBuilder) -> impl Future<Output = batch::Envelope> + Send;
}

struct Google;

impl Transport for Google {
    async fn batch(&self, request: RequestBuilder) -> batch::Envelope {
        let request = request.try_clone().ok_or("invalid request")?;
        let response = client::send_with_retry(|| request.try_clone().expect("buffered batch"))
            .await
            .map_err(|_| "request failed")?;
        batch::check_envelope_status(response.status().as_u16())?;
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .ok_or(MALFORMED)?
            .to_owned();
        Ok((
            content_type,
            response.bytes().await.map_err(|_| MALFORMED)?.to_vec(),
        ))
    }

    async fn send(&self, request: RequestBuilder, retry: bool) -> Response {
        let response = if retry {
            // A malformed authorization header can leave an unusable builder.
            let request = request.try_clone().ok_or("invalid request")?;
            client::send_with_retry(|| request.try_clone().expect("cloneable GET")).await
        } else {
            request.send().await
        }
        .map_err(|_| "request failed")?;
        check_status(response.status().as_u16())?;
        response.json().await.map_err(|_| MALFORMED)
    }
}

fn check_status(status: u16) -> Result<(), &'static str> {
    match status {
        200 => Ok(()),
        401 => Err(REJECTED),
        403 => Err("access denied"),
        404 => Err("list not found"),
        429 => Err(RATE_LIMITED),
        _ => Err("unexpected HTTP status"),
    }
}

async fn read(
    client: &Client,
    transport: &impl Transport,
    account: &str,
    list: Option<&str>,
) -> Result<Value, GwsError> {
    let token = auth::read_only_token(client, |request| async {
        transport.send(request, false).await.ok()
    })
    .await?;
    if !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(GwsError::Auth(
            "Tasks read blocked. Invalid access token.".into(),
        ));
    }
    let identity = timed(
        "userinfo",
        transport.send(client.get(USERINFO).bearer_auth(&token), true),
    )
    .await
    .map_err(|_| {
        GwsError::Auth(
            "Tasks read blocked. Cannot verify identity. Check token validity and email scope."
                .into(),
        )
    })?;
    if identity["email_verified"] != true
        || !identity["email"]
            .as_str()
            .is_some_and(|email| email.eq_ignore_ascii_case(account))
    {
        return Err(GwsError::Auth(
            "Tasks read blocked. Verified email missing or does not match --account.".into(),
        ));
    }
    let quota_project = auth::get_quota_project();
    let mut session = Session {
        client,
        transport,
        token: &token,
        quota_project: quota_project.as_deref(),
        stop_reason: None,
        batch_error: None,
    };
    let mut lists = Vec::new();
    let discovery_error = if let Some(id) = list {
        lists.push(json!({"id":id}));
        None
    } else {
        timed("list_discovery", session.pages(None, None, &mut lists))
            .await
            .err()
    };
    timed("task_fetch", session.read_lists(&mut lists)).await;
    let complete = discovery_error.is_none()
        && session.batch_error.is_none()
        && lists.iter().all(|entry| entry["status"] == "complete");
    let readable = lists.iter().any(|entry| entry.get("tasks").is_some());
    let status = if complete {
        "complete"
    } else if readable {
        "partial"
    } else {
        "blocked"
    };
    let mut report = json!({"status":status,"lists":lists});
    if let Some(reason) = discovery_error {
        report["discoveryError"] = json!(reason);
    }
    if let Some(reason) = session.batch_error {
        report["batchError"] = json!(reason);
    }
    Ok(report)
}

struct Session<'a, T> {
    client: &'a Client,
    transport: &'a T,
    token: &'a str,
    quota_project: Option<&'a str>,
    stop_reason: Option<&'static str>,
    batch_error: Option<&'static str>,
}

impl<T: Transport> Session<'_, T> {
    fn authorize(&self, request: RequestBuilder) -> RequestBuilder {
        let mut request = request.bearer_auth(self.token);
        if let Some(project) = self.quota_project {
            request = request.header("x-goog-user-project", project);
        }
        request
    }

    fn page_request(&self, list: Option<&str>) -> RequestBuilder {
        match list {
            Some(id) => self
                .client
                .get(format!(
                    "{TASKS}/lists/{}/tasks",
                    validate::encode_path_segment(id)
                ))
                .query(&[
                    ("maxResults", "100"),
                    ("showAssigned", "true"),
                    ("showCompleted", "false"),
                ]),
            None => self
                .client
                .get(format!("{TASKS}/users/@me/lists"))
                .query(&[("maxResults", "1000")]),
        }
    }

    async fn read_list(&mut self, entry: &mut Value, first: Option<Response>) {
        let mut tasks = Vec::new();
        let result = self.pages(entry["id"].as_str(), first, &mut tasks).await;
        if let Err(reason) = result {
            entry["status"] = json!(if tasks.is_empty() {
                "unread"
            } else {
                "partial"
            });
            entry["reason"] = json!(reason);
        } else {
            entry["status"] = json!("complete");
        }
        if result.is_ok() || !tasks.is_empty() {
            entry["tasks"] = Value::Array(tasks);
        }
    }

    async fn pages(
        &mut self,
        list: Option<&str>,
        mut first: Option<Response>,
        output: &mut Vec<Value>,
    ) -> Result<(), &'static str> {
        let kind = if list.is_some() {
            "tasks#tasks"
        } else {
            "tasks#taskLists"
        };
        let mut seen = HashSet::new();
        let mut ids = HashMap::new();
        let mut item_error = None;
        let mut page = None;
        loop {
            let mut body = if let Some(response) = first.take() {
                response?
            } else {
                if let Some(reason) = self.stop_reason {
                    return Err(reason);
                }
                let mut request = self.authorize(self.page_request(list));
                if let Some(cursor) = page {
                    request = request.query(&[("pageToken", cursor)]);
                }
                let response = self.transport.send(request, true).await;
                if matches!(response, Err(REJECTED)) {
                    self.stop_reason = Some(REJECTED);
                }
                response?
            };
            if body["kind"] != kind || body.get("error").is_some() {
                return Err(MALFORMED);
            }
            if let Some(items) = body.get_mut("items") {
                for item in items.as_array_mut().ok_or(MALFORMED)? {
                    if let Err(reason) = collect_item(item, list.is_some(), &mut ids, output) {
                        // Keep scanning valid siblings and pages. A later request failure
                        // (especially a rejected token) takes precedence over this error.
                        item_error.get_or_insert(reason);
                    }
                }
            }
            let Some(next) = body.get("nextPageToken") else {
                return item_error.map_or(Ok(()), Err);
            };
            let next = next
                .as_str()
                .filter(|s| !s.trim().is_empty() && !s.contains(char::is_control))
                .ok_or(MALFORMED)?;
            if !seen.insert(next.to_owned()) {
                return Err("repeated page token");
            }
            page = Some(next.to_owned());
        }
    }
}

fn collect_item(
    item: &mut Value,
    is_task: bool,
    ids: &mut HashMap<String, usize>,
    output: &mut Vec<Value>,
) -> Result<(), &'static str> {
    let id = item["id"]
        .as_str()
        .filter(|id| valid_id(id))
        .ok_or(MALFORMED)?;
    let title = item["title"].as_str();
    if is_task
        && (title.is_none()
            || !matches!(item["status"].as_str(), Some("needsAction" | "completed"))
            || ["deleted", "hidden"]
                .iter()
                .any(|key| item.get(key).is_some_and(|v| !v.is_boolean())))
    {
        return Err(MALFORMED);
    }
    if let Some(&index) = ids.get(id) {
        // A later entry can supply a missing list title without a second read.
        if !is_task && output[index].get("title").is_none() && title.is_some() {
            output[index]["title"] = json!(title);
        }
        return Err("duplicate item ID");
    }
    ids.insert(id.to_owned(), output.len());
    if !is_task {
        // An unusable title makes discovery incomplete, but the ID is readable.
        let Some(title) = title else {
            output.push(json!({"id":id}));
            return Err(MALFORMED);
        };
        output.push(json!({"id":id,"title":title}));
    } else if item["status"] == "needsAction" && item["deleted"] != true && item["hidden"] != true {
        output.push(item.take());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{auth::tests::EnvVarGuard, commands, credential_store};
    use std::{collections::VecDeque, fs, sync::Mutex};

    const ACCOUNT: &str = "reader@example.invalid";
    const TOKEN: &str = "GOOGLE_WORKSPACE_CLI_TOKEN";

    fn identity() -> Response {
        Ok(json!({"email":"READER@example.invalid","email_verified":true}))
    }

    struct Mock {
        responses: Mutex<VecDeque<Response>>,
        urls: Mutex<Vec<String>>,
        extra_part: bool,
    }

    impl Mock {
        fn new(responses: Vec<Response>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                urls: Mutex::default(),
                extra_part: false,
            }
        }
    }

    impl Transport for Mock {
        async fn batch(&self, request: RequestBuilder) -> batch::Envelope {
            let req = request.build().unwrap();
            assert_eq!(req.headers()["authorization"], "Bearer synthetic");
            assert_eq!(req.headers()["x-goog-user-project"], "synthetic-project");
            self.urls.lock().unwrap().push(req.url().to_string());
            let body = std::str::from_utf8(req.body().unwrap().as_bytes().unwrap()).unwrap();
            let mut responses = self.responses.lock().unwrap();
            let mut parts = String::new();
            for index in 0..body.matches("GET /tasks/v1/lists/").count() {
                let (status, data) = match responses.pop_front().expect("unexpected part") {
                    Ok(data) => (200, data),
                    Err(REJECTED) => (401, Value::Null),
                    Err("access denied") => (403, Value::Null),
                    Err(reason) => panic!("unexpected part error: {reason}"),
                };
                parts.push_str(&format!("--test\r\nContent-Type: application/http\r\nContent-ID: <response-item-{index}>\r\n\r\nHTTP/1.1 {status} Status\r\n\r\n{data}\r\n"));
            }
            if self.extra_part {
                parts.push_str("--test\r\ninvalid part\r\n");
            }
            parts.push_str("--test--\r\n");
            Ok(("multipart/mixed; boundary=test".into(), parts.into_bytes()))
        }

        async fn send(&self, request: RequestBuilder, retry: bool) -> Response {
            let req = request.build().unwrap();
            if req.url().as_str().starts_with(TASKS) {
                assert_eq!(req.headers()["x-goog-user-project"], "synthetic-project");
            } else {
                assert!(!req.headers().contains_key("x-goog-user-project"));
            }
            if retry {
                assert_eq!(req.method(), "GET");
                assert_eq!(req.headers()["authorization"], "Bearer synthetic");
            } else {
                assert_eq!(req.method(), "POST");
                assert_eq!(req.url().as_str(), "https://oauth2.googleapis.com/token");
            }
            self.urls.lock().unwrap().push(req.url().to_string());
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected API call")
        }
    }

    #[tokio::test]
    async fn dispatch_and_validation() {
        let doc: RestDescription = serde_json::from_value(json!({
            "name":"tasks","version":"v1","rootUrl":"https://tasks.googleapis.com/",
            "resources":{"tasks":{"methods":{"list":{"httpMethod":"GET","path":"lists/{id}/tasks"}}}}
        })).unwrap();
        let cli = commands::build_cli(&doc);
        let parse = |args: &[&str]| cli.clone().try_get_matches_from(args).unwrap();
        let raw = parse(&["gws", "tasks", "list"]);
        let config = SanitizeConfig::default();
        assert!(!TasksHelper.handle(&doc, &raw, &config).await.unwrap());
        assert!(cli.clone().try_get_matches_from(["gws", "+open"]).is_err());
        for args in [
            vec!["gws", "+open", "--account", "a@b@example.invalid"],
            vec!["gws", "+open", "--account", "x@.example.invalid"],
            vec!["gws", "+open", "--account", ACCOUNT, "--list", "../x"],
            vec!["gws", "+open", "--account", ACCOUNT, "--list", "x?bad"],
            vec!["gws", "+open", "--account", ACCOUNT, "--format", "table"],
        ] {
            assert!(matches!(
                TasksHelper.handle(&doc, &parse(&args), &config).await,
                Err(GwsError::Validation(_))
            ));
        }
        let dry = parse(&["gws", "+open", "--account", ACCOUNT, "--dry-run"]);
        assert!(TasksHelper.handle(&doc, &dry, &config).await.unwrap());
        let sanitize = SanitizeConfig {
            template: Some("template".into()),
            ..Default::default()
        };
        assert!(TasksHelper.handle(&doc, &dry, &sanitize).await.is_err());
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn requires_verified_email_before_any_tasks_request() {
        let _quota = EnvVarGuard::set("GOOGLE_WORKSPACE_PROJECT_ID", "synthetic-project");
        let _token = EnvVarGuard::set(TOKEN, "synthetic");
        let client = Client::new();
        for response in [
            Err("expired"),
            Ok(json!({})),
            Ok(json!({"email":ACCOUNT,"email_verified":false})),
            Ok(json!({"email":ACCOUNT,"email_verified":"true"})),
            Ok(json!({"email":"reader+alias@example.invalid","email_verified":true})),
        ] {
            let mock = Mock::new(vec![response]);
            let err = read(&client, &mock, ACCOUNT, Some("A")).await.unwrap_err();
            assert_eq!(err.exit_code(), 2);
            assert_eq!(*mock.urls.lock().unwrap(), [USERINFO]);
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn follows_both_cursors_and_keeps_open_assigned_tasks() {
        let _quota = EnvVarGuard::set("GOOGLE_WORKSPACE_PROJECT_ID", "synthetic-project");
        let _token = EnvVarGuard::set(TOKEN, "synthetic");
        let mock = Mock::new(vec![
            identity(),
            Ok(
                json!({"kind":"tasks#taskLists","items":[{"id":"A=","title":"Work"}],"nextPageToken":"a+b"}),
            ),
            Ok(json!({"kind":"tasks#taskLists","items":[{"id":"B","title":"Later"}]})),
            Ok(json!({"kind":"tasks#tasks","items":[
                {"id":"1","title":"Done","status":"completed"},
                {"id":"2","title":"Deleted","status":"needsAction","deleted":true},
                {"id":"3","title":"Hidden","status":"needsAction","hidden":true}
            ],"nextPageToken":"a&b"})),
            Ok(json!({"kind":"tasks#tasks"})),
            Ok(
                json!({"kind":"tasks#tasks","items":[{"id":"4","title":"Open","status":"needsAction","assignmentInfo":{}}]}),
            ),
        ]);
        let report = read(&Client::new(), &mock, ACCOUNT, None).await.unwrap();
        assert_eq!(report["status"], "complete");
        let lists = &report["lists"];
        assert_eq!(lists[0]["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(lists[0]["tasks"][0]["id"], "4");
        assert_eq!(lists[1]["tasks"], json!([]));
        assert_eq!(*mock.urls.lock().unwrap(), [
            USERINFO.to_string(),
            format!("{TASKS}/users/@me/lists?maxResults=1000"),
            format!("{TASKS}/users/@me/lists?maxResults=1000&pageToken=a%2Bb"),
            batch::BATCH.to_string(),
            format!("{TASKS}/lists/A%3D/tasks?maxResults=100&showAssigned=true&showCompleted=false&pageToken=a%26b"),
        ]);
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn extra_unassigned_part_prevents_complete_report() {
        let _quota = EnvVarGuard::set("GOOGLE_WORKSPACE_PROJECT_ID", "synthetic-project");
        let _token = EnvVarGuard::set(TOKEN, "synthetic");
        let mut mock = Mock::new(vec![
            identity(),
            Ok(
                json!({"kind":"tasks#taskLists","items":[{"id":"A","title":"One"},{"id":"B","title":"Two"}]}),
            ),
            Ok(json!({"kind":"tasks#tasks"})),
            Ok(json!({"kind":"tasks#tasks"})),
        ]);
        mock.extra_part = true;
        let report = read(&Client::new(), &mock, ACCOUNT, None).await.unwrap();
        assert_eq!(report["status"], "partial");
        assert_eq!(report["batchError"], MALFORMED);
        for list in report["lists"].as_array().unwrap() {
            assert_eq!(list["status"], "complete");
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn scoped_read_only_requests_the_selected_lists_pages() {
        let _quota = EnvVarGuard::set("GOOGLE_WORKSPACE_PROJECT_ID", "synthetic-project");
        let _token = EnvVarGuard::set(TOKEN, "synthetic");
        let mock = Mock::new(vec![
            identity(),
            Ok(json!({"kind":"tasks#tasks","nextPageToken":"a&b"})),
            Ok(
                json!({"kind":"tasks#tasks","items":[{"id":"T","title":"Task","status":"needsAction"}]}),
            ),
        ]);
        let report = read(&Client::new(), &mock, ACCOUNT, Some("A="))
            .await
            .unwrap();
        assert_eq!(report["status"], "complete");
        assert_eq!(report["lists"][0]["tasks"][0]["id"], "T");
        let first = format!(
            "{TASKS}/lists/A%3D/tasks?maxResults=100&showAssigned=true&showCompleted=false"
        );
        assert_eq!(
            *mock.urls.lock().unwrap(),
            [
                USERINFO.to_string(),
                first.clone(),
                format!("{first}&pageToken=a%26b")
            ]
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn single_discovered_list_uses_get() {
        let _quota = EnvVarGuard::set("GOOGLE_WORKSPACE_PROJECT_ID", "synthetic-project");
        let _token = EnvVarGuard::set(TOKEN, "synthetic");
        let mock = Mock::new(vec![
            identity(),
            Ok(json!({"kind":"tasks#taskLists","items":[{"id":"A","title":"Work"}]})),
            Ok(json!({"kind":"tasks#tasks"})),
        ]);
        let report = read(&Client::new(), &mock, ACCOUNT, None).await.unwrap();
        assert_eq!(report["status"], "complete");
        assert!(mock.urls.lock().unwrap()[2].starts_with(&format!("{TASKS}/lists/A/tasks?")));
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn invalid_pages_do_not_establish_empty_results() {
        let _quota = EnvVarGuard::set("GOOGLE_WORKSPACE_PROJECT_ID", "synthetic-project");
        let _token = EnvVarGuard::set(TOKEN, "synthetic");
        let client = Client::new();
        for page in [
            json!({}),
            json!({"kind":"tasks#taskLists"}),
            json!({"kind":"tasks#tasks","items":null}),
            json!({"kind":"tasks#tasks","items":{}}),
            json!({"kind":"tasks#tasks","nextPageToken":null}),
            json!({"kind":"tasks#tasks","items":[{"title":"Missing ID","status":"needsAction"}]}),
            json!({"kind":"tasks#tasks","items":[{"id":"A","title":"Bad","status":"unknown"}]}),
            json!({"kind":"tasks#tasks","items":[{"id":"A","title":"Bad","status":"needsAction","hidden":1}]}),
        ] {
            let mock = Mock::new(vec![identity(), Ok(page)]);
            let result = read(&client, &mock, ACCOUNT, Some("A")).await.unwrap();
            assert_eq!(result["status"], "blocked");
            assert_eq!(result["lists"][0]["status"], "unread");
            assert!(result["lists"][0].get("tasks").is_none());
        }
        let mock = Mock::new(vec![
            identity(),
            Ok(json!({"kind":"tasks#taskLists","items":[{"id":"..","title":"Invalid"}]})),
        ]);
        let report = read(&client, &mock, ACCOUNT, None).await.unwrap();
        assert_eq!(report["discoveryError"], MALFORMED);
        let mock = Mock::new(vec![identity(), Ok(json!({"kind":"tasks#taskLists"}))]);
        let report = read(&client, &mock, ACCOUNT, None).await.unwrap();
        assert_eq!(report, json!({"status":"complete","lists":[]}));
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn rejected_token_stops_further_reads_and_duplicates_are_incomplete() {
        let client = Client::new();
        let _quota = EnvVarGuard::set("GOOGLE_WORKSPACE_PROJECT_ID", "synthetic-project");
        let _token = EnvVarGuard::set(TOKEN, "synthetic");
        let lists = json!({"kind":"tasks#taskLists","items":[{"id":"A","title":"First"},{"id":"B","title":"Next"}]});
        let mock = Mock::new(vec![
            identity(),
            Ok(lists.clone()),
            Err(REJECTED),
            Err(REJECTED),
        ]);
        let report = read(&client, &mock, ACCOUNT, None).await.unwrap();
        assert_eq!(report["status"], "blocked");
        assert_eq!(report["lists"][1]["status"], "unread");
        let mut first = lists.clone();
        first["nextPageToken"] = json!("next");
        let mock = Mock::new(vec![identity(), Ok(first.clone()), Err(REJECTED)]);
        let report = read(&client, &mock, ACCOUNT, None).await.unwrap();
        assert_eq!(report["discoveryError"], REJECTED);
        assert_eq!(report["lists"][0]["reason"], REJECTED);
        let mock = Mock::new(vec![
            identity(),
            Ok(first),
            Ok(lists),
            Err(REJECTED),
            Err(REJECTED),
        ]);
        let report = read(&client, &mock, ACCOUNT, None).await.unwrap();
        assert_eq!(report["discoveryError"], "duplicate item ID");
        let _bad = EnvVarGuard::set(TOKEN, "bad\nheader");
        let result = read(&client, &Mock::new(vec![]), ACCOUNT, None).await;
        assert!(matches!(result, Err(GwsError::Auth(_))));
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn malformed_title_keeps_known_list_in_the_report() {
        let _quota = EnvVarGuard::set("GOOGLE_WORKSPACE_PROJECT_ID", "synthetic-project");
        let _token = EnvVarGuard::set(TOKEN, "synthetic");
        let mock = Mock::new(vec![
            identity(),
            Ok(json!({"kind":"tasks#taskLists","items":[{"id":"A"},{"id":"B","title":42}]})),
            Ok(json!({"kind":"tasks#tasks"})),
            Err("access denied"),
        ]);
        let report = read(&Client::new(), &mock, ACCOUNT, None).await.unwrap();
        assert_eq!(
            report,
            json!({
                "status":"partial","discoveryError":MALFORMED,
                "lists":[
                    {"id":"A","status":"complete","tasks":[]},
                    {"id":"B","status":"unread","reason":"access denied"}
                ]
            })
        );
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn valid_siblings_and_later_pages_survive_invalid_and_duplicate_entries() {
        let _quota = EnvVarGuard::set("GOOGLE_WORKSPACE_PROJECT_ID", "synthetic-project");
        let _token = EnvVarGuard::set(TOKEN, "synthetic");
        let mock = Mock::new(vec![
            identity(),
            Ok(json!({"kind":"tasks#taskLists","items":[
                {"id":"A"}, {"id":"A","title":"Work"}, {"id":"A","title":"Duplicate"},
                {"id":"B","title":"Personal"}
            ],"nextPageToken":"more"})),
            Ok(json!({"kind":"tasks#taskLists","items":[{"id":"C","title":"Later"}]})),
            Ok(json!({"kind":"tasks#tasks","items":[
                {"id":"1","title":"Invalid","status":"unknown"},
                {"id":"1","title":"One","status":"needsAction"},
                {"id":"1","title":"Duplicate","status":"needsAction"},
                {"id":"2","title":"Two","status":"needsAction"}
            ],"nextPageToken":"more"})),
            Ok(json!({"kind":"tasks#tasks","items":[null],"nextPageToken":"more"})),
            Ok(json!({"kind":"tasks#tasks","nextPageToken":"blocked"})),
            Ok(
                json!({"kind":"tasks#tasks","items":[{"id":"3","title":"Three","status":"needsAction"}]}),
            ),
            Err(REJECTED),
        ]);
        let report = read(&Client::new(), &mock, ACCOUNT, None).await.unwrap();
        assert_eq!(report["status"], "partial");
        assert_eq!(report["discoveryError"], MALFORMED);
        let lists = report["lists"].as_array().unwrap();
        assert_eq!(lists.len(), 3);
        assert_eq!(lists[0]["title"], "Work");
        assert_eq!(lists[0]["status"], "partial");
        assert_eq!(lists[0]["reason"], MALFORMED);
        let tasks = lists[0]["tasks"].as_array().unwrap();
        assert_eq!(
            tasks
                .iter()
                .map(|t| t["title"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["One", "Two", "Three"]
        );
        assert_eq!(lists[1]["id"], "B");
        assert_eq!(lists[1]["reason"], REJECTED);
        assert_eq!(lists[2]["id"], "C");
        assert_eq!(lists[2]["reason"], REJECTED);
        assert!(mock.responses.lock().unwrap().is_empty());
    }

    #[test]
    fn only_ok_responses_are_parsed_as_task_data() {
        assert_eq!(check_status(200), Ok(()));
        assert_eq!(check_status(401), Err(REJECTED));
        assert_eq!(check_status(403), Err("access denied"));
        assert_eq!(check_status(404), Err("list not found"));
        assert_eq!(check_status(429), Err("rate limited"));
        for status in [204, 302, 500] {
            assert_eq!(check_status(status), Err("unexpected HTTP status"));
        }
    }

    #[test]
    fn incomplete_report_preserves_json_and_selects_api_exit_only_for_tasks() {
        let report = json!({"status":"partial","lists":[{"id":"A","status":"unread"}]});
        let error = GwsError::Other(IncompleteRead(report.clone()).into());
        assert_eq!(incomplete_report(&error), Some((&report, 1)));
        assert!(incomplete_report(&GwsError::Other(anyhow::anyhow!("unrelated"))).is_none());
        assert!(incomplete_report(&GwsError::Auth("blocked".into())).is_none());
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn refresh_and_incomplete_reads_preserve_profile() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let _guards = [
            EnvVarGuard::set("GOOGLE_WORKSPACE_PROJECT_ID", "synthetic-project"),
            EnvVarGuard::set("GOOGLE_WORKSPACE_CLI_CONFIG_DIR", &dir),
            EnvVarGuard::remove("GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE"),
            EnvVarGuard::remove(TOKEN),
        ];
        credential_store::write_test_credentials(&dir.join("credentials.enc"),br#"{"type":"authorized_user","client_id":"test","client_secret":"test","refresh_token":"test"}"#);
        for file in ["token_cache.json", "sa_token_cache.json"] {
            fs::write(dir.join(file), b"preserve").unwrap();
        }
        let snapshot = || {
            fs::read_dir(&dir)
                .unwrap()
                .map(|entry| {
                    let path = entry.unwrap().path();
                    (path.clone(), fs::read(path).unwrap())
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let before = snapshot();
        let client = Client::new();
        let refresh =
            Ok(json!({"access_token":"synthetic","token_type":"Bearer","expires_in":3600}));
        for responses in [
            vec![Err("failed refresh")],
            vec![Ok(json!({"token_type":"Bearer","expires_in":3600}))],
            vec![Ok(
                json!({"access_token":"synthetic","token_type":"Bearer","expires_in":0}),
            )],
            vec![
                refresh.clone(),
                Ok(json!({"email_verified":true,"email":"other@example.invalid"})),
            ],
        ] {
            assert!(matches!(
                read(&client, &Mock::new(responses), ACCOUNT, None).await,
                Err(GwsError::Auth(_))
            ));
            assert_eq!(snapshot(), before);
        }
        let mock = Mock::new(vec![
            refresh,
            identity(),
            Ok(
                json!({"kind":"tasks#taskLists","items":[{"id":"A","title":"First"},{"id":"B","title":"Second"},{"id":"C","title":"Third"}],"nextPageToken":"next"}),
            ),
            Err("discovery failed"),
            Err("access denied"),
            Ok(
                json!({"kind":"tasks#tasks","items":[{"id":"1","title":"One","status":"needsAction"}],"nextPageToken":"more"}),
            ),
            Ok(json!({"kind":"tasks#tasks","nextPageToken":"again"})),
            Err("task page failed"),
            Ok(json!({"kind":"tasks#tasks","nextPageToken":"again"})),
        ]);
        let report = read(&client, &mock, ACCOUNT, None).await.unwrap();
        assert_eq!(report["status"], "partial");
        assert_eq!(report["discoveryError"], "discovery failed");
        let lists = &report["lists"];
        assert_eq!(lists[0]["status"], "unread");
        assert_eq!(lists[1]["status"], "partial");
        assert_eq!(lists[1]["tasks"][0]["title"], "One");
        assert_eq!(lists[2]["reason"], "repeated page token");
        assert_eq!(snapshot(), before);
        assert!(mock.responses.lock().unwrap().is_empty());
        let _missing =
            EnvVarGuard::set("GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE", dir.join("missing"));
        assert!(matches!(
            read(&client, &Mock::new(vec![]), ACCOUNT, None).await,
            Err(GwsError::Auth(_))
        ));
    }
}
