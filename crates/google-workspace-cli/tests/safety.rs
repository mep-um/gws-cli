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

//! Exercise real argument routing with a disposable config and cached Discovery.
#![cfg(not(feature = "require-profile"))]

use serde_json::{json, Value};
use std::{fs, process::Command};

fn invoke(doc: Value, args: &[&str], preview: bool) -> String {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let dir = home.join(".config/gws");
    fs::create_dir_all(dir.join("cache")).unwrap();
    fs::write(dir.join("safety-policy"), "standard\n").unwrap();
    if let Some(name) = doc["name"].as_str() {
        let version = doc["version"].as_str().unwrap();
        fs::write(
            dir.join(format!("cache/{name}_{version}.json")),
            doc.to_string(),
        )
        .unwrap();
    }
    let mut command = Command::new(env!("CARGO_BIN_EXE_gws"));
    command
        .env_clear()
        .current_dir(&home)
        .env("HOME", &home)
        .env("GOOGLE_WORKSPACE_CLI_CONFIG_DIR", &dir)
        .env("GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND", "file")
        .env("GOOGLE_WORKSPACE_CLI_TOKEN", "synthetic")
        .args(args);
    if preview {
        command.arg("--dry-run");
    }
    let result = command.output().unwrap();
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.status.success(), preview, "{output}");
    if preview {
        assert!(output.contains("dry_run"), "{output}");
    }
    output
}

#[test]
fn safety_blocks_discovery_deletion_but_allows_preview() {
    let doc = json!({"name":"drive","version":"v2","rootUrl":"http://127.0.0.1:0/",
        "resources":{"files":{"methods":{"delete":{"id":"drive.files.delete","httpMethod":"DELETE","path":"files/{fileId}"}}}}});
    let args = [
        "drive:v2",
        "files",
        "delete",
        "--params",
        r#"{"fileId":"sample"}"#,
    ];
    let error = invoke(doc.clone(), &args, false);
    assert!(
        error.contains("Safety policy blocks drive.files.delete"),
        "{error}"
    );
    invoke(doc, &args, true);
}

#[test]
fn safety_checks_calendar_helper_and_mixed_workflow_before_writes() {
    let doc = json!({"name":"calendar","version":"v3","rootUrl":"http://127.0.0.1:0/",
        "resources":{"events":{"methods":{"insert":{"id":"calendar.events.insert","httpMethod":"POST","path":"events","scopes":["synthetic"]}}}}});
    let args = [
        "calendar",
        "+insert",
        "--summary",
        "private-example",
        "--start",
        "2026-01-01T01:00:00Z",
        "--end",
        "2026-01-01T02:00:00Z",
        "--attendee",
        "guest@example.org",
    ];
    let error = invoke(doc.clone(), &args, false);
    assert!(
        error.contains("interactive approval for calendar.events.insert"),
        "{error}"
    );
    assert!(!error.contains("private-example"));
    invoke(doc, &args, true);

    let delete = json!({"name":"calendar","version":"v3","rootUrl":"http://127.0.0.1:0/",
        "resources":{"events":{"methods":{"delete":{"id":"calendar.events.delete","httpMethod":"DELETE","path":"calendars/{calendarId}/events/{eventId}"}}}}});
    let args = [
        "calendar",
        "events",
        "delete",
        "--params",
        r#"{"calendarId":"primary","eventId":"sample","sendUpdates":"none"}"#,
    ];
    let error = invoke(delete.clone(), &args, false);
    assert!(
        error.contains("interactive approval for calendar.events.delete"),
        "{error}"
    );
    invoke(delete, &args, true);

    let batch = r#"[{"op":"delete","id":"one","target":"single","sendUpdates":"none"},
        {"op":"delete","id":"two","target":"single","sendUpdates":"externalOnly"}]"#;
    let args = [
        "workflow",
        "+calendar-apply",
        "--account",
        "owner@example.org",
        "--calendar-id",
        "primary",
        "--operations",
        batch,
        "--non-interactive",
    ];
    let error = invoke(Value::Null, &[&args[..], &["--apply"]].concat(), false);
    assert!(
        error.contains("interactive approval for workflow +calendar-apply"),
        "{error}"
    );
    assert!(error.contains("delete events that may have guests"));
    invoke(Value::Null, &args, true);
}

#[test]
fn safety_checks_gmail_multipart_send_without_printing_mail() {
    let send = json!({"id":"gmail.users.messages.send","httpMethod":"POST",
        "path":"users/{userId}/messages/send","supportsMediaUpload":true,
        "mediaUpload":{"protocols":{"simple":{"path":"/upload/users/{userId}/messages/send"}}}});
    let doc = json!({"name":"gmail","version":"v1","rootUrl":"http://127.0.0.1:0/",
        "resources":{"users":{"resources":{"messages":{"methods":{"send":send}}}}}});
    // Supplying a display name avoids the optional send-as identity lookup.
    let args = [
        "gmail",
        "+send",
        "--to",
        "guest@example.org",
        "--from",
        "Owner <owner@example.org>",
        "--subject",
        "private-subject",
        "--body",
        "private-text",
    ];
    let error = invoke(doc.clone(), &args, false);
    assert!(
        error.contains("interactive approval for gmail.users.messages.send"),
        "{error}"
    );
    assert!(!error.contains("private-"));
    invoke(doc, &args, true);
}
