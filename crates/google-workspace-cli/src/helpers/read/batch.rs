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

//! Correlated multipart GETs with a shared envelope and part retry budget.

use super::*;
use std::fmt::Write;

pub(in crate::helpers) const BATCH_SIZE: usize = 50;
pub(in crate::helpers) type Envelope = Result<(String, Vec<u8>), Failure>;

pub(in crate::helpers) enum Failure {
    Stop(&'static str),
    Retry(&'static str, Option<String>),
}

impl From<&'static str> for Failure {
    fn from(reason: &'static str) -> Self {
        Self::Stop(reason)
    }
}

#[derive(Debug, PartialEq)]
struct Batch {
    pages: Vec<Response>,
    delay: u64,
    unassigned: Option<&'static str>,
}

impl<T: Transport> Session<'_, T> {
    pub(in crate::helpers) async fn batch_pages(
        &mut self,
        endpoint: &str,
        count: usize,
        build: impl Fn(&Self, usize) -> Result<RequestBuilder, &'static str> + Sync,
    ) -> Vec<Response> {
        if let Some(reason) = self.stop_reason {
            return vec![Err(reason); count];
        }
        let mut pages = vec![Err(MALFORMED); count];
        let mut pending: Vec<_> = (0..count).collect();
        for attempt in 0..=client::MAX_RETRIES {
            // Content-IDs are local to this envelope. Map them back to the
            // original list order before selecting any parts for another try.
            let Batch {
                pages: parts,
                delay,
                unassigned,
            } = match self.send_batch(endpoint, &build, &pending, attempt).await {
                Ok(result) => result,
                Err(Failure::Retry(_, after)) if attempt < client::MAX_RETRIES => {
                    let delay = client::compute_retry_delay(after.as_deref(), attempt);
                    tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
                    continue;
                }
                Err(Failure::Stop(TIMEOUT)) => {
                    // Headers arrived, but the missing body could conceal a rejection.
                    self.stop_reason = Some(TIMEOUT);
                    Batch {
                        pages: vec![Err(TIMEOUT); pending.len()],
                        delay: 0,
                        unassigned: None,
                    }
                }
                Err(Failure::Stop(reason) | Failure::Retry(reason, _)) => Batch {
                    pages: vec![Err(reason); pending.len()],
                    delay: 0,
                    unassigned: None,
                },
            };
            // A missing or malformed part could conceal a token rejection.
            self.batch_error = unassigned;
            if parts.contains(&Err(REJECTED)) || unassigned == Some(REJECTED) {
                self.stop_reason = Some(REJECTED);
            } else if parts.contains(&Err(MALFORMED)) || unassigned.is_some() {
                self.stop_reason = Some(MALFORMED);
            }
            for (&index, response) in pending.iter().zip(parts) {
                pages[index] = response;
            }
            pending.retain(|&index| matches!(pages[index], Err(RATE_LIMITED)));
            if self.stop_reason.is_some() || pending.is_empty() || attempt == client::MAX_RETRIES {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
        }
        pages
    }

    async fn send_batch(
        &self,
        endpoint: &str,
        build: &(impl Fn(&Self, usize) -> Result<RequestBuilder, &'static str> + Sync),
        pending: &[usize],
        attempt: u32,
    ) -> Result<Batch, Failure> {
        let boundary = format!("batch_{}", uuid::Uuid::new_v4().simple());
        let mut body = String::new();
        for (index, &original) in pending.iter().enumerate() {
            let request = build(self, original)?
                .build()
                .map_err(|_| "invalid request")?;
            let url = request.url();
            let path = url.path();
            let query = url.query().ok_or("invalid request")?;
            write!(body, "--{boundary}\r\nContent-Type: application/http\r\nContent-ID: <item-{index}>\r\n\r\nGET {path}?{query} HTTP/1.1\r\n\r\n\r\n").unwrap();
        }
        write!(body, "--{boundary}--\r\n").unwrap();
        let request = self
            .authorize(self.client.post(endpoint))
            .header(
                "Content-Type",
                format!("multipart/mixed; boundary={boundary}"),
            )
            .body(body);
        let (content_type, bytes) = self.transport.batch(request).await?;
        parse_batch(&content_type, &bytes, pending.len(), attempt).map_err(Failure::Stop)
    }
}

pub(in crate::helpers) fn check_envelope_status(status: u16) -> Result<(), &'static str> {
    match status {
        200 => Ok(()),
        401 => Err(REJECTED),
        403 => Err("batch access denied"),
        404 => Err("batch endpoint not found"),
        429 => Err("batch rate limited"),
        _ => Err("unexpected batch HTTP status"),
    }
}

fn header<'a>(headers: &'a str, name: &str) -> Result<&'a str, &'static str> {
    let mut values = headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .filter_map(|(key, value)| key.eq_ignore_ascii_case(name).then_some(value.trim()));
    let value = values.next().ok_or(MALFORMED)?;
    if values.next().is_some() {
        return Err(MALFORMED);
    }
    Ok(value)
}

