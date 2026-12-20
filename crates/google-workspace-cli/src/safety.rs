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

//! Opt-in checks on resolved Discovery operations and Calendar workflow writes.
use crate::{auth_commands, discovery::RestMethod, error::GwsError};
use serde_json::{Map, Value};
use std::{
    fs,
    io::{self, IsTerminal, Write},
    path::Path,
};

pub(crate) fn enabled(dir: &Path) -> Result<bool, GwsError> {
    let path = dir.join("safety-policy");
    let invalid = || GwsError::Validation("Cannot read a valid standard safety-policy.".into());
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound && crate::profile::active().is_none() => {
            return Ok(false)
        }
        Ok(meta) if meta.is_file() && meta.len() <= 10 => {}
        _ => return Err(invalid()),
    }
    match fs::read(path).map_err(|_| invalid())?.as_slice() {
        b"standard" | b"standard\n" | b"standard\r\n" => Ok(true),
        _ => Err(invalid()),
    }
}

#[derive(Debug, PartialEq)]
enum Action {
    Allow,
    Block,
    Confirm(&'static str),
}

use Action::*;

// Only recognize unambiguous additive edits. A new request kind, a malformed
// union or one destructive item anywhere in the batch requires approval.
fn additive_batch(id: &str, body: &Value) -> bool {
    body["requests"].as_array().is_some_and(|requests| {
        !requests.is_empty()
            && requests.iter().all(|request| {
                let Some(obj) = request.as_object().filter(|o| o.len() == 1) else {
                    return false;
                };
                let (kind, payload) = obj.iter().next().unwrap();
                payload.is_object()
                    && matches!(
                        (id, kind.as_str()),
                        (
                            "docs.documents.batchUpdate",
                            "insertText" | "insertTable" | "insertInlineImage" | "insertPageBreak"
                        ) | (
                            "sheets.spreadsheets.batchUpdate",
                            "addSheet" | "appendCells" | "appendDimension" | "insertDimension"
                        ) | (
                            "slides.presentations.batchUpdate",
                            "createSlide" | "createShape" | "insertText" | "createImage"
                        )
                    )
            })
    })
}

fn classify(id: &str, params: &Map<String, Value>, body: &Value) -> Action {
    match id {
        "gmail.users.messages.delete"
        | "gmail.users.messages.batchDelete"
        | "gmail.users.threads.delete"
        | "gmail.users.drafts.delete"
        | "calendar.calendars.clear"
        | "calendar.calendars.delete"
        | "drive.files.delete"
        | "drive.files.emptyTrash"
        | "drive.drives.delete"
        | "drive.teamdrives.delete"
        | "drive.revisions.delete" => Block,
        "calendar.acl.insert"
        | "calendar.acl.delete"
        | "calendar.acl.patch"
        | "calendar.acl.update" => Block,
        "calendar.events.delete" => Confirm("delete an event that may have guests"),
        "gmail.users.messages.send" | "gmail.users.drafts.send" => Confirm("send email"),
        "people.people.batchDeleteContacts" => Confirm("delete contacts"),
        "people.contactGroups.delete"
            if params.iter().any(|(key, value)| {
                key.replace('_', "").eq_ignore_ascii_case("deleteContacts")
                    && (key != "deleteContacts" || (value != false && value != "false"))
            }) =>
        {
            Confirm("delete contacts with their group")
        }
        "drive.revisions.update" | "drive.revisions.patch" => {
            Confirm("change a potentially public file revision")
        }
        "calendar.events.insert"
        | "calendar.events.patch"
        | "calendar.events.update"
        | "calendar.events.move"
        | "calendar.events.import"
        | "calendar.events.quickAdd" => {
            let quiet = match params.get("sendUpdates") {
                Some(value) => value == "none",
                None => id == "calendar.events.insert",
            };
            let guests = body.as_object().is_some_and(|obj| {
                obj.keys().any(|k| {
                    let key = k.replace('_', "").to_ascii_lowercase();
                    key.starts_with("attendee")
                        || key.starts_with("guest")
                        || matches!(
                            key.as_str(),
                            "organizer" | "outofofficeproperties" | "focustimeproperties"
                        )
                        || (key == "eventtype"
                            && matches!(obj[k].as_str(), Some("outOfOffice" | "focusTime")))
                })
            });
            let ambiguous = params.keys().any(|key| {
                let normalized = key.replace('_', "").to_ascii_lowercase();
                normalized == "sendnotifications"
                    || (normalized == "sendupdates" && key != "sendUpdates")
            });
            if !quiet
                || ambiguous
                || guests
                || matches!(
                    id,
                    "calendar.events.update" | "calendar.events.move" | "calendar.events.quickAdd"
                )
            {
                Confirm("change guests or send event updates")
            } else {
                Allow
            }
        }
        "drive.permissions.create"
        | "drive.permissions.insert"
        | "drive.permissions.update"
        | "drive.permissions.patch" => {
            // Existing public grants can be changed without specifying type.
            if matches!(id, "drive.permissions.update" | "drive.permissions.patch")
                || !matches!(body["type"].as_str(), Some("user" | "group" | "domain"))
                || !matches!(
                    body["role"].as_str(),
                    Some("reader" | "commenter" | "writer" | "organizer" | "fileOrganizer")
                )
                || body.as_object().is_some_and(|obj| {
                    obj.keys()
                        .any(|k| k.replace('_', "").eq_ignore_ascii_case("pendingOwner"))
                })
                || params
                    .keys()
                    .any(|k| k.replace('_', "").eq_ignore_ascii_case("transferOwnership"))
            {
                Confirm("change public access or ownership")
            } else {
                Allow
            }
        }
        "sheets.spreadsheets.batchUpdate"
        | "slides.presentations.batchUpdate"
        | "docs.documents.batchUpdate"
            if !additive_batch(id, body) =>
        {
            Confirm("apply potentially destructive edits")
        }
        "sheets.spreadsheets.values.append"
            if !params
                .get("insertDataOption")
                .is_some_and(|value| value == "INSERT_ROWS")
                || params.keys().any(|key| {
                    key != "insertDataOption"
                        && key
                            .replace('_', "")
                            .eq_ignore_ascii_case("insertDataOption")
                }) =>
        {
            Confirm("append with possible overwrite")
        }
        "sheets.spreadsheets.values.update"
            if !body["values"].as_array().is_some_and(|rows| {
                rows.len() == 1
                    && rows[0].as_array().is_some_and(|cells| {
                        cells.len() == 1 && !cells[0].is_array() && !cells[0].is_object()
                    })
            }) =>
        {
            Confirm("overwrite spreadsheet values")
        }
        "sheets.spreadsheets.values.batchUpdate"
        | "sheets.spreadsheets.values.batchUpdateByDataFilter"
        | "sheets.spreadsheets.values.batchClear"
        | "sheets.spreadsheets.values.batchClearByDataFilter"
        | "sheets.spreadsheets.values.clear" => Confirm("overwrite or clear spreadsheet values"),
        _ => Allow,
    }
}

// Never print arbitrary request bodies, mail headers, query strings or tokens.
fn label(value: &str) -> String {
    value
        .chars()
        .take(96)
        .flat_map(char::escape_default)
        .collect()
}

fn approve(
    method: &str,
    reason: &str,
    target: &str,
    non_interactive: bool,
) -> Result<(), GwsError> {
    let denied = || {
        GwsError::Validation(format!(
            "Safety policy requires interactive approval for {method} ({reason})."
        ))
    };
    let stdin = io::stdin();
    let mut stderr = io::stderr().lock();
    if non_interactive || !stdin.is_terminal() || !stderr.is_terminal() {
        return Err(denied());
    }
    let challenge = format!("{:08x}", rand::random::<u32>());
    write!(
        stderr,
        "{method} ({reason}) {target}\nType {challenge} to approve this invocation: "
    )
    .map_err(|_| denied())?;
    stderr.flush().map_err(|_| denied())?;
    let mut answer = String::new();
    stdin.read_line(&mut answer).map_err(|_| denied())?;
    if answer.trim_end_matches(['\r', '\n']) != challenge {
        return Err(denied());
    }
    Ok(())
}

pub(crate) fn check(
    service: &str,
    method: &RestMethod,
    params: &Map<String, Value>,
    body: Option<&Value>,
    is_upload: bool,
) -> Result<(), GwsError> {
    if method.http_method == "GET" || !enabled(&auth_commands::config_dir())? {
        return Ok(());
    }
    let id = method
        .id
        .as_deref()
        .filter(|id| id.split_once('.').is_some_and(|(name, _)| name == service))
        .ok_or_else(|| GwsError::Validation("Safety policy cannot identify this write.".into()))?;
    let body = body.unwrap_or(&Value::Null);
    let action = if is_upload && matches!(id, "drive.files.update" | "drive.files.patch") {
        Confirm("replace file contents")
    } else {
        classify(id, params, body)
    };
    match action {
        Allow => Ok(()),
        Block => Err(GwsError::Validation(format!(
            "Safety policy blocks {}.",
            label(id)
        ))),
        Confirm(reason) => {
            let mut target = String::new();
            for key in [
                "userId",
                "calendarId",
                "eventId",
                "fileId",
                "permissionId",
                "revisionId",
                "resourceName",
                "documentId",
                "spreadsheetId",
                "presentationId",
            ] {
                if let Some(value) = params.get(key).and_then(Value::as_str) {
                    target.push_str(&format!(" {key}={}", label(value)));
                }
            }
            for key in ["id", "threadId"] {
                if let Some(value) = body[key].as_str() {
                    target.push_str(&format!(" {key}={}", label(value)));
                }
            }
            for key in ["requests", "resourceNames", "ranges", "data"] {
                if let Some(items) = body[key].as_array() {
                    target.push_str(&format!(" {key}={}", items.len()));
                }
            }
            approve(&label(id), reason, &target, false)
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum CalendarDeletes {
    Cleared,
    InspectGuests { non_interactive: bool },
}

pub(crate) fn calendar_batch(
    calendar: &str,
    total: usize,
    notifying: usize,
    deletes: usize,
    non_interactive: bool,
) -> Result<CalendarDeletes, GwsError> {
    if !enabled(&auth_commands::config_dir())? {
        return Ok(CalendarDeletes::Cleared);
    }
    if notifying == 0 {
        return Ok(CalendarDeletes::InspectGuests { non_interactive });
    }
    // Obtain one approval for the entire invocation before authentication.
    let reason = if deletes > 0 {
        "send event updates and delete events that may have guests"
    } else {
        "send event updates"
    };
    approve(
        "workflow +calendar-apply",
        reason,
        &format!(
            "calendarId={} operations={total} notifying={notifying} deletes={deletes}",
            label(calendar)
        ),
        non_interactive,
    )?;
    Ok(CalendarDeletes::Cleared)
}

pub(crate) fn approve_guest_deletes(
    calendar: &str,
    total: usize,
    risky_deletes: usize,
    non_interactive: bool,
) -> Result<(), GwsError> {
    approve(
        "workflow +calendar-apply",
        "delete events that may have guests",
        &format!(
            "calendarId={} operations={total} possibleGuestDeletes={risky_deletes}",
            label(calendar)
        ),
        non_interactive,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn marker_is_explicit_and_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("safety-policy");
        assert!(!enabled(&root).unwrap());
        for text in ["standard", "standard\n", "standard\r\n"] {
            fs::write(&path, text).unwrap();
            assert!(enabled(&root).unwrap());
        }
        for text in ["", "standard ", "standard\nextra", "disabled"] {
            fs::write(&path, text).unwrap();
            assert!(enabled(&root).is_err());
        }
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(enabled(&root).is_err());
    }

    #[test]
    fn permanent_deletions_and_acl_writes_are_blocked() {
        for id in [
            "gmail.users.messages.delete",
            "gmail.users.messages.batchDelete",
            "gmail.users.threads.delete",
            "gmail.users.drafts.delete",
            "drive.files.delete",
            "drive.files.emptyTrash",
            "drive.drives.delete",
            "drive.teamdrives.delete",
            "drive.revisions.delete",
            "calendar.calendars.clear",
            "calendar.calendars.delete",
            "calendar.acl.insert",
            "calendar.acl.delete",
            "calendar.acl.update",
            "calendar.acl.patch",
        ] {
            assert_eq!(classify(id, &Map::new(), &Value::Null), Block, "{id}");
        }
        for id in [
            "calendar.acl.watch",
            "tasks.tasklists.delete",
            "tasks.tasks.delete",
            "gmail.users.messages.trash",
            "gmail.users.drafts.create",
            "drive.files.update",
            "people.people.deleteContact",
        ] {
            assert_eq!(classify(id, &Map::new(), &Value::Null), Allow, "{id}");
        }
    }

    fn confirm(id: &str, params: Value, body: Value) {
        assert!(
            matches!(classify(id, params.as_object().unwrap(), &body), Confirm(_)),
            "{id}"
        );
    }

    #[test]
    fn sends_sharing_and_event_changes() {
        for id in [
            "gmail.users.messages.send",
            "gmail.users.drafts.send",
            "people.people.batchDeleteContacts",
            "drive.permissions.patch",
            "drive.permissions.update",
            "sheets.spreadsheets.values.batchClear",
            "sheets.spreadsheets.values.batchUpdateByDataFilter",
        ] {
            confirm(id, json!({}), Value::Null);
        }
        let update = "sheets.spreadsheets.values.update";
        assert_eq!(
            classify(update, &Map::new(), &json!({"values":[[42]]})),
            Allow
        );
        confirm(update, json!({}), json!({"values":[[1,2]]}));
        confirm(update, json!({}), Value::Null);
        let share = "drive.permissions.create";
        let user = json!({"type":"user","role":"writer"});
        assert_eq!(classify(share, &Map::new(), &user), Allow);
        confirm(share, json!({"transferOwnership":"true"}), user);
        confirm(share, json!({}), json!({"type":"anyone","role":"reader"}));
        confirm(share, json!({}), json!({"type":"user","role":"owner"}));
        let patch = "calendar.events.patch";
        let quiet = json!({"sendUpdates":"none"});
        assert_eq!(
            classify(patch, quiet.as_object().unwrap(), &json!({"summary":"x"})),
            Allow
        );
        assert_eq!(
            classify("calendar.events.insert", &Map::new(), &json!({})),
            Allow
        );
        confirm("calendar.events.delete", quiet.clone(), Value::Null);
        confirm("calendar.events.delete", json!({}), Value::Null);
        confirm(patch, quiet.clone(), json!({"attendees":[]}));
        confirm("calendar.events.insert", quiet, json!({"attendees":[{}]}));
        confirm(
            patch,
            json!({"sendUpdates":"none","sendNotifications":true}),
            json!({}),
        );
        confirm(patch, json!({"sendUpdates":"externalOnly"}), json!({}));
        confirm(patch, json!({}), json!({}));
        confirm(
            "calendar.events.insert",
            json!({"send_updates":"all"}),
            json!({}),
        );
    }

    #[test]
    fn publication_group_deletion_and_automatic_declines() {
        for id in ["drive.revisions.update", "drive.revisions.patch"] {
            confirm(
                id,
                json!({}),
                json!({"published":true,"publishedOutsideDomain":true}),
            );
        }
        let group = "people.contactGroups.delete";
        for params in [
            json!({}),
            json!({"deleteContacts":false}),
            json!({"deleteContacts":"false"}),
        ] {
            assert_eq!(
                classify(group, params.as_object().unwrap(), &Value::Null),
                Allow
            );
        }
        for params in [
            json!({"deleteContacts":true}),
            json!({"deleteContacts":"true"}),
            json!({"deleteContacts":null}),
            json!({"deleteContacts":false,"delete_contacts":"true"}),
        ] {
            confirm(group, params, Value::Null);
        }
        for id in ["calendar.events.insert", "calendar.events.patch"] {
            for key in [
                "outOfOfficeProperties",
                "focusTimeProperties",
                "focus_time_properties",
            ] {
                confirm(
                    id,
                    json!({"sendUpdates":"none"}),
                    json!({(key):{"autoDeclineMode":"declineAllConflictingInvitations"}}),
                );
            }
            confirm(
                id,
                json!({"sendUpdates":"none"}),
                json!({"eventType":"outOfOffice"}),
            );
        }
    }

    #[test]
    fn append_requires_unambiguous_insert_rows() {
        let id = "sheets.spreadsheets.values.append";
        let insert = json!({"insertDataOption":"INSERT_ROWS"});
        assert_eq!(
            classify(id, insert.as_object().unwrap(), &Value::Null),
            Allow
        );
        for params in [
            json!({}),
            json!({"insertDataOption":"OVERWRITE"}),
            json!({"insertDataOption":["INSERT_ROWS"]}),
            json!({"insertDataOption":"INSERT_ROWS","insert_data_option":"OVERWRITE"}),
        ] {
            confirm(id, params, Value::Null);
        }
    }

    #[test]
    fn all_batch_members_must_be_additive() {
        for (id, safe, risky) in [
            ("sheets.spreadsheets.batchUpdate", "addSheet", "deleteSheet"),
            (
                "slides.presentations.batchUpdate",
                "createSlide",
                "deleteObject",
            ),
            (
                "docs.documents.batchUpdate",
                "insertText",
                "deleteContentRange",
            ),
            ("docs.documents.batchUpdate", "insertText", "replaceAllText"),
        ] {
            assert_eq!(
                classify(id, &Map::new(), &json!({"requests":[{(safe):{}}]})),
                Allow
            );
            for body in [
                json!({"requests":[{(safe):{}},{(risky):{}}]}),
                json!({"requests":[{(safe):{},(risky):{}}]}),
                json!({"requests":[{"unknown":{}}]}),
                json!({"requests":[]}),
                json!({}),
                Value::Null,
            ] {
                confirm(id, json!({}), body);
            }
        }
        assert_eq!(label("x\n\u{1b}"), r"x\n\u{1b}");
    }
}
