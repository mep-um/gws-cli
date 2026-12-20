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

//! Drive index searches and explicit, bounded follow-up reads.
use super::*;
use reqwest::header::HeaderValue;
mod docs;
mod sheets;

const FILES: &str = "https://www.googleapis.com/drive/v3/files";
const DRIVE_BATCH: &str = "https://www.googleapis.com/batch/drive/v3";
const DOC: &str = "application/vnd.google-apps.document";
const SHEET: &str = "application/vnd.google-apps.spreadsheet";
const SHORTCUT: &str = "application/vnd.google-apps.shortcut";

pub(super) fn options(cmd: Command) -> Command {
    let flag = |key, help: &'static str| {
        Arg::new(key)
            .long(key)
            .action(ArgAction::SetTrue)
            .help(help)
    };
    let repeated =
        |key, help: &'static str| Arg::new(key).long(key).action(ArgAction::Append).help(help);
    cmd.arg(
        Arg::new("folder-id")
            .long("folder-id")
            .help("Limit Drive index searches to direct children"),
    )
    .arg(
        Arg::new("drive-id")
            .long("drive-id")
            .help("Search one shared drive"),
    )
    .arg(flag(
        "name-prefix",
        "Match file name prefixes instead of Drive full text",
    ))
    .arg(flag(
        "resolve-shortcuts",
        "Fetch missing shortcut target metadata in Drive batches",
    ))
    .arg(flag(
        "docs-content",
        "Search the bodies of up to --max indexed Docs",
    ))
    .arg(repeated(
        "document-id",
        "Search this document directly, bypassing Drive (repeatable)",
    ))
    .arg(repeated(
        "spreadsheet-id",
        "Read this spreadsheet directly with --range (repeatable)",
    ))
    .arg(repeated(
        "range",
        "Search an A1 rectangle such as Tab!B2:D8 in each spreadsheet (repeatable)",
    ))
    .arg(flag(
        "formulas",
        "Read Sheets formulas instead of formatted values",
    ))
}

pub(super) struct Plan<'a> {
    service: &'static str,
    query: &'a str,
    max: usize,
    ids: Vec<&'a str>,
    folder: Option<&'a str>,
    drive: Option<&'a str>,
    prefix: bool,
    resolve: bool,
    content: bool,
    ranges: Vec<&'a str>,
    formulas: bool,
}

fn unique<'a>(args: &'a ArgMatches, key: &str) -> Vec<&'a str> {
    let mut seen = HashSet::new();
    args.get_many::<String>(key)
        .into_iter()
        .flatten()
        .map(String::as_str)
        .filter(|v| seen.insert(*v))
        .collect()
}

pub(super) fn plans<'a>(
    args: &'a ArgMatches,
    services: &[&str],
    query: Option<&'a str>,
    max: usize,
) -> Result<Vec<Plan<'a>>, GwsError> {
    let docs = unique(args, "document-id");
    let sheets = unique(args, "spreadsheet-id");
    let ranges = unique(args, "range");
    let folder = args.get_one::<String>("folder-id").map(String::as_str);
    let drive = args.get_one::<String>("drive-id").map(String::as_str);
    let prefix = args.get_flag("name-prefix");
    let resolve = args.get_flag("resolve-shortcuts");
    let content = args.get_flag("docs-content");
    let formulas = args.get_flag("formulas");
    let indexed = services.contains(&"drive")
        || services.contains(&"docs") && docs.is_empty()
        || services.contains(&"sheets") && sheets.is_empty();
    if (!indexed && (prefix || drive.is_some() || folder.is_some()))
        || (resolve && !services.contains(&"drive"))
        || (!services.contains(&"docs") && (content || !docs.is_empty()))
        || (!services.contains(&"sheets") && !ranges.is_empty())
        || (ranges.is_empty() && (formulas || !sheets.is_empty()))
        || docs
            .iter()
            .chain(&sheets)
            .copied()
            .chain(folder)
            .chain(drive)
            .any(|id| safe_id(&json!(id)).is_err())
        || ranges.iter().any(|r| sheets::rectangle(r).is_err())
    {
        return Err(GwsError::Validation("Check file IDs, selected services and bounded A1 ranges. Spreadsheet IDs and formulas require --range. Drive filters require an index search.".into()));
    }
    let mut plans = vec![];
    for (service, ids, content) in [
        ("drive", vec![], false),
        ("docs", docs.clone(), content || !docs.is_empty()),
        ("sheets", sheets, !ranges.is_empty()),
    ] {
        if services.contains(&service) {
            let query = query
                .ok_or_else(|| GwsError::Validation("File searches require --query.".into()))?;
            plans.push(Plan {
                service,
                query,
                max,
                ids,
                folder,
                drive,
                prefix,
                resolve: resolve && service == "drive",
                content,
                ranges: ranges.clone(),
                formulas,
            });
        }
    }
    Ok(plans)
}

