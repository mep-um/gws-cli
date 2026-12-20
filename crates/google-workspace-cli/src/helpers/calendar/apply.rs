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

//! Explicit, conditional writes to independent events in one calendar.
use super::reads::{valid_id, BASE, BATCH};
use crate::{
    auth,
    error::GwsError,
    helpers::{modelarmor::SanitizeConfig, read::*, search},
    safety::{self, CalendarDeletes},
    validate::encode_path_segment,
};
use chrono::DateTime;
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

pub(crate) fn command() -> Command {
    search::verified_command("+calendar-apply")
        .about("Preview or apply independent Calendar event changes")
        .arg(Arg::new("calendar-id").long("calendar-id").required(true))
        .arg(
            Arg::new("operations")
                .long("operations")
                .required(true)
                .value_name("JSON")
                .help("Array of insert, patch or delete operations"),
        )
        .arg(
            Arg::new("apply")
                .long("apply")
                .action(ArgAction::SetTrue)
                .help("Authorize the requested changes"),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Operation {
    op: String,
    id: String,
    target: String,
    send_updates: String,
    #[serde(default = "empty_fields")]
    fields: Value,
}

fn empty_fields() -> Value {
    json!({})
}

fn time(v: &Value) -> Option<DateTime<chrono::FixedOffset>> {
    DateTime::parse_from_rfc3339(v["dateTime"].as_str()?).ok()
}

fn parse(input: &str) -> Result<Vec<Operation>, GwsError> {
    let invalid = || {
        GwsError::Validation("Invalid or dependent Calendar operations. Check IDs, targets, sendUpdates and allowed fields.".into())
    };
    let ops: Vec<Operation> = serde_json::from_str(input).map_err(|_| invalid())?;
    if ops.is_empty() {
        return Err(invalid());
    }
    let mut ids = HashSet::new();
    for op in &ops {
        if !valid_id(&op.id)
            || !op
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            || !ids.insert(op.id.to_ascii_lowercase())
            || !matches!(op.target.as_str(), "single" | "series" | "instance")
            || !matches!(op.send_updates.as_str(), "all" | "externalOnly" | "none")
        {
            return Err(invalid());
        }
        let fields = op.fields.as_object().ok_or_else(invalid)?;
        for (key, value) in fields {
            match key.as_str() {
                "summary" | "description" | "location" if value.is_string() => {}
                "start" | "end"
                    if op.op == "insert"
                        && value.as_object().is_some_and(|v| v.len() == 1)
                        && time(value).is_some() => {}
                _ => return Err(invalid()),
            }
        }
        match op.op.as_str() {
            "insert"
                if op.target == "single"
                    && (5..=1024).contains(&op.id.len())
                    && op
                        .id
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'v').contains(&b))
                    && time(&op.fields["start"]).ok_or_else(invalid)?
                        < time(&op.fields["end"]).ok_or_else(invalid)? => {}
            "patch" if !fields.is_empty() => {}
            "delete" if fields.is_empty() => {}
            _ => return Err(invalid()),
        }
    }
    Ok(ops)
}

