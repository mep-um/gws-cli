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

use crate::{error::GwsError, helpers::read::*, validate};
use chrono::{DateTime, Days, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde_json::{json, Value};
use std::collections::HashSet;

pub(crate) const BASE: &str = "https://www.googleapis.com/calendar/v3";
pub(crate) const BATCH: &str = "https://www.googleapis.com/batch/calendar/v3";

pub(crate) fn valid_id(id: &str) -> bool {
    !id.trim().is_empty() && !matches!(id, "." | "..") && !id.contains(char::is_control)
}

pub(crate) fn options(cmd: Command, busy: bool) -> Command {
    cmd.arg(
        Arg::new("calendar-id")
            .long("calendar-id")
            .action(ArgAction::Append)
            .required(busy)
            .help("Known calendar ID, repeat to bypass CalendarList"),
    )
    .arg(
        Arg::new("date")
            .long("date")
            .value_name("YYYY-MM-DD")
            .help("First local date, defaults to today"),
    )
    .arg(
        Arg::new("days")
            .long("days")
            .value_parser(clap::value_parser!(u32).range(1..))
            .help("Number of local dates, defaults to one"),
    )
    .arg(
        Arg::new("timezone")
            .long("timezone")
            .help("IANA timezone, defaults to the verified account setting"),
    )
}

pub(crate) struct Scope {
    ids: Vec<String>,
    date: Option<NaiveDate>,
    days: u32,
    tz: Option<Tz>,
}

impl Scope {
    pub(crate) fn parse(args: &ArgMatches) -> Result<Self, GwsError> {
        let ids: Vec<_> = args
            .get_many::<String>("calendar-id")
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        if ids.iter().any(|id| !valid_id(id))
            || ids.iter().collect::<HashSet<_>>().len() != ids.len()
        {
            return Err(GwsError::Validation(
                "Provide distinct, valid calendar IDs.".into(),
            ));
        }
        let date = args
            .get_one::<String>("date")
            .map(|d| d.parse::<NaiveDate>())
            .transpose()
            .map_err(|_| GwsError::Validation("Invalid --date.".into()))?;
        let days = args.get_one::<u32>("days").copied().unwrap_or(1);
        let tz = args
            .get_one::<String>("timezone")
            .map(|s| crate::timezone::parse_timezone(s))
            .transpose()?;
        let scope = Self {
            ids,
            date,
            days,
            tz,
        };
        scope
            .window(tz.unwrap_or(chrono_tz::UTC))
            .map_err(|e| GwsError::Validation(e.into()))?;
        Ok(scope)
    }
    pub(crate) fn preview(&self, busy: bool) -> Value {
        json!({"calendarList":self.ids.is_empty(),"knownCalendars":self.ids.len(),"date":self.date.map(|d|d.to_string()),"days":self.days,"timezone":self.tz.map(|t|t.name()).unwrap_or("account"),"method":if busy{"freeBusy.query"}else{"events.list"},"batchSize":50})
    }
    fn window(&self, tz: Tz) -> Result<Window, &'static str> {
        let date = self
            .date
            .unwrap_or_else(|| Utc::now().with_timezone(&tz).date_naive());
        let end = date
            .checked_add_days(Days::new(self.days.into()))
            .ok_or("Invalid date range")?;
        Ok(Window {
            min: midnight(date, tz)?.to_rfc3339(),
            max: midnight(end, tz)?.to_rfc3339(),
            tz,
        })
    }
    pub(crate) async fn run(
        &self,
        s: &mut Session<'_, impl Transport>,
        query: Option<&str>,
        max: usize,
        busy: bool,
    ) -> Value {
        let window = async {
            let tz = match self.tz {
                Some(t) => t,
                None => s
                    .get(s.client.get(format!("{BASE}/users/me/settings/timezone")))
                    .await?["value"]
                    .as_str()
                    .and_then(|v| v.parse().ok())
                    .ok_or(MALFORMED)?,
            };
            self.window(tz)
        }
        .await;
        match window {
            Err(reason) => {
                json!({"status":"blocked","errors":[{"stage":"window","reason":reason}]})
            }
            Ok(w) if busy => w.busy(s, &self.ids).await,
            Ok(w) => w.events(s, &self.ids, None, query, max).await,
        }
    }
}