#[derive(Default)]
struct Report {
    files: Vec<Value>,
    matches: Vec<Value>,
    errors: Vec<Value>,
    truncated: bool,
    incomplete: bool,
    read: usize,
    ranges_read: usize,
    ranges_clipped: usize,
    // Only explicitly projected fields enter the public report.
    target_headers: HashMap<String, Result<HeaderValue, &'static str>>,
}

impl Report {
    fn add(&mut self, hit: Value, max: usize) {
        if self.matches.len() < max {
            self.matches.push(hit)
        } else {
            self.truncated = true;
        }
    }
}

impl Plan<'_> {
    pub(super) fn service(&self) -> &'static str {
        self.service
    }
    pub(super) fn stages(&self) -> (&'static str, &'static str) {
        match self.service {
            "docs" => ("docs_index", "docs_content"),
            "sheets" => ("sheets_index", "sheets_content"),
            _ => ("drive_index", "drive_shortcuts"),
        }
    }

    fn mime(&self) -> Option<&'static str> {
        match self.service {
            "docs" => Some(DOC),
            "sheets" => Some(SHEET),
            _ => None,
        }
    }

    pub(super) fn preview(&self) -> Value {
        let mut scope = json!({"max":self.max});
        if self.ids.is_empty() {
            scope["index"] = json!({"endpoint":FILES,"field":if self.prefix {"name"} else {"fullText"},"mimeType":self.mime(),"folder":self.folder.is_some(),"sharedDrive":self.drive.is_some()});
        } else {
            scope["directIds"] = json!(self.ids.len());
        }
        if self.resolve {
            scope["shortcutBatch"] = json!(DRIVE_BATCH);
        }
        if self.content {
            scope["content"] = if self.service == "docs" {
                json!({"method":"documents.get","includeTabsContent":true})
            } else {
                json!({"method":"values.batchGet","ranges":self.ranges.len(),"formulas":self.formulas})
            };
        }
        scope
    }

    fn expression(&self) -> String {
        let field = if self.prefix { "name" } else { "fullText" };
        let escaped = self.query.replace('\\', "\\\\").replace('\'', "\\'");
        let mut q = format!("trashed = false and {field} contains '{escaped}'");
        if let Some(folder) = self.folder {
            q.push_str(&format!(" and '{folder}' in parents"));
        }
        if let Some(mime) = self.mime() {
            q.push_str(&format!(" and mimeType = '{mime}'"));
        }
        q
    }

    async fn list(
        &self,
        session: &mut Session<'_, impl Transport>,
        report: &mut Report,
    ) -> Result<(), &'static str> {
        let mut seen = HashSet::new();
        let mut cursors = HashSet::new();
        let mut cursor = None;
        let q = self.expression();
        let fields = if self.resolve {
            "kind,nextPageToken,incompleteSearch,files(id,name,mimeType,shortcutDetails(targetId,targetMimeType,targetResourceKey))"
        } else {
            "kind,nextPageToken,incompleteSearch,files(id,name,mimeType,shortcutDetails(targetId,targetMimeType))"
        };
        loop {
            let mut request = session.client.get(FILES).query(&[
                ("q", q.as_str()),
                (
                    "pageSize",
                    &(self.max - report.files.len()).min(100).to_string(),
                ),
                ("fields", fields),
                ("supportsAllDrives", "true"),
                ("includeItemsFromAllDrives", "true"),
                (
                    "corpora",
                    if self.drive.is_some() {
                        "drive"
                    } else {
                        "user"
                    },
                ),
            ]);
            if let Some(id) = self.drive {
                request = request.query(&[("driveId", id)]);
            }
            if let Some(token) = cursor {
                request = request.query(&[("pageToken", token)]);
            }
            let page = session.get(request).await?;
            if !page.is_object()
                || page.get("kind").is_some_and(|k| k != "drive#fileList")
                || page.get("error").is_some()
            {
                return Err(MALFORMED);
            }
            if let Some(flag) = page.get("incompleteSearch") {
                report.incomplete |= flag.as_bool().ok_or(MALFORMED)?;
            }
            let files = match page.get("files") {
                Some(files) => files.as_array().ok_or(MALFORMED)?.as_slice(),
                None if page["kind"] == "drive#fileList" => &[],
                None => return Err(MALFORMED),
            };
            for file in files {
                let Ok(id) = safe_id(&file["id"]) else {
                    report
                        .errors
                        .push(json!({"stage":"index","reason":MALFORMED}));
                    continue;
                };
                if !file["name"].is_string()
                    || !file["mimeType"].is_string()
                    || self.mime().is_some_and(|mime| file["mimeType"] != mime)
                {
                    report
                        .errors
                        .push(json!({"stage":"index","reason":MALFORMED}));
                    continue;
                }
                if !seen.insert(id.to_owned()) {
                    continue;
                }
                if report.files.len() == self.max {
                    report.truncated = true;
                    break;
                }
                let mut entry = metadata_fields(file);
                if file["mimeType"] == SHORTCUT {
                    let details = &file["shortcutDetails"];
                    if let Ok(target) = safe_id(&details["targetId"]) {
                        entry["shortcutDetails"] = json!({"targetId":target,"targetMimeType":details["targetMimeType"].as_str()});
                        if self.resolve {
                            if let Some(key) = details.get("targetResourceKey") {
                                report
                                    .target_headers
                                    .insert(target.to_owned(), resource_header(target, key));
                            }
                        }
                    }
                }
                report.files.push(entry);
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
            if report.files.len() == self.max {
                report.truncated = true;
                return Ok(());
            }
            cursor = Some(next.to_owned());
        }
    }

    pub(super) async fn run(&self, session: &mut Session<'_, impl Transport>) -> Value {
        let mut report = Report::default();
        let (index_stage, detail_stage) = self.stages();
        if self.ids.is_empty() {
            if let Err(reason) = timed(index_stage, self.list(session, &mut report)).await {
                report.errors.push(json!({"stage":"index","reason":reason}));
            }
            if report.incomplete {
                report
                    .errors
                    .push(json!({"stage":"index","reason":"incompleteSearch"}));
            }
        } else {
            report.truncated = self.ids.len() > self.max;
            report.files = self
                .ids
                .iter()
                .take(self.max)
                .map(|id| json!({"id":id}))
                .collect();
        }
        if self.resolve {
            timed(detail_stage, resolve(session, &mut report)).await;
        }
        if self.content {
            for index in 0..report.files.len() {
                if report.matches.len() == self.max {
                    report.truncated = true;
                    break;
                }
                let id = report.files[index]["id"].as_str().unwrap().to_owned();
                let previous_errors = report.errors.len();
                let result = if self.service == "docs" {
                    timed(detail_stage, docs::search(self, session, &id, &mut report)).await
                } else {
                    timed(
                        detail_stage,
                        sheets::search(self, session, &id, &mut report),
                    )
                    .await
                };
                match result {
                    Ok(()) if report.errors.len() == previous_errors => report.read += 1,
                    Ok(()) => {}
                    Err(reason) => report
                        .errors
                        .push(json!({"stage":"content","id":id,"reason":reason})),
                }
            }
        }
        let status = if !report.errors.is_empty() {
            if report.read > 0
                || report.ranges_read > 0
                || report.ranges_clipped > 0
                || !report.matches.is_empty()
                || (!self.content && !report.files.is_empty())
            {
                "partial"
            } else {
                "blocked"
            }
        } else if report.truncated {
            "truncated"
        } else {
            "complete"
        };
        let mut result = json!({"status":status,"scope":self.preview(),"files":report.files,"matches":report.matches,"filesRead":report.read,"truncated":report.truncated,"incompleteSearch":report.incomplete,"errors":report.errors});
        if self.service == "sheets" && self.content {
            result["rangesRead"] = json!(report.ranges_read);
            result["rangesClipped"] = json!(report.ranges_clipped);
        }
        result
    }
}