impl Operation {
    fn url(&self, base: &str) -> String {
        format!("{base}/{}", encode_path_segment(&self.id))
    }
    fn matches(&self, event: &Value) -> bool {
        self.fields
            .as_object()
            .unwrap()
            .iter()
            .all(|(k, v)| match k.as_str() {
                "start" | "end" => time(v) == time(&event[k]),
                _ => event.get(k) == Some(v),
            })
    }
    fn relationship<'a>(
        &self,
        event: &'a Value,
    ) -> Result<(&'static str, Option<&'a str>), &'static str> {
        if event.get("error").is_some() || event["id"] != self.id || event["status"] == "cancelled"
        {
            return Err("unexpected event");
        }
        let parent = event
            .get("recurringEventId")
            .map(|v| v.as_str().filter(|s| valid_id(s)).ok_or(MALFORMED))
            .transpose()?;
        let target = match (parent, event.get("recurrence")) {
            (Some(_), None) => "instance",
            (None, Some(v)) if v.as_array().is_some_and(|a| !a.is_empty()) => "series",
            (None, None) if event.get("originalStartTime").is_none() => "single",
            _ => return Err(MALFORMED),
        };
        Ok((target, parent))
    }
    fn check(&self, event: &Value) -> Result<(), &'static str> {
        let (target, _) = self.relationship(event)?;
        if self.target != target {
            return Err("recurrence target mismatch");
        }
        Ok(())
    }
    fn part(&self, base: &str, etag: Option<&str>) -> String {
        let mut body = self.fields.clone();
        let url = match self.op.as_str() {
            "insert" => {
                body["id"] = json!(self.id);
                base.to_owned()
            }
            _ => self.url(base),
        };
        let url =
            reqwest::Url::parse_with_params(&url, [("sendUpdates", &self.send_updates)]).unwrap();
        let path = format!("{}?{}", url.path(), url.query().unwrap());
        let method = if self.op == "insert" {
            "POST".into()
        } else {
            self.op.to_ascii_uppercase()
        };
        let mut request = format!("{method} {path} HTTP/1.1\r\n");
        if let Some(tag) = etag {
            request.push_str(&format!("If-Match: {tag}\r\n"))
        }
        if self.op == "delete" {
            request.push_str("\r\n")
        } else {
            let body = body.to_string();
            request.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ));
        }
        request
    }
}

fn etag(event: &Value) -> Result<&str, &'static str> {
    event["etag"]
        .as_str()
        .filter(|tag| {
            tag.len() > 2
                && tag.starts_with('"')
                && tag.ends_with('"')
                && tag[1..tag.len() - 1]
                    .bytes()
                    .all(|b| b.is_ascii_graphic() && b != b'"')
        })
        .ok_or("missing or invalid ETag")
}

pub(crate) async fn handle(args: &ArgMatches, sanitize: &SanitizeConfig) -> Result<(), GwsError> {
    let account = args.get_one::<String>("account").unwrap();
    let calendar = args.get_one::<String>("calendar-id").unwrap();
    let dry = args.get_flag("dry-run");
    if dry == args.get_flag("apply")
        || !valid_account(account)
        || !valid_id(calendar)
        || sanitize.template.is_some()
        || args
            .get_one::<String>("format")
            .is_some_and(|v| v != "json")
    {
        return Err(GwsError::Validation("Provide a valid account, calendar ID and exactly one of --dry-run or --apply. Only JSON without Model Armor is supported.".into()));
    }
    let ops = parse(args.get_one::<String>("operations").unwrap())?;
    if dry {
        let plan: Vec<_> = ops
            .iter()
            .map(|op| {
                json!({
                    "op":op.op, "id":op.id, "target":op.target, "sendUpdates":op.send_updates,
                    "fields":op.fields.as_object().unwrap().keys().collect::<Vec<_>>(),
                    "ifMatch":op.op!="insert"
                })
            })
            .collect();
        println!(
            "{}",
            json!({"dry_run":true,"calendarId":calendar,"operations":plan,"verify":USERINFO})
        );
        return Ok(());
    }
    let deletes = safety::calendar_batch(
        calendar,
        ops.len(),
        ops.iter().filter(|op| op.send_updates != "none").count(),
        ops.iter().filter(|op| op.op == "delete").count(),
        args.get_flag("non-interactive"),
    )?;
    let client = read_client(request_timeout(args))?;
    let token = verified_token(&client, &Google, account, args.get_flag("non-interactive")).await?;
    let quota = auth::get_quota_project();
    let mut s = Session::new(&client, &Google, &token, quota.as_deref());
    let report = execute(&mut s, calendar, &ops, deletes).await?;
    if report["status"] != "complete" {
        return Err(GwsError::Other(IncompleteRead(report).into()));
    }
    println!("{report:#}");
    Ok(())
}