fn part_index(headers: &str, count: usize) -> Option<usize> {
    if !header(headers, "Content-Type")
        .ok()?
        .eq_ignore_ascii_case("application/http")
    {
        return None;
    }
    let id = header(headers, "Content-ID")
        .ok()?
        .strip_prefix("<response-item-")?
        .strip_suffix('>')?;
    let index = id.parse::<usize>().ok()?;
    (index < count && id == index.to_string()).then_some(index)
}

fn split_bytes<'a>(bytes: &'a [u8], delimiter: &[u8]) -> Option<(&'a [u8], &'a [u8])> {
    let pos = bytes
        .windows(delimiter.len())
        .position(|window| window == delimiter)?;
    Some((&bytes[..pos], &bytes[pos + delimiter.len()..]))
}

fn parse_batch(
    content_type: &str,
    bytes: &[u8],
    count: usize,
    attempt: u32,
) -> Result<Batch, &'static str> {
    parse_parts(content_type, bytes, count, attempt, parse_http)
}

// Writes use the same correlation rules, but never enter the read retry loop.
impl<T: Transport> Session<'_, T> {
    pub(in crate::helpers) async fn write_once(
        &mut self,
        endpoint: &str,
        parts: &[String],
    ) -> Vec<Response> {
        let count = parts.len();
        if let Some(reason) = self.stop_reason {
            return vec![Err(reason); count];
        }
        let boundary = format!("batch_{}", uuid::Uuid::new_v4().simple());
        let mut body = String::new();
        for (index, part) in parts.iter().enumerate() {
            write!(body,"--{boundary}\r\nContent-Type: application/http\r\nContent-ID: <item-{index}>\r\n\r\n{part}\r\n").unwrap();
        }
        write!(body, "--{boundary}--\r\n").unwrap();
        let request = self
            .authorize(self.client.post(endpoint))
            .header(
                "Content-Type",
                format!("multipart/mixed; boundary={boundary}"),
            )
            .body(body);
        let result = self
            .transport
            .batch(request)
            .await
            .and_then(|(content_type, bytes)| {
                parse_parts(&content_type, &bytes, count, 0, parse_write).map_err(Failure::Stop)
            });
        match result {
            Ok(batch) => {
                if batch.unassigned == Some(REJECTED) || batch.pages.contains(&Err(REJECTED)) {
                    self.stop_reason = Some(REJECTED)
                }
                self.batch_error = batch.unassigned;
                batch.pages
            }
            Err(Failure::Stop(reason) | Failure::Retry(reason, _)) => {
                if reason == REJECTED {
                    self.stop_reason = Some(reason)
                }
                vec![Err(reason); count]
            }
        }
    }
}