fn metadata_fields(file: &Value) -> Value {
    json!({"id":file["id"],"name":file["name"],"mimeType":file["mimeType"]})
}

fn resource_header(target: &str, key: &Value) -> Result<HeaderValue, &'static str> {
    let key = safe_id(key)?;
    let mut header = HeaderValue::from_str(&format!("{target}/{key}")).map_err(|_| MALFORMED)?;
    header.set_sensitive(true);
    Ok(header)
}

fn target_request(session: &Session<'_, impl Transport>, id: &str) -> reqwest::RequestBuilder {
    let path = validate::encode_path_segment(id);
    session.client.get(format!("{FILES}/{path}")).query(&[
        ("supportsAllDrives", "true"),
        ("fields", "id,name,mimeType"),
    ])
}

fn target_metadata(id: &str, file: Value) -> Response {
    if file["id"] == id
        && file["name"].is_string()
        && file["mimeType"].is_string()
        && file.get("error").is_none()
    {
        Ok(metadata_fields(&file))
    } else {
        Err(MALFORMED)
    }
}

async fn resolve(session: &mut Session<'_, impl Transport>, report: &mut Report) {
    let mut known = HashMap::new();
    for file in &report.files {
        known.insert(
            file["id"].as_str().unwrap().to_owned(),
            Ok(metadata_fields(file)),
        );
    }
    let mut pending = vec![];
    let mut seen = HashSet::new();
    for file in &report.files {
        if file["mimeType"] != SHORTCUT {
            continue;
        }
        match safe_id(&file["shortcutDetails"]["targetId"]) {
            Ok(id) if !known.contains_key(id) && seen.insert(id) => {
                if let Some(header) = report.target_headers.remove(id) {
                    let result = match header {
                        Ok(header) => {
                            let request = target_request(session, id)
                                .header("X-Goog-Drive-Resource-Keys", header);
                            session
                                .get(request)
                                .await
                                .and_then(|file| target_metadata(id, file))
                        }
                        Err(reason) => Err(reason),
                    };
                    known.insert(id.to_owned(), result);
                } else {
                    pending.push(id)
                }
            }
            Err(reason) => report
                .errors
                .push(json!({"stage":"shortcut","id":file["id"],"reason":reason})),
            _ => {}
        }
    }
    for chunk in pending.chunks(batch::BATCH_SIZE) {
        let parts = session
            .batch_pages(DRIVE_BATCH, chunk.len(), |s, i| {
                Ok(target_request(s, chunk[i]))
            })
            .await;
        for (&id, part) in chunk.iter().zip(parts) {
            known.insert(
                id.to_owned(),
                part.and_then(|file| target_metadata(id, file)),
            );
        }
        if let Some(reason) = session.batch_error.take() {
            report
                .errors
                .push(json!({"stage":"shortcutBatch","reason":reason}));
        }
    }
    for file in &mut report.files {
        if file["mimeType"] != SHORTCUT {
            continue;
        }
        if let Ok(id) = safe_id(&file["shortcutDetails"]["targetId"]) {
            match &known[id] {
                Ok(target) => file["target"] = target.clone(),
                Err(reason) => report
                    .errors
                    .push(json!({"stage":"shortcut","id":file["id"],"reason":reason})),
            }
        }
    }
}

// Bound the excerpt in Unicode characters and keep the match in view even
// when lowercasing expands a code point.
fn excerpt(text: &str, query: &str) -> Option<String> {
    let normalize = |s: &str| s.chars().flat_map(char::to_lowercase).collect::<String>();
    let offset = normalize(text).find(&normalize(query))?;
    let mut bytes = 0;
    let mut start = 0usize;
    for c in text.chars() {
        bytes += c.to_lowercase().map(char::len_utf8).sum::<usize>();
        if bytes > offset {
            break;
        }
        start += 1;
    }
    Some(
        text.chars()
            .skip(start.saturating_sub(60))
            .take(180)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::excerpt;
    #[test]
    fn lowercase_matches_without_word_context_and_retains_original_offsets() {
        let text = format!("{}ΟΣ", "İ".repeat(200));
        assert_eq!(excerpt(&text, "Σ"), Some(format!("{}ΟΣ", "İ".repeat(59))));
    }
}