fn midnight(date: NaiveDate, tz: Tz) -> Result<DateTime<Tz>, &'static str> {
    tz.from_local_datetime(&date.and_time(chrono::NaiveTime::MIN))
        .earliest()
        .ok_or("Invalid local midnight")
}

pub(super) struct Window {
    pub min: String,
    pub max: String,
    pub tz: Tz,
}

fn items<'a>(page: &'a Value, kind: &str) -> Result<&'a [Value], &'static str> {
    if page.get("error").is_some() || page.get("kind").is_some_and(|v| v != kind) {
        return Err(MALFORMED);
    }
    match page.get("items") {
        Some(Value::Array(items)) => Ok(items),
        None if page["kind"] == kind => Ok(&[]),
        _ => Err(MALFORMED),
    }
}

fn next(page: &Value, seen: &mut HashSet<String>) -> Result<Option<String>, &'static str> {
    let Some(token) = page.get("nextPageToken") else {
        return Ok(None);
    };
    let t = token
        .as_str()
        .filter(|t| !t.trim().is_empty() && !t.contains(char::is_control))
        .ok_or(MALFORMED)?;
    if !seen.insert(t.into()) {
        return Err("repeated page token");
    }
    Ok(Some(t.into()))
}

async fn discover(
    s: &mut Session<'_, impl Transport>,
    calendars: &mut Vec<(String, String)>,
    filter: Option<&str>,
    errors: &mut Vec<Value>,
) -> Result<(), &'static str> {
    let mut seen = HashSet::new();
    let mut ids = HashSet::new();
    let mut cursor = None;
    loop {
        let mut req = s
            .client
            .get(format!("{BASE}/users/me/calendarList"))
            .query(&[("fields", "kind,items(id,summary),nextPageToken")]);
        if let Some(token) = cursor {
            req = req.query(&[("pageToken", token)])
        }
        let page = s.get(req).await?;
        for item in items(&page, "calendar#calendarList")? {
            let Some(id) = item["id"]
                .as_str()
                .filter(|id| valid_id(id) && item.get("summary").is_none_or(Value::is_string))
            else {
                errors.push(json!({"stage":"calendarList","reason":MALFORMED}));
                continue;
            };
            if !ids.insert(id.to_owned()) {
                errors.push(json!({"stage":"calendarList","reason":"duplicate calendar"}));
                continue;
            }
            let title = item["summary"].as_str().unwrap_or(id);
            if filter.is_none_or(|f| id == f || title.contains(f)) {
                calendars.push((id.into(), title.into()))
            }
        }
        cursor = next(&page, &mut seen)?;
        if cursor.is_none() {
            return Ok(());
        }
    }
}

fn instant(value: &Value, tz: Tz) -> Result<(&str, DateTime<Utc>), &'static str> {
    if let Some(v) = value["dateTime"].as_str() {
        Ok((
            v,
            DateTime::parse_from_rfc3339(v)
                .map_err(|_| MALFORMED)?
                .to_utc(),
        ))
    } else {
        let v = value["date"].as_str().ok_or(MALFORMED)?;
        Ok((v, midnight(v.parse().map_err(|_| MALFORMED)?, tz)?.to_utc()))
    }
}

#[derive(Default)]
struct EventOutput {
    events: Vec<(DateTime<Utc>, Value)>,
    errors: Vec<Value>,
}