fn parse_parts(
    content_type: &str,
    bytes: &[u8],
    count: usize,
    attempt: u32,
    parse: fn(&str) -> Response,
) -> Result<Batch, &'static str> {
    let (media, params) = content_type.split_once(';').ok_or(MALFORMED)?;
    let (key, value) = params.trim().split_once('=').ok_or(MALFORMED)?;
    let boundary = value.trim_matches('"');
    if !media.trim().eq_ignore_ascii_case("multipart/mixed")
        || !key.eq_ignore_ascii_case("boundary")
        || boundary.is_empty()
        || !boundary.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(MALFORMED);
    }
    let body = bytes.strip_prefix(b"\r\n").unwrap_or(bytes);
    let body = body
        .strip_prefix(format!("--{boundary}\r\n").as_bytes())
        .ok_or(MALFORMED)?;
    let body = body
        .trim_ascii_end()
        .strip_suffix(format!("\r\n--{boundary}--").as_bytes())
        .ok_or(MALFORMED)?;
    let mut results = vec![None; count];
    let mut delay = 0;
    let mut unassigned = None;
    let delimiter = format!("\r\n--{boundary}\r\n");
    let mut remaining = Some(body);
    while let Some(bytes) = remaining.take() {
        let part = if let Some((part, rest)) = split_bytes(bytes, delimiter.as_bytes()) {
            remaining = Some(rest);
            part
        } else {
            bytes
        };
        // Outer framing is intact. An unusable Content-ID invalidates this
        // part only, but we cannot claim a complete scan or send more requests.
        let (headers, http) = split_bytes(part, b"\r\n\r\n").unwrap_or_default();
        let headers = std::str::from_utf8(headers).unwrap_or_default();
        let (http, response) = match std::str::from_utf8(http) {
            Ok(text) => (text, parse(text)),
            Err(_) => {
                // A corrupt body must not obscure a readable rejection status.
                let line = split_bytes(http, b"\r\n")
                    .and_then(|(line, _)| std::str::from_utf8(line).ok())
                    .unwrap_or_default();
                let reason = if matches!(parse_http(line), Err(REJECTED)) {
                    REJECTED
                } else {
                    MALFORMED
                };
                ("", Err(reason))
            }
        };
        let Some(index) = part_index(headers, count) else {
            if matches!(response, Err(REJECTED)) {
                unassigned = Some(REJECTED);
            } else {
                unassigned.get_or_insert(MALFORMED);
            }
            continue;
        };
        let slot = &mut results[index];
        if matches!(response, Err(RATE_LIMITED)) {
            let retry_after = http
                .split_once("\r\n\r\n")
                .and_then(|(headers, _)| header(headers, "Retry-After").ok());
            delay = delay.max(client::compute_retry_delay(retry_after, attempt));
        }
        if slot.is_some() {
            if matches!(response, Err(REJECTED)) || matches!(slot, Some(Err(REJECTED))) {
                *slot = Some(Err(REJECTED));
            } else {
                *slot = Some(Err(MALFORMED));
            }
        } else {
            *slot = Some(response);
        }
    }
    Ok(Batch {
        pages: results
            .into_iter()
            .map(|slot| slot.unwrap_or(Err(MALFORMED)))
            .collect(),
        delay,
        unassigned,
    })
}

fn status_code(http: &str) -> Result<u16, &'static str> {
    let mut status = http
        .lines()
        .next()
        .ok_or(MALFORMED)?
        .split_ascii_whitespace();
    if !matches!(status.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err(MALFORMED);
    }
    let code = status.next().ok_or(MALFORMED)?;
    if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return Err(MALFORMED);
    }
    let code = code.parse().map_err(|_| MALFORMED)?;
    if !(100..=599).contains(&code) {
        return Err(MALFORMED);
    }
    Ok(code)
}

fn parse_write(http: &str) -> Response {
    let code = status_code(http)?;
    if code == 401 {
        return Err(REJECTED);
    }
    let (_, body) = http.split_once("\r\n\r\n").ok_or(MALFORMED)?;
    match code {
        204 if body.trim().is_empty() => Ok(Value::Null),
        200 | 201 => serde_json::from_str::<Value>(body)
            .ok()
            .filter(Value::is_object)
            .ok_or(MALFORMED),
        400 => Err("invalid request"),
        410 => Err("resource gone"),
        409 => Err("already exists"),
        412 => Err("version conflict"),
        _ => Err(check_status(code).unwrap_err()),
    }
}