async fn outcome(
    s: &mut Session<'_, impl Transport>,
    base: &str,
    op: &Operation,
    response: Response,
) -> &'static str {
    match response {
        Ok(Value::Null) if op.op == "delete" => return "applied",
        Ok(ref event) if op.op != "delete" && op.check(event).is_ok() && op.matches(event) => {
            return "applied"
        }
        Err("version conflict") => return "conflict",
        Err(
            REJECTED
            | "access denied"
            | "batch access denied"
            | RATE_LIMITED
            | "batch rate limited"
            | "resource not found"
            | "invalid request"
            | "resource gone",
        ) => return "rejected",
        Err("already exists") if op.op != "insert" => return "conflict",
        _ => {}
    }
    // A lost reply cannot establish whether Google applied this write.
    // Observe the resource once through the read path, never replay the write.
    match s.get(s.client.get(op.url(base))).await {
        Ok(event) if op.op != "delete" && op.check(&event).is_ok() && op.matches(&event) => {
            "reconciled"
        }
        Ok(event)
            if op.op == "delete"
                && event["id"] == op.id
                && event["status"] == "cancelled"
                && event.get("error").is_none() =>
        {
            "reconciled"
        }
        Ok(_) if response == Err("already exists") => "conflict",
        _ => "unknown",
    }
}

// An unrestricted events.get omits the attendees array for a guest-free event.
// A recurring event may have exceptions or inherit guests from its series.
fn guest_free_single(event: &Value) -> bool {
    matches!(event["status"].as_str(), Some("confirmed" | "tentative"))
        && matches!(
            event.get("attendeesOmitted"),
            None | Some(Value::Bool(false))
        )
        && matches!(
            event.get("guestsCanSeeOtherGuests"),
            None | Some(Value::Bool(true))
        )
        && event
            .get("attendees")
            .is_none_or(|a| a.as_array().is_some_and(Vec::is_empty))
}

async fn preflight(
    s: &mut Session<'_, impl Transport>,
    base: &str,
    ops: &[Operation],
    deletes: CalendarDeletes,
) -> Vec<Response> {
    let targets: Vec<_> = ops.iter().filter(|op| op.op != "insert").collect();
    let mut pages = vec![];
    for chunk in targets.chunks(batch::BATCH_SIZE) {
        let request = |client: &reqwest::Client, index: usize| {
            let op = chunk[index];
            let fields = if op.op == "delete"
                && matches!(deletes, CalendarDeletes::InspectGuests { .. })
            {
                "id,etag,status,recurrence,recurringEventId,originalStartTime,attendees(responseStatus),attendeesOmitted,guestsCanSeeOtherGuests"
            } else {
                "id,etag,status,recurrence,recurringEventId,originalStartTime,summary,location,description"
            };
            client.get(op.url(base)).query(&[("fields", fields)])
        };
        if chunk.len() == 1 {
            pages.push(s.get(request(s.client, 0)).await);
        } else {
            pages.extend(
                s.batch_pages(BATCH, chunk.len(), |session, i| {
                    Ok(request(session.client, i))
                })
                .await,
            );
        }
    }
    pages
}