impl Window {
    fn entry(
        &self,
        id: &str,
        title: &str,
        event: &Value,
        ids: &mut HashSet<String>,
    ) -> Result<(DateTime<Utc>, Value), &'static str> {
        let (start, when) = instant(&event["start"], self.tz)?;
        let (end, _) = instant(&event["end"], self.tz)?;
        let event_id = event["id"]
            .as_str()
            .filter(|v| valid_id(v))
            .ok_or(MALFORMED)?;
        if ["summary", "location", "recurringEventId"]
            .iter()
            .any(|key| event.get(*key).is_some_and(|v| !v.is_string()))
        {
            return Err(MALFORMED);
        }
        if !ids.insert(event_id.into()) {
            return Err("duplicate event");
        }
        let entry = json!({
            "calendarId":id, "calendar":title, "id":event_id,
            "start":start, "end":end,
            "summary":event["summary"].as_str().unwrap_or("(No title)"),
            "location":event["location"].as_str().unwrap_or(""),
            "recurringEventId":event["recurringEventId"]
        });
        Ok((when, entry))
    }

    fn request(
        &self,
        client: &reqwest::Client,
        id: &str,
        query: Option<&str>,
        limit: usize,
    ) -> reqwest::RequestBuilder {
        let id = validate::encode_path_segment(id);
        let mut r = client.get(format!("{BASE}/calendars/{id}/events")).query(&[
            ("timeMin", self.min.as_str()),
            ("timeMax", &self.max),
            ("timeZone", self.tz.name()),
            ("singleEvents", "true"),
            ("orderBy", "startTime"),
            ("maxResults", &limit.min(50).to_string()),
            (
                "fields",
                "kind,nextPageToken,items(id,summary,location,start,end,recurringEventId)",
            ),
        ]);
        if let Some(q) = query {
            r = r.query(&[("q", q)])
        }
        r
    }

    async fn calendar_pages(
        &self,
        s: &mut Session<'_, impl Transport>,
        (id, title): (&str, &str),
        first: Response,
        query: Option<&str>,
        max: usize,
        output: &mut EventOutput,
    ) -> Result<bool, &'static str> {
        let mut page = first?;
        let mut seen = HashSet::new();
        let mut count = 0;
        let mut event_ids = HashSet::new();
        loop {
            for event in items(&page, "calendar#events")? {
                if count == max {
                    return Ok(true);
                }
                match self.entry(id, title, event, &mut event_ids) {
                    Ok(entry) => {
                        output.events.push(entry);
                        count += 1;
                    }
                    Err(reason) => output.errors.push(json!({"calendarId":id,"reason":reason})),
                }
            }
            let Some(token) = next(&page, &mut seen)? else {
                return Ok(false);
            };
            if count == max {
                return Ok(true);
            }
            page = s
                .get(
                    self.request(s.client, id, query, max - count)
                        .query(&[("pageToken", token)]),
                )
                .await?;
        }
    }

    pub(super) async fn events(
        &self,
        s: &mut Session<'_, impl Transport>,
        ids: &[String],
        filter: Option<&str>,
        query: Option<&str>,
        max: usize,
    ) -> Value {
        let mut calendars: Vec<_> = ids.iter().map(|id| (id.clone(), id.clone())).collect();
        let mut errors = vec![];
        let mut output = EventOutput::default();
        let mut truncated = false;
        let mut completed = 0;
        if ids.is_empty() {
            if let Err(reason) = discover(s, &mut calendars, filter, &mut errors).await {
                errors.push(json!({"stage":"calendarList","reason":reason}));
            }
        }
        for chunk in calendars.chunks(batch::BATCH_SIZE) {
            let first = if chunk.len() == 1 {
                vec![s.get(self.request(s.client, &chunk[0].0, query, max)).await]
            } else {
                s.batch_pages(BATCH, chunk.len(), |s, i| {
                    Ok(self.request(s.client, &chunk[i].0, query, max))
                })
                .await
            };
            if let Some(reason) = s.batch_error.take() {
                errors.push(json!({"stage":"batch","reason":reason}))
            }
            for ((id, title), first) in chunk.iter().zip(first) {
                match self
                    .calendar_pages(s, (id, title), first, query, max, &mut output)
                    .await
                {
                    Ok(more) => {
                        completed += 1;
                        truncated |= more;
                    }
                    Err(reason) => errors.push(json!({"calendarId":id,"reason":reason})),
                }
            }
        }
        errors.extend(output.errors);
        let mut events = output.events;
        events.sort_by_key(|(when, _)| *when);
        truncated |= events.len() > max;
        let events: Vec<_> = events.into_iter().take(max).map(|(_, v)| v).collect();
        let status = if !errors.is_empty() {
            if completed > 0 || !events.is_empty() {
                "partial"
            } else {
                "blocked"
            }
        } else if truncated {
            "truncated"
        } else {
            "complete"
        };
        json!({"status":status,"errors":errors,"truncated":truncated,"events":events,"count":events.len(),"timeMin":self.min,"timeMax":self.max})
    }

    async fn busy(&self, s: &mut Session<'_, impl Transport>, ids: &[String]) -> Value {
        let mut calendars = json!({});
        let mut errors = vec![];
        for chunk in ids.chunks(50) {
            let body = json!({"timeMin":self.min,"timeMax":self.max,"items":chunk.iter().map(|id|json!({"id":id})).collect::<Vec<_>>()});
            let result = s
                .get(s.client.post(format!("{BASE}/freeBusy")).json(&body))
                .await;
            for id in chunk {
                match result
                    .as_ref()
                    .map_err(|e| *e)
                    .and_then(|v| busy_intervals(v, id))
                {
                    Ok(busy) => calendars[id] = busy.clone(),
                    Err(reason) => errors.push(json!({"calendarId":id,"reason":reason})),
                }
            }
        }
        let status = if errors.is_empty() {
            "complete"
        } else if errors.len() == ids.len() {
            "blocked"
        } else {
            "partial"
        };
        json!({"status":status,"calendars":calendars,"errors":errors,"timeMin":self.min,"timeMax":self.max})
    }
}