fn parse_http(http: &str) -> Response {
    check_status(status_code(http)?)?;
    let (_, body) = http.split_once("\r\n\r\n").ok_or(MALFORMED)?;
    serde_json::from_str(body).map_err(|_| MALFORMED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::helpers::tasks::BATCH;
    use serde_json::json;
    use std::{collections::VecDeque, sync::Mutex};

    const TYPE: &str = "multipart/mixed; boundary=\"reply\"";
    const EMPTY: &str = r#"{"kind":"tasks#tasks"}"#;

    #[test]
    fn write_status_distinguishes_empty_success_from_invalid_json() {
        assert_eq!(parse_write("HTTP/1.1 204 OK\r\n\r\n"), Ok(Value::Null));
        assert_eq!(parse_write("HTTP/1.1 401 Unauthorized"), Err(REJECTED));
        for code in [200, 201] {
            assert_eq!(
                parse_write(&format!("HTTP/1.1 {code} OK\r\n\r\nnull")),
                Err(MALFORMED)
            );
        }
    }

    fn reply(parts: &[(usize, u16, &str)]) -> Vec<u8> {
        let mut body = String::new();
        for (index, status, data) in parts {
            write!(body, "--reply\r\nContent-Type: application/http\r\nContent-ID: <response-item-{index}>\r\n\r\nHTTP/1.1 {status} Status\r\nContent-Type: application/json\r\n\r\n{data}\r\n").unwrap();
        }
        body.push_str("--reply--\r\n");
        body.into_bytes()
    }

    #[test]
    fn accepts_google_preamble_and_requires_canonical_response_ids() {
        let body = format!("\r\n--batch_example\r\nContent-Type: application/http\r\nContent-ID: <response-item-0>\r\n\r\nHTTP/1.1 200 OK\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{EMPTY}\r\n--batch_example--\r\n");
        let parse = |s: &str| {
            parse_batch(
                "multipart/mixed; boundary=batch_example",
                s.as_bytes(),
                1,
                0,
            )
        };
        assert_eq!(
            parse(&body).unwrap().pages,
            [Ok(json!({"kind":"tasks#tasks"}))]
        );
        assert_eq!(parse(&format!("\r\n{body}")), Err(MALFORMED));
        for id in ["00", "+0"] {
            assert_eq!(
                parse(&body.replace("item-0", &format!("item-{id}")))
                    .unwrap()
                    .pages,
                [Err(MALFORMED)]
            );
        }
    }

    #[test]
    fn envelope_errors_are_distinct_from_list_errors() {
        assert_eq!(check_envelope_status(200), Ok(()));
        assert_eq!(check_envelope_status(401), Err(REJECTED));
        assert_eq!(check_envelope_status(404), Err("batch endpoint not found"));
        for status in [403, 404, 429, 500] {
            assert_ne!(check_envelope_status(status), check_status(status));
        }
    }

    #[test]
    fn missing_duplicate_unknown_and_malformed_parts_cannot_establish_empty_results() {
        let body = reply(&[
            (2, 200, EMPTY),
            (0, 200, EMPTY),
            (0, 200, EMPTY),
            (3, 200, "bad"),
        ]);
        let pages = parse_batch(TYPE, &body, 4, 0).unwrap().pages;
        assert_eq!(
            pages,
            [
                Err(MALFORMED),
                Err(MALFORMED),
                Ok(json!({"kind":"tasks#tasks"})),
                Err(MALFORMED)
            ]
        );
        assert_eq!(
            parse_batch(TYPE, &body, 2, 0).unwrap().unassigned,
            Some(MALFORMED)
        );
        assert_eq!(
            parse_batch(TYPE, &body[..body.len() - 5], 4, 0),
            Err(MALFORMED)
        );
        assert_eq!(parse_batch("application/json", &body, 4, 0), Err(MALFORMED));
    }

    struct BatchMock(Vec<u8>);

    impl Transport for BatchMock {
        async fn batch(&self, request: RequestBuilder) -> Envelope {
            let request = request.build().unwrap();
            assert_eq!(request.url().as_str(), BATCH);
            assert_eq!(request.method(), "POST");
            assert_eq!(request.headers()["authorization"], "Bearer synthetic");
            assert_eq!(request.headers()["x-goog-user-project"], "project");
            let boundary = request.headers()["content-type"]
                .to_str()
                .unwrap()
                .strip_prefix("multipart/mixed; boundary=")
                .unwrap();
            let body = std::str::from_utf8(request.body().unwrap().as_bytes().unwrap()).unwrap();
            assert!(body.starts_with(&format!("--{boundary}\r\nContent-Type: application/http\r\nContent-ID: <item-0>\r\n\r\nGET /tasks/v1/lists/A%3D/tasks?maxResults=100&showAssigned=true&showCompleted=false HTTP/1.1\r\n\r\n")));
            assert!(body.contains("Content-ID: <item-1>\r\n\r\nGET /tasks/v1/lists/B/tasks?"));
            assert!(body.ends_with(&format!("--{boundary}--\r\n")));
            assert!(!body.contains("synthetic"));
            Ok((TYPE.into(), self.0.clone()))
        }

        async fn send(&self, request: RequestBuilder, retry: bool) -> Response {
            let request = request.build().unwrap();
            assert!(retry);
            assert_eq!(request.headers()["authorization"], "Bearer synthetic");
            assert_eq!(request.headers()["x-goog-user-project"], "project");
            assert!(request.url().as_str().ends_with("&pageToken=a%26b"));
            Ok(
                json!({"kind":"tasks#tasks","items":[{"id":"T","title":"Work","status":"needsAction"}]}),
            )
        }
    }

    fn session<'a, T>(client: &'a Client, transport: &'a T) -> Session<'a, T> {
        Session {
            client,
            transport,
            token: "synthetic",
            quota_project: Some("project"),
            stop_reason: None,
            batch_error: None,
        }
    }

    #[tokio::test]
    async fn batch_matches_ids_and_only_follows_cursors_with_valid_token() {
        let client = Client::new();
        for status in [403, 401] {
            let mock = BatchMock(reply(&[
                (1, status, "{}"),
                (0, 200, r#"{"kind":"tasks#tasks","nextPageToken":"a&b"}"#),
            ]));
            let mut lists = [json!({"id":"A="}), json!({"id":"B"})];
            let mut reader = session(&client, &mock);
            reader.read_lists(&mut lists).await;
            if status == 403 {
                assert_eq!(lists[0]["tasks"][0]["id"], "T");
                assert_eq!(lists[1]["reason"], "access denied");
            } else {
                assert_eq!(lists[0]["reason"], REJECTED);
                assert_eq!(lists[1]["reason"], REJECTED);
                assert_eq!(reader.stop_reason, Some(REJECTED));
            }
        }
    }

    #[tokio::test]
    async fn uncertain_status_keeps_first_page_but_blocks_cursors_and_next_batch() {
        let client = Client::new();
        let first = r#"{"kind":"tasks#tasks","items":[{"id":"saved","title":"Open","status":"needsAction"}],"nextPageToken":"blocked"}"#;
        let malformed = String::from_utf8(reply(&[(0, 200, first), (1, 201, EMPTY)]))
            .unwrap()
            .replace("HTTP/1.1 201", "HTTP/1.1 +200");
        for body in [reply(&[(0, 200, first)]), malformed.into_bytes()] {
            let mock = BatchMock(body);
            let mut reader = session(&client, &mock);
            let mut lists = [json!({"id":"A="}), json!({"id":"B"})];
            reader.read_lists(&mut lists).await;
            assert_eq!(lists[0]["tasks"][0]["id"], "saved");
            assert_eq!(lists[0]["status"], "partial");
            assert_eq!(lists[0]["reason"], MALFORMED);
            assert_eq!(lists[1]["reason"], MALFORMED);
            assert_eq!(reader.stop_reason, Some(MALFORMED));
        }
    }

    #[test]
    fn part_delays_use_longest_header_or_shared_backoff() {
        let body = String::from_utf8(reply(&[(0, 429, "{}"), (1, 429, "{}")])).unwrap();
        for (header, expected) in [("3", 4), ("bad", 4), ("8", 8), ("999", 60)] {
            let bytes = body.replacen(
                "Status\r\n",
                &format!("Status\r\nrEtRy-AfTeR: {header}\r\n"),
                1,
            );
            assert_eq!(
                parse_batch(TYPE, bytes.as_bytes(), 2, 2).unwrap().delay,
                expected
            );
        }
    }

    type Step = (Vec<usize>, Vec<u8>);
    struct Steps(Mutex<VecDeque<Step>>);

    impl Transport for Steps {
        async fn batch(&self, request: RequestBuilder) -> Envelope {
            let (expected, bytes) = self
                .0
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected batch");
            let req = request.build().unwrap();
            let body = std::str::from_utf8(req.body().unwrap().as_bytes().unwrap()).unwrap();
            assert_eq!(body.matches("GET ").count(), expected.len());
            for (index, id) in expected.iter().enumerate() {
                assert!(body.contains(&format!(
                    "Content-ID: <item-{index}>\r\n\r\nGET /tasks/v1/lists/{id}/tasks?"
                )));
            }
            match bytes.as_slice() {
                b"outer 429" => Err(Failure::Retry("batch rate limited", Some("0".into()))),
                b"connection" => Err(Failure::Retry("request failed", None)),
                b"body timeout" => Err(Failure::Stop(TIMEOUT)),
                b"header timeout" => Err(Failure::Retry(TIMEOUT, None)),
                b"outer 401" => Err(Failure::Stop(REJECTED)),
                _ => Ok((TYPE.into(), bytes)),
            }
        }

        async fn send(&self, _: RequestBuilder, _: bool) -> Response {
            panic!("unexpected GET")
        }
    }

    fn throttled(parts: &[(usize, u16, &str)]) -> Vec<u8> {
        String::from_utf8(reply(parts))
            .unwrap()
            .replace("429 Status\r\n", "429 Status\r\nRetry-After: 0\r\n")
            .into_bytes()
    }

    #[tokio::test]
    async fn unassignable_part_preserves_siblings_and_rejection_stops_retries() {
        let body =
            String::from_utf8(reply(&[(0, 200, EMPTY), (1, 200, EMPTY), (2, 200, EMPTY)])).unwrap();
        for bad in [
            "Content-ID: <response-item-9>",
            "Content-ID: <response-item-01>",
            "Other: missing",
            "Content-Type: wrong",
        ] {
            let bytes = body.replace("Content-ID: <response-item-1>", bad);
            let batch = parse_batch(TYPE, bytes.as_bytes(), 3, 0).unwrap();
            assert_eq!(batch.unassigned, Some(MALFORMED));
            assert_eq!(
                batch.pages,
                [
                    Ok(json!({"kind":"tasks#tasks"})),
                    Err(MALFORMED),
                    Ok(json!({"kind":"tasks#tasks"}))
                ]
            );
        }
        let mock = Steps(Mutex::new(VecDeque::from([(
            vec![0, 1, 2],
            throttled(&[
                (0, 401, "{}"),
                (7, 200, EMPTY),
                (1, 429, "{}"),
                (2, 200, EMPTY),
            ]),
        )])));
        let client = Client::new();
        let mut reader = session(&client, &mock);
        let mut lists: Vec<_> = (0..3).map(|id| json!({"id":id.to_string()})).collect();
        reader.read_lists(&mut lists).await;
        assert_eq!(reader.stop_reason, Some(REJECTED));
        assert_eq!(lists[0]["reason"], REJECTED);
        assert_eq!(lists[2]["status"], "complete");
    }

    #[tokio::test]
    async fn invalid_utf8_preserves_siblings_and_blocks_continuations() {
        let first = r#"{"kind":"tasks#tasks","items":[{"id":"saved","title":"Work","status":"needsAction"}],"nextPageToken":"blocked"}"#;
        let client = Client::new();
        for (status, expected) in [(200, MALFORMED), (401, REJECTED)] {
            let mut bytes = reply(&[(0, 200, first), (1, status, "~"), (2, 200, EMPTY)]);
            *bytes.iter_mut().find(|b| **b == b'~').unwrap() = 0xff;
            // Steps rejects every GET and any batch beyond the first one.
            let steps = Steps(Mutex::new(VecDeque::from([(vec![0, 1, 2], bytes)])));
            let mut reader = session(&client, &steps);
            let mut lists: Vec<_> = (0..3).map(|id| json!({"id":id.to_string()})).collect();
            reader.read_lists(&mut lists).await;
            assert!(steps.0.lock().unwrap().is_empty());
            assert_eq!(reader.stop_reason, Some(expected));
            assert_eq!(lists[0]["tasks"][0]["id"], "saved");
            assert_eq!(lists[0]["reason"], expected);
            assert_eq!(lists[1]["reason"], expected);
            assert_eq!(lists[2]["status"], "complete");
        }
    }

    #[tokio::test]
    async fn timed_out_body_stops_cursors_and_later_batches() {
        let mut parts: Vec<_> = (0..BATCH_SIZE).map(|id| (id, 200, EMPTY)).collect();
        parts[0] = (
            0,
            200,
            r#"{"kind":"tasks#tasks","nextPageToken":"blocked"}"#,
        );
        parts[1] = (1, 429, "{}");
        let steps = Steps(Mutex::new(VecDeque::from([
            ((0..BATCH_SIZE).collect(), throttled(&parts)),
            (vec![1], b"body timeout".to_vec()),
        ])));
        let mut lists: Vec<_> = (0..=BATCH_SIZE)
            .map(|id| json!({"id":id.to_string()}))
            .collect();
        let client = Client::new();
        let mut reader = session(&client, &steps);
        reader.read_lists(&mut lists).await;
        assert_eq!(reader.stop_reason, Some(TIMEOUT));
        for index in [0, 1, BATCH_SIZE] {
            assert_eq!(lists[index]["reason"], TIMEOUT);
        }
        assert_eq!(lists[2]["status"], "complete");
        assert!(steps.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn envelope_and_parts_share_one_budget() {
        for (last, reason) in [
            (b"connection".to_vec(), "request failed"),
            (b"header timeout".to_vec(), TIMEOUT),
            (b"outer 429".to_vec(), "batch rate limited"),
            (throttled(&[(0, 429, "{}")]), RATE_LIMITED),
            (b"outer 401".to_vec(), REJECTED),
        ] {
            let steps = Steps(Mutex::new(VecDeque::from([
                (vec![0, 1], b"outer 429".to_vec()),
                (vec![0, 1], throttled(&[(0, 200, EMPTY), (1, 429, "{}")])),
                (vec![1], b"outer 429".to_vec()),
                (vec![1], last),
            ])));
            let mut lists = [json!({"id":"0"}), json!({"id":"1"})];
            let client = Client::new();
            let mut reader = session(&client, &steps);
            reader.read_lists(&mut lists).await;
            assert!(steps.0.lock().unwrap().is_empty());
            assert_eq!(lists[0]["status"], "complete");
            assert_eq!(lists[1]["reason"], reason);
            assert_eq!(reader.stop_reason, (reason == REJECTED).then_some(REJECTED));
        }
    }

    #[tokio::test]
    async fn retry_waits_for_first_backoff() {
        let steps = Steps(Mutex::new(VecDeque::from([
            (vec![0, 1], reply(&[(0, 200, EMPTY), (1, 429, "{}")])),
            (vec![1], reply(&[(0, 200, EMPTY)])),
        ])));
        let mut lists = [json!({"id":"0"}), json!({"id":"1"})];
        let client = Client::new();
        let start = std::time::Instant::now();
        session(&client, &steps).read_lists(&mut lists).await;
        assert!(start.elapsed() >= std::time::Duration::from_secs(1));
        assert_eq!(lists[1]["status"], "complete");
    }

    #[tokio::test]
    async fn selective_retry_preserves_order_and_stops_at_budget() {
        let task = r#"{"kind":"tasks#tasks","items":[{"id":"saved","title":"Open","status":"needsAction"}]}"#;
        let steps = Steps(Mutex::new(VecDeque::from([
            (
                vec![0, 1, 2, 3],
                throttled(&[
                    (3, 429, "{}"),
                    (1, 429, "{}"),
                    (0, 200, EMPTY),
                    (2, 403, "{}"),
                ]),
            ),
            (vec![1, 3], throttled(&[(1, 200, task), (0, 429, "{}")])),
            (vec![1], throttled(&[(0, 429, "{}")])),
            (vec![1], throttled(&[(0, 429, "{}")])),
        ])));
        let mut lists: Vec<_> = (0..4).map(|id| json!({"id":id.to_string()})).collect();
        session(&Client::new(), &steps).read_lists(&mut lists).await;
        assert!(steps.0.lock().unwrap().is_empty());
        assert_eq!(lists[0]["status"], "complete");
        assert_eq!(lists[1]["reason"], RATE_LIMITED);
        assert_eq!(lists[2]["reason"], "access denied");
        assert_eq!(lists[3]["tasks"][0]["id"], "saved");
    }

    #[tokio::test]
    async fn rejection_in_first_or_retry_envelope_stops_later_chunks() {
        for status in [200, 401, 429] {
            let mut parts: Vec<_> = (0..50).map(|id| (id, 200, EMPTY)).collect();
            parts[1] = (1, status, EMPTY);
            parts[2] = (2, 429, "{}");
            let mut steps = VecDeque::from([((0..50).collect(), throttled(&parts))]);
            if status == 429 {
                steps.push_back((vec![1, 2], throttled(&[(0, 401, "{}"), (1, 429, "{}")])));
            } else if status == 200 {
                steps.push_back((vec![2], reply(&[(0, 200, EMPTY)])));
                steps.push_back((vec![50], reply(&[(0, 200, EMPTY)])));
            }
            let mock = Steps(Mutex::new(steps));
            let mut lists: Vec<_> = (0..51).map(|id| json!({"id":id.to_string()})).collect();
            session(&Client::new(), &mock).read_lists(&mut lists).await;
            assert!(mock.0.lock().unwrap().is_empty());
            assert_eq!(lists[0]["status"], "complete");
            if status == 200 {
                assert_eq!(lists[50]["status"], "complete");
            } else {
                assert_eq!(lists[1]["reason"], REJECTED);
                assert_eq!(lists[50]["reason"], REJECTED);
            }
        }
    }
}