async fn execute(
    s: &mut Session<'_, impl Transport>,
    calendar: &str,
    ops: &[Operation],
    deletes: CalendarDeletes,
) -> Result<Value, GwsError> {
    let base = format!("{BASE}/calendars/{}/events", encode_path_segment(calendar));
    let mut results: Vec<_> = ops
        .iter()
        .map(|op| json!({"id":op.id,"op":op.op,"outcome":"not sent"}))
        .collect();
    let mut pending = vec![];
    let ids: HashSet<_> = ops.iter().map(|op| op.id.to_ascii_lowercase()).collect();
    let mut dependent = false;
    let mut unresolved = false;
    // Resolve every recurrence relationship before any batch can mutate a series.
    let mut current_events = preflight(s, &base, ops, deletes).await.into_iter();
    let mut risky_deletes = 0;
    for (index, op) in ops.iter().enumerate() {
        if op.op == "insert" {
            pending.push((index, op.part(&base, None)));
            continue;
        }
        let current = current_events.next().unwrap_or(Err(MALFORMED));
        let relationship = current.as_ref().map_err(|e| *e).and_then(|event| {
            op.relationship(event)
                .map(|(target, parent)| (event, target, parent))
        });
        unresolved |= relationship.is_err();
        if op.op == "delete"
            && matches!(deletes, CalendarDeletes::InspectGuests { .. })
            && !matches!(relationship, Ok((event, "single", _)) if op.target == "single" && guest_free_single(event))
        {
            risky_deletes += 1;
        }
        let preflight = relationship.and_then(|(event, target, parent)| {
            if parent.is_some_and(|parent| ids.contains(&parent.to_ascii_lowercase())) {
                dependent = true;
                return Err("dependent operations");
            }
            if target != op.target {
                return Err("recurrence target mismatch");
            }
            if op.op == "patch" && op.matches(event) {
                return Err("unchanged");
            }
            Ok(op.part(&base, Some(etag(event)?)))
        });
        match preflight {
            Ok(part) => pending.push((index, part)),
            Err(reason) => results[index]["outcome"] = json!(reason),
        }
    }
    if unresolved {
        pending.retain(|(index, _)| {
            if ops[*index].target == "series" {
                results[*index]["outcome"] = json!("unresolved recurrence relationship");
                return false;
            }
            true
        });
    }
    if !dependent && s.stop_reason.is_none() {
        if let CalendarDeletes::InspectGuests { non_interactive } = deletes {
            if risky_deletes > 0 && !pending.is_empty() {
                safety::approve_guest_deletes(calendar, ops.len(), risky_deletes, non_interactive)?;
            }
        }
        for chunk in pending.chunks(batch::BATCH_SIZE) {
            if s.stop_reason.is_some() {
                break;
            }
            let parts: Vec<_> = chunk.iter().map(|(_, part)| part.clone()).collect();
            let replies = s.write_once(BATCH, &parts).await;
            let mut stop = s.batch_error.is_some() || replies.contains(&Err(MALFORMED));
            for ((index, _), response) in chunk.iter().zip(replies) {
                let state = outcome(s, &base, &ops[*index], response).await;
                stop |= state == "unknown";
                results[*index]["outcome"] = json!(state);
            }
            if stop {
                break;
            }
        }
    }
    let done = results
        .iter()
        .filter(|r| {
            matches!(
                r["outcome"].as_str(),
                Some("applied" | "reconciled" | "unchanged")
            )
        })
        .count();
    let status = if done == ops.len() && s.batch_error.is_none() {
        "complete"
    } else if done > 0 {
        "partial"
    } else {
        "blocked"
    };
    Ok(
        json!({"status":status,"calendarId":calendar,"operations":results,"batchError":s.batch_error}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::VecDeque, sync::Mutex};

    fn patch(id: &str) -> Value {
        json!({"op":"patch","id":id,"target":"single","sendUpdates":"none","fields":{"summary":"new"}})
    }
    fn insert(id: &str) -> Value {
        json!({"op":"insert","id":id,"target":"single","sendUpdates":"all","fields":{
            "summary":"new","start":{"dateTime":"2026-03-08T10:00:00Z"},"end":{"dateTime":"2026-03-08T11:00:00Z"}
        }})
    }
    fn delete(id: &str) -> Value {
        json!({"op":"delete","id":id,"target":"single","sendUpdates":"externalOnly"})
    }
    fn event(id: &str) -> Value {
        json!({"id":id,"etag":"\"version\"","summary":"old"})
    }
    #[test]
    fn rejects_unsafe_changes() {
        assert!(parse(&json!([patch("same"), delete("same")]).to_string()).is_err());
        for op in [
            insert("tiny"),
            insert("wxyz0"),
            patch(".."),
            delete("."),
            patch("a/b"),
        ] {
            assert!(parse(&json!([op]).to_string()).is_err());
        }
        for (key, v) in [
            ("fields", json!({"attendees":[]})),
            ("fields", json!({"summary":null})),
            ("target", json!("auto")),
            ("sendUpdates", json!("yes")),
            ("unknown", json!(1)),
        ] {
            let mut op = patch("event");
            op[key] = v;
            assert!(parse(&json!([op]).to_string()).is_err());
        }
        for tag in ["*", "W/\"a\"", "\"x\r\ny\"", "\"a\",\"b\""] {
            assert!(etag(&json!({"etag":tag})).is_err());
        }
    }

    struct Mock {
        pages: Mutex<VecDeque<Response>>,
        batches: Mutex<VecDeque<batch::Envelope>>,
        sent: Mutex<Vec<String>>,
    }
    impl Mock {
        fn new(pages: Vec<Response>, batches: Vec<batch::Envelope>) -> Self {
            Self {
                pages: Mutex::new(pages.into()),
                batches: Mutex::new(batches.into()),
                sent: Mutex::default(),
            }
        }
        async fn run(&self, ops: Value) -> Value {
            self.run_with_policy(ops, CalendarDeletes::Cleared)
                .await
                .unwrap()
        }
        async fn run_with_policy(
            &self,
            ops: Value,
            deletes: CalendarDeletes,
        ) -> Result<Value, GwsError> {
            let client = read_client(None).unwrap();
            let mut s = Session::new(&client, self, "synthetic", None);
            let report = execute(
                &mut s,
                "primary",
                &parse(&ops.to_string()).unwrap(),
                deletes,
            )
            .await;
            assert!(self.pages.lock().unwrap().is_empty());
            assert!(self.batches.lock().unwrap().is_empty());
            report
        }
    }
    impl Transport for Mock {
        async fn send(&self, r: reqwest::RequestBuilder, retry: bool) -> Response {
            assert!(retry);
            assert_eq!(r.build().unwrap().method(), "GET");
            self.pages.lock().unwrap().pop_front().unwrap()
        }
        async fn batch(&self, r: reqwest::RequestBuilder) -> batch::Envelope {
            let r = r.build().unwrap();
            assert_eq!(r.headers()["authorization"], "Bearer synthetic");
            assert_eq!(r.url().as_str(), BATCH);
            self.sent
                .lock()
                .unwrap()
                .push(String::from_utf8(r.body().unwrap().as_bytes().unwrap().to_vec()).unwrap());
            self.batches.lock().unwrap().pop_front().unwrap()
        }
    }
    fn reply(parts: &[(usize, u16, Value)]) -> batch::Envelope {
        let mut text = String::new();
        for (i, status, v) in parts {
            let body = if *status == 204 {
                String::new()
            } else {
                v.to_string()
            };
            text.push_str(&format!("--b\r\nContent-Type: application/http\r\nContent-ID: <response-item-{i}>\r\n\r\nHTTP/1.1 {status} Status\r\n\r\n{body}\r\n"));
        }
        text.push_str("--b--\r\n");
        Ok(("multipart/mixed; boundary=b".into(), text.into_bytes()))
    }

    const PROTECTED: CalendarDeletes = CalendarDeletes::InspectGuests {
        non_interactive: true,
    };

    fn quiet_delete() -> Value {
        json!({"op":"delete","id":"b","target":"single","sendUpdates":"none"})
    }

    #[tokio::test]
    async fn quiet_guest_free_deletes_use_the_inspected_version() {
        for visibility in [
            json!({}),
            json!({"attendees":[],"attendeesOmitted":false,"guestsCanSeeOtherGuests":true}),
        ] {
            let mut patched = event("a");
            patched["etag"] = json!("\"patch-version\"");
            let mut single = event("b");
            single["etag"] = json!("\"delete-version\"");
            single["status"] = json!("confirmed");
            single
                .as_object_mut()
                .unwrap()
                .extend(visibility.as_object().unwrap().clone());
            let mock = Mock::new(
                vec![],
                vec![
                    reply(&[(1, 200, single), (0, 200, patched)]),
                    reply(&[
                        (0, 200, json!({"id":"a","summary":"new"})),
                        (1, 204, Value::Null),
                    ]),
                ],
            );
            let report = mock
                .run_with_policy(json!([patch("a"), quiet_delete()]), PROTECTED)
                .await
                .unwrap();
            assert_eq!(report["status"], "complete");
            assert!(!report.to_string().contains("attendees"));
            let sent = mock.sent.lock().unwrap();
            let get = sent[0]
                .lines()
                .find(|line| line.starts_with("GET ") && line.contains("/events/b?"))
                .unwrap();
            for field in [
                "attendees",
                "responseStatus",
                "attendeesOmitted",
                "guestsCanSeeOtherGuests",
            ] {
                assert!(get.contains(field));
            }
            assert!(!get.contains("maxAttendees"));
            assert!(!get.contains("email"));
            assert_eq!(sent[0].matches("attendeesOmitted").count(), 1);
            for (method, id, version) in [
                ("PATCH", "a", "patch-version"),
                ("DELETE", "b", "delete-version"),
            ] {
                assert!(sent[1].contains(&format!(
                    "{method} /calendar/v3/calendars/primary/events/{id}?sendUpdates=none HTTP/1.1\r\nIf-Match: \"{version}\"\r\n"
                )));
            }
        }
    }

    #[tokio::test]
    async fn rejected_delete_preflight_preserves_report_without_approval_or_writes() {
        let mock = Mock::new(
            vec![],
            vec![reply(&[(1, 401, json!({})), (0, 200, event("a"))])],
        );
        let report = mock
            .run_with_policy(json!([patch("a"), quiet_delete()]), PROTECTED)
            .await
            .unwrap();
        assert_eq!(report["status"], "blocked");
        assert_eq!(report["operations"][0]["outcome"], "not sent");
        assert_eq!(report["operations"][1]["outcome"], REJECTED);
        let sent = mock.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].matches("GET ").count(), 2);
    }

    #[tokio::test]
    async fn guest_or_uncertain_delete_stops_the_whole_quiet_batch() {
        for (target, details) in [
            (
                "single",
                json!({"attendees":[{"responseStatus":"accepted"}]}),
            ),
            ("single", json!({"attendees":null})),
            ("single", json!({"attendeesOmitted":true})),
            ("single", json!({"attendeesOmitted":"false"})),
            ("single", json!({"guestsCanSeeOtherGuests":false})),
            ("single", json!({"guestsCanSeeOtherGuests":null})),
            ("single", json!({"status":null})),
            ("series", json!({"recurrence":["RRULE:FREQ=DAILY"]})),
            ("instance", json!({"recurringEventId":"root"})),
        ] {
            let mut op = quiet_delete();
            op["target"] = json!(target);
            let mut current = event("b");
            current["status"] = json!("confirmed");
            current
                .as_object_mut()
                .unwrap()
                .extend(details.as_object().unwrap().clone());
            let mock = Mock::new(
                vec![],
                vec![reply(&[(1, 200, current), (0, 200, event("a"))])],
            );
            let err = mock
                .run_with_policy(json!([patch("a"), op]), PROTECTED)
                .await
                .unwrap_err();
            assert!(err.to_string().contains("interactive approval"), "{err}");
            assert!(!err.to_string().contains("accepted"));
            let sent = mock.sent.lock().unwrap();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].matches("GET ").count(), 2);
        }
    }

    #[tokio::test]
    async fn cleared_deletes_do_not_prompt_again_or_request_guest_details() {
        let mock = Mock::new(
            vec![],
            vec![
                reply(&[(0, 200, event("a")), (1, 200, event("b"))]),
                reply(&[
                    (0, 200, json!({"id":"a","summary":"new"})),
                    (1, 204, Value::Null),
                ]),
            ],
        );
        assert_eq!(
            mock.run(json!([patch("a"), quiet_delete()])).await["status"],
            "complete"
        );
        assert!(!mock.sent.lock().unwrap()[0].contains("attendees"));
    }

    #[tokio::test]
    async fn conditional_writes_skip_unchanged_and_keep_part_order() {
        let mut unchanged = event("a");
        unchanged["summary"] = json!("new");
        let mock = Mock::new(
            vec![],
            vec![
                reply(&[
                    (2, 200, event("c")),
                    (0, 200, unchanged),
                    (1, 200, event("b")),
                ]),
                reply(&[(1, 204, Value::Null), (0, 412, json!({}))]),
            ],
        );
        let report = mock.run(json!([patch("a"), patch("b"), delete("c")])).await;
        assert_eq!(report["status"], "partial");
        for (index, state) in ["unchanged", "conflict", "applied"].iter().enumerate() {
            assert_eq!(report["operations"][index]["outcome"], *state)
        }
        let sent = mock.sent.lock().unwrap();
        assert_eq!(sent[0].matches("GET ").count(), 3);
        assert_eq!(sent[1].matches("If-Match: \"version\"").count(), 2);
        assert!(sent[1].contains("PATCH /calendar/v3/calendars/primary/events/b?sendUpdates=none"));
        assert!(sent[1]
            .contains("DELETE /calendar/v3/calendars/primary/events/c?sendUpdates=externalOnly"));
        assert!(!sent[1].contains("/events/a"));
    }

    #[tokio::test]
    async fn dependent_series_and_instances_never_send() {
        let mut series = event("root");
        series["recurrence"] = json!(["RRULE:FREQ=DAILY"]);
        let mut instance = event("child");
        instance["recurringEventId"] = json!("root");
        let mut a = delete("root");
        a["target"] = json!("series");
        let mut b = patch("child");
        b["target"] = json!("instance");
        let mock = Mock::new(vec![], vec![reply(&[(0, 200, series), (1, 200, instance)])]);
        assert_eq!(mock.run(json!([a, b])).await["status"], "blocked");
        let mock = Mock::new(vec![Ok(event("child"))], vec![]);
        assert_eq!(mock.run(json!([b])).await["status"], "blocked");
    }

    #[tokio::test]
    async fn ambiguous_delete_and_insert_conflict_are_read_back_once() {
        let create = insert("abcde");
        let mut existing = create["fields"].clone();
        existing["id"] = json!("abcde");
        let mock = Mock::new(
            vec![Ok(event("other")), Ok(existing), Err("resource not found")],
            vec![reply(&[(0, 409, json!({})), (1, 500, json!({}))])],
        );
        let report = mock.run(json!([create, delete("other")])).await;
        assert_eq!(report["operations"][0]["outcome"], "reconciled");
        assert_eq!(report["operations"][1]["outcome"], "unknown");
        assert_eq!(mock.sent.lock().unwrap().len(), 1);
        let mock = Mock::new(
            vec![Ok(event("abcde"))],
            vec![reply(&[(0, 409, json!({}))])],
        );
        assert_eq!(
            mock.run(json!([create])).await["operations"][0]["outcome"],
            "conflict"
        );
    }

    #[tokio::test]
    async fn lost_batch_never_replays_or_sends_later_chunks() {
        let ops: Vec<_> = (0..51).map(|n| insert(&format!("event{n}"))).collect();
        let mock = Mock::new(
            vec![Err("resource not found"); 50],
            vec![Err(batch::Failure::Retry(TIMEOUT, None))],
        );
        let report = mock.run(json!(ops)).await;
        assert_eq!(report["operations"][0]["outcome"], "unknown");
        assert_eq!(report["operations"][50]["outcome"], "not sent");
        assert_eq!(mock.sent.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn misdeclared_or_unread_instance_blocks_series() {
        let mut series = event("root");
        series["recurrence"] = json!(["RRULE:FREQ=DAILY"]);
        let mut instance = event("child");
        instance["recurringEventId"] = json!("root");
        let mut a = delete("root");
        a["target"] = json!("series");
        for code in [200, 403] {
            let mock = Mock::new(
                vec![],
                vec![reply(&[
                    (0, 200, series.clone()),
                    (1, code, instance.clone()),
                ])],
            );
            let result = mock.run(json!([a, patch("child")])).await;
            assert_eq!(result["status"], "blocked");
            assert_eq!(mock.sent.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn extra_parts_preserve_assigned_results_and_report_incomplete() {
        for code in [200, 401] {
            let mock = Mock::new(
                vec![],
                vec![
                    reply(&[(0, 200, event("a")), (1, 200, event("b"))]),
                    reply(&[
                        (0, 204, Value::Null),
                        (1, 412, json!({})),
                        (7, code, json!({})),
                    ]),
                ],
            );
            let result = mock.run(json!([delete("a"), delete("b")])).await;
            assert_eq!(result["status"], "partial");
            assert_eq!(
                result["batchError"],
                if code == 401 { REJECTED } else { MALFORMED }
            );
            assert_eq!(result["operations"][0]["outcome"], "applied");
            assert_eq!(result["operations"][1]["outcome"], "conflict");
        }
        let mock = Mock::new(
            vec![Ok(event("a"))],
            vec![reply(&[(0, 204, Value::Null), (2, 200, json!({}))])],
        );
        assert_eq!(mock.run(json!([delete("a")])).await["status"], "partial");
        let mock = Mock::new(
            vec![],
            vec![reply(&[(0, 400, json!({})), (1, 410, json!({}))])],
        );
        let result = mock.run(json!([insert("abcde"), insert("abcdf")])).await;
        for op in result["operations"].as_array().unwrap() {
            assert_eq!(op["outcome"], "rejected");
        }
    }
}