fn busy_intervals<'a>(page: &'a Value, id: &str) -> Result<&'a Value, &'static str> {
    let cal = &page["calendars"][id];
    if page.get("error").is_some()
        || cal
            .get("errors")
            .is_some_and(|v| !v.as_array().is_some_and(Vec::is_empty))
    {
        return Err("availability unavailable");
    }
    for interval in cal["busy"].as_array().ok_or(MALFORMED)? {
        let parse = |key: &str| {
            DateTime::parse_from_rfc3339(interval[key].as_str().ok_or(MALFORMED)?)
                .map_err(|_| MALFORMED)
        };
        if parse("start")? >= parse("end")? {
            return Err(MALFORMED);
        }
    }
    Ok(&cal["busy"])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::VecDeque, sync::Mutex};
    struct Mock(Mutex<VecDeque<Response>>, Mutex<Vec<reqwest::Request>>);
    impl Transport for Mock {
        async fn send(&self, r: reqwest::RequestBuilder, _: bool) -> Response {
            self.1.lock().unwrap().push(r.build().unwrap());
            self.0.lock().unwrap().pop_front().unwrap()
        }
        async fn batch(&self, r: reqwest::RequestBuilder) -> batch::Envelope {
            self.1.lock().unwrap().push(r.build().unwrap());
            let part = |i: u32, v: Value| {
                format!("--b\r\nContent-Type: application/http\r\nContent-ID: <response-item-{i}>\r\n\r\nHTTP/1.1 200 OK\r\n\r\n{v}\r\n")
            };
            Ok(("multipart/mixed; boundary=b".into(),(part(1,json!({"items":[{"id":"later","start":{"dateTime":"2026-03-08T01:00:00-05:00"},"end":{"dateTime":"2026-03-08T03:00:00-04:00"}}]}))+&part(0,json!({"items":[],"nextPageToken":"next"}))+"--b--\r\n").into_bytes()))
        }
    }
    fn scope(date: &str) -> Scope {
        Scope {
            ids: vec![],
            date: Some(date.parse().unwrap()),
            days: 1,
            tz: Some(chrono_tz::America::New_York),
        }
    }
    #[test]
    fn local_dates_and_busy_validation() {
        for (date, hours) in [("2026-03-08", 23), ("2026-11-01", 25)] {
            let w = scope(date).window(chrono_tz::America::New_York).unwrap();
            assert_eq!(
                (DateTime::parse_from_rfc3339(&w.max).unwrap()
                    - DateTime::parse_from_rfc3339(&w.min).unwrap())
                .num_hours(),
                hours
            );
        }
        assert!(
            busy_intervals(&json!({"calendars":{"a":{"busy":[],"errors":[{}]}}}), "a").is_err()
        );
        assert!(busy_intervals(&json!({"calendars":{"a":{"busy":[]}}}), "a").is_ok());
        assert!(busy_intervals(&json!({}), "a").is_err());
        let mut seen = HashSet::new();
        let page = json!({"nextPageToken":"same"});
        assert!(next(&page, &mut seen).is_ok());
        assert!(next(&page, &mut seen).is_err());
    }
    #[tokio::test]
    async fn calendar_pages_merge_across_offsets_before_limit() {
        let mock = Mock(
            Mutex::new(VecDeque::from([
                Ok(json!({"items":[{"id":"a"}],"nextPageToken":"more"})),
                Ok(json!({"items":[{"id":"b"}]})),
                Ok(
                    json!({"items":[{"id":"earlier","start":{"dateTime":"2026-03-08T05:30:00Z"},"end":{"dateTime":"2026-03-08T06:30:00Z"}}]}),
                ),
            ])),
            Mutex::default(),
        );
        let client = read_client(None).unwrap();
        let mut s = Session::new(&client, &mock, "synthetic", None);
        let result = scope("2026-03-08")
            .run(&mut s, Some("a & b"), 1, false)
            .await;
        assert_eq!(result["status"], "truncated");
        assert_eq!(result["events"][0]["id"], "earlier");
        let reqs = mock.1.lock().unwrap();
        assert_eq!(reqs.len(), 4);
        assert!(reqs[1].url().as_str().contains("pageToken=more"));
        assert!(reqs[3].url().as_str().contains("pageToken=next"));
        assert!(reqs[3].url().as_str().contains("q=a+%26+b"));
    }
    #[tokio::test]
    async fn known_ids_skip_discovery_and_preserve_partial_results() {
        let mock = Mock(
            Mutex::new(VecDeque::from([
                Ok(
                    json!({"items":[{"id":"event","start":{"date":"2026-03-08"},"end":{"date":"2026-03-09"}}],"nextPageToken":"more"}),
                ),
                Err("access denied"),
                Ok(json!({"calendars":{"c0":{"busy":[]}}})),
                Err("access denied"),
            ])),
            Mutex::default(),
        );
        let client = read_client(None).unwrap();
        let mut s = Session::new(&client, &mock, "synthetic", None);
        let mut scope = scope("2026-03-08");
        scope.ids = vec!["primary".into()];
        let result = scope.run(&mut s, None, 5, false).await;
        assert_eq!(result["status"], "partial");
        assert_eq!(result["count"], 1);
        scope.ids = (0..51).map(|i| format!("c{i}")).collect();
        let result = scope.run(&mut s, None, 5, true).await;
        assert_eq!(result["status"], "partial");
        assert_eq!(result["errors"].as_array().unwrap().len(), 50);
        let reqs = mock.1.lock().unwrap();
        assert!(reqs[0].url().path().ends_with("/primary/events"));
        for (r, n) in reqs[2..].iter().zip([50, 1]) {
            let v: Value = serde_json::from_slice(r.body().unwrap().as_bytes().unwrap()).unwrap();
            assert_eq!(v["items"].as_array().unwrap().len(), n);
        }
    }

    #[test]
    fn empty_collections_require_the_expected_kind() {
        for kind in ["calendar#events", "calendar#calendarList"] {
            assert!(items(&json!({"kind":kind}), kind).unwrap().is_empty());
            for page in [
                json!({}),
                json!({"kind":"unexpected"}),
                json!({"kind":kind,"items":null}),
                json!({"kind":kind,"items":{}}),
                json!({"kind":123,"items":[]}),
            ] {
                assert!(items(&page, kind).is_err());
            }
        }
    }

    #[tokio::test]
    async fn broken_items_do_not_hide_siblings_or_later_pages() {
        let event =
            |id: &str| json!({"id":id,"start":{"date":"2026-03-08"},"end":{"date":"2026-03-09"}});
        let mock = Mock(
            Mutex::new(VecDeque::from([
                Ok(json!({"items":[{},{"id":"a"},{"id":"a"}],"nextPageToken":"more"})),
                Ok(json!({"kind":"calendar#calendarList"})),
                Ok(json!({"items":[{},event("x")],"nextPageToken":"next"})),
                Ok(json!({"items":[event("x"),event("y")]})),
            ])),
            Mutex::default(),
        );
        let client = read_client(None).unwrap();
        let mut s = Session::new(&client, &mock, "synthetic", None);
        let result = scope("2026-03-08").run(&mut s, None, 20, false).await;
        assert_eq!(result["status"], "partial");
        assert_eq!(result["count"], 2);
        assert_eq!(result["events"][1]["id"], "y");
        assert_eq!(result["errors"].as_array().unwrap().len(), 4);
        let requests = mock.1.lock().unwrap();
        assert_eq!(requests.len(), 4);
        assert!(requests
            .iter()
            .all(|r| r.url().as_str().contains("fields=kind")));
    }
}
