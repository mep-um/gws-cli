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

use super::*;

fn args(services: &str, extra: &[&str]) -> ArgMatches {
    command()
        .try_get_matches_from(
            [
                "+search",
                "--account",
                "reader@example.invalid",
                "--services",
                services,
            ]
            .into_iter()
            .chain(extra.iter().copied()),
        )
        .unwrap()
}

async fn run(mock: &Mock, service: &str, extra: &[&str], max: usize) -> Value {
    let client = read_client(None).unwrap();
    let mut session = Session::new(&client, mock, "synthetic", None);
    let args = args(service, extra);
    let plans = files::plans(&args, &[service], Some("needle"), max).unwrap();
    let file = &plans[0];
    timed(file.service(), file.run(&mut session)).await
}

#[tokio::test]
async fn index_pages_preserve_distinct_ids_and_report_incomplete_search() {
    let file = |id: &str| json!({"id":id,"name":"same","mimeType":"text/plain"});
    let mock = Mock::new(
        vec![
            Ok(json!({"files":[file("a")],"nextPageToken":"next","incompleteSearch":true})),
            Ok(json!({"files":[file("a"),file("b")]})),
        ],
        vec![],
    );
    let client = read_client(None).unwrap();
    let mut session = Session::new(&client, &mock, "synthetic", None);
    let args = args(
        "drive",
        &[
            "--folder-id",
            "folder",
            "--drive-id",
            "shared",
            "--name-prefix",
        ],
    );
    let plan = files::plans(&args, &["drive"], Some("a'b\\c"), 10).unwrap();
    let result = plan[0].run(&mut session).await;
    assert_eq!(result["files"], json!([file("a"), file("b")]));
    assert_eq!(result["status"], "partial");
    assert_eq!(result["incompleteSearch"], true);
    let requests = mock.requests.lock().unwrap();
    let pairs: HashMap<_, _> = requests[1].url().query_pairs().collect();
    assert_eq!(
        pairs["q"],
        r"trashed = false and name contains 'a\'b\\c' and 'folder' in parents"
    );
    assert_eq!(pairs["corpora"], "drive");
    assert_eq!(pairs["driveId"], "shared");
    assert_eq!(pairs["pageToken"], "next");
    assert_eq!(pairs["supportsAllDrives"], "true");
    assert_eq!(pairs["includeItemsFromAllDrives"], "true");
}

#[tokio::test]
async fn index_empty_malformed_and_capped_are_distinct() {
    let file = json!({"id":"a","name":"a","mimeType":"text/plain"});
    for (page, status) in [
        (json!({"kind":"drive#fileList"}), "complete"),
        (json!({"files":[]}), "complete"),
        (json!({"kind":"wrong","files":[]}), "blocked"),
        (json!({}), "blocked"),
        (json!({"files":[{"id":"../bad"}]}), "blocked"),
        (json!({"files":[file],"nextPageToken":"next"}), "truncated"),
    ] {
        let mock = Mock::new(vec![Ok(page)], vec![]);
        let result = run(&mock, "drive", &[], 1).await;
        assert_eq!(result["status"], status);
    }
}

#[tokio::test]
async fn shortcuts_keep_their_ids_and_share_missing_metadata() {
    let link = |id: &str| json!({"id":id,"name":"link","mimeType":"application/vnd.google-apps.shortcut","shortcutDetails":{"targetId":"target"}});
    let page = json!({"files":[link("a"),link("b")]});
    let target = json!({"id":"target","name":"source","mimeType":"text/plain"});
    let batch=format!("--test\r\nContent-Type: application/http\r\nContent-ID: <response-item-0>\r\n\r\nHTTP/1.1 200 OK\r\n\r\n{target}\r\n--test--\r\n");
    let mock = Mock::new(vec![Ok(page)], vec![batch.into_bytes()]);
    let result = run(&mock, "drive", &["--resolve-shortcuts"], 10).await;
    assert_eq!(result["status"], "complete");
    assert_eq!(result["files"][0]["id"], "a");
    assert_eq!(result["files"][1]["target"], target);
    let requests = mock.requests.lock().unwrap();
    let body = std::str::from_utf8(requests[1].body().unwrap().as_bytes().unwrap()).unwrap();
    assert_eq!(body.matches("/files/target").count(), 1);
}

#[tokio::test]
async fn documents_match_across_runs_in_nested_table_and_keep_location() {
    let heading = json!({"paragraph":{"paragraphStyle":{"namedStyleType":"HEADING_2"},"elements":[{"textRun":{"content":"Topic\n"}}]}});
    let paragraph = json!({"startIndex":15,"paragraph":{"elements":[{"textRun":{"content":"NEE"}},{"textRun":{"content":"dle"}}]}});
    let table = json!({"table":{"tableRows":[{"tableCells":[{"content":[paragraph]}]}]}});
    let child = json!({"tabProperties":{"title":"Nested","tabId":"child"},"documentTab":{"body":{"content":[heading,table]}}});
    let doc = json!({"documentId":"d","tabs":[{"tabProperties":{"title":"Main","tabId":"root"},"documentTab":{"body":{"content":[]}},"childTabs":[child]}]});
    let mock = Mock::new(vec![Ok(doc), Err("access denied")], vec![]);
    let result = run(
        &mock,
        "docs",
        &[
            "--document-id",
            "d",
            "--document-id",
            "d",
            "--document-id",
            "other",
        ],
        10,
    )
    .await;
    assert_eq!(result["status"], "partial");
    assert_eq!(
        result["matches"][0],
        json!({"documentId":"d","tabId":"child","tabTitle":"Nested","heading":"Topic","paragraph":2,"startIndex":15,"excerpt":"NEEdle"})
    );
    let requests = mock.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url().query(), Some("includeTabsContent=true"));
}

#[tokio::test]
async fn sheet_ranges_share_one_request_and_keep_absolute_coordinates() {
    let page = json!({"spreadsheetId":"s","valueRanges":[
        {"range":"First!Z8:AA9","values":[[],["","=NEEDLE()"]]},
        {"range":"'Bob''s tab'!C5","values":[["needle"]]}
    ]});
    let mock = Mock::new(vec![Ok(page)], vec![]);
    let result = run(
        &mock,
        "sheets",
        &[
            "--spreadsheet-id",
            "s",
            "--range",
            "Z8:AA9",
            "--range",
            "'Bob''s tab'!C5",
            "--range",
            "Z8:AA9",
            "--formulas",
        ],
        5,
    )
    .await;
    assert_eq!(result["status"], "complete");
    assert_eq!(result["matches"][0]["cell"], "'First'!AA9");
    assert_eq!(result["matches"][1]["cell"], "'Bob''s tab'!C5");
    let requests = mock.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let url = requests[0].url();
    assert!(url.path().ends_with("/s/values:batchGet"));
    assert_eq!(url.query_pairs().filter(|(k, _)| k == "ranges").count(), 2);
    assert!(url
        .query_pairs()
        .any(|(k, v)| k == "valueRenderOption" && v == "FORMULA"));
}

#[tokio::test]
async fn index_only_is_mime_scoped_and_content_is_opt_in() {
    for (service, mime) in [("docs", "document"), ("sheets", "spreadsheet")] {
        let mime = format!("application/vnd.google-apps.{mime}");
        let page = json!({"files":[{"id":"x","name":"sample","mimeType":mime}]});
        let mock = Mock::new(vec![Ok(page.clone())], vec![]);
        let result = run(&mock, service, &[], 10).await;
        assert_eq!(result["status"], "complete");
        let url = mock.requests.lock().unwrap()[0].url().clone();
        let pairs: HashMap<_, _> = url.query_pairs().collect();
        assert!(pairs["q"].contains(&format!(
            "fullText contains 'needle' and mimeType = '{mime}'"
        )));
        let options: &[&str] = if service == "docs" {
            &["--docs-content"]
        } else {
            &["--range", "A1"]
        };
        let mock = Mock::new(
            vec![
                Ok(page),
                Ok(json!({"documentId":"wrong","spreadsheetId":"wrong"})),
            ],
            vec![],
        );
        let result = run(&mock, service, options, 10).await;
        assert_eq!(result["status"], "blocked");
        assert_eq!(mock.requests.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn combined_preview_validates_before_auth() {
    let cli = crate::commands::build_cli(&crate::discovery::RestDescription {
        name: "workflow".into(),
        ..Default::default()
    });
    for (service, extra, valid) in [
        (
            "gmail,calendar,drive,docs,sheets",
            vec!["--docs-content", "--range", "A1:E20"],
            true,
        ),
        ("docs", vec!["--document-id", "../bad"], false),
        (
            "docs",
            vec!["--document-id", "ok", "--drive-id", "ignored"],
            false,
        ),
        ("drive", vec!["--drive-id", "bad?query"], false),
        ("sheets", vec!["--spreadsheet-id", "s"], false),
        ("sheets", vec!["--range", "A:A"], false),
        ("sheets", vec!["--range", "Z9:A1"], false),
        ("sheets", vec!["--range", "Tab!B0"], false),
        ("calendar", vec!["--docs-content"], false),
    ] {
        let matches = cli
            .clone()
            .try_get_matches_from(
                [
                    "gws",
                    "+search",
                    "--account",
                    "reader@example.invalid",
                    "--services",
                    service,
                    "--query",
                    "needle",
                    "--dry-run",
                ]
                .into_iter()
                .chain(extra),
            )
            .unwrap();
        assert_eq!(
            handle(
                matches.subcommand_matches("+search").unwrap(),
                &SanitizeConfig::default()
            )
            .await
            .is_ok(),
            valid
        );
    }
}

#[test]
fn service_errors_outweigh_truncation() {
    for (a, b, expected) in [
        ("complete", "complete", "complete"),
        ("blocked", "blocked", "blocked"),
        ("complete", "blocked", "partial"),
        ("partial", "truncated", "partial"),
        ("complete", "truncated", "truncated"),
    ] {
        let result = summarize(json!({"drive":{"status":a},"docs":{"status":b}}));
        if expected == "complete" {
            assert_eq!(result.unwrap()["status"], expected)
        } else {
            let error = result.unwrap_err();
            let (report, code) = incomplete_report(&error).unwrap();
            assert_ne!(code, 0);
            assert_eq!(report["status"], expected);
        }
    }
}

#[test]
fn index_and_content_timings_have_static_labels() {
    let args = args(
        "drive,docs,sheets",
        &["--docs-content", "--range", "A1", "--resolve-shortcuts"],
    );
    let plans = files::plans(&args, &["drive", "docs", "sheets"], Some("needle"), 1).unwrap();
    let labels: Vec<_> = plans
        .iter()
        .map(|plan| (plan.service(), plan.stages()))
        .collect();
    assert_eq!(
        labels,
        [
            ("drive", ("drive_index", "drive_shortcuts")),
            ("docs", ("docs_index", "docs_content")),
            ("sheets", ("sheets_index", "sheets_content")),
        ]
    );
}

#[tokio::test]
async fn tabs_require_their_properties() {
    let doc = json!({"documentId":"d","tabs":[{"tabId":"old","title":"old","documentTab":{"body":{"content":[]}}}]});
    let mock = Mock::new(vec![Ok(doc)], vec![]);
    let result = run(&mock, "docs", &["--document-id", "d"], 1).await;
    assert_eq!(result["status"], "blocked");
}

#[tokio::test]
async fn keyed_targets_use_sensitive_direct_headers_and_project_public_metadata() {
    let link = |key: &str| json!({"id":"link","name":"sample","mimeType":"application/vnd.google-apps.shortcut","webViewLink":"https://example.invalid/?resourcekey=syntheticKey","shortcutDetails":{"targetId":"target","targetResourceKey":key}});
    let target = json!({"id":"target","name":"source","mimeType":"text/plain","resourceKey":"syntheticKey","webViewLink":"https://example.invalid/?resourcekey=syntheticKey"});
    let page = json!({"files":[link("syntheticKey")],"nextPageToken":false});
    let mock = Mock::new(vec![Ok(page), Ok(target)], vec![]);
    let result = run(&mock, "drive", &["--resolve-shortcuts"], 5).await;
    assert_eq!(result["status"], "partial");
    assert_eq!(result["files"][0]["target"]["id"], "target");
    assert!(!result.to_string().contains("syntheticKey"));
    {
        let requests = mock.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].url().as_str().contains("targetResourceKey"));
        assert!(!requests[0].url().as_str().contains("webViewLink"));
        assert_eq!(requests[1].method(), reqwest::Method::GET);
        let header = &requests[1].headers()["X-Goog-Drive-Resource-Keys"];
        assert_eq!(header, "target/syntheticKey");
        assert!(header.is_sensitive());
    }
    let mock = Mock::new(
        vec![Ok(json!({"files":[link("syntheticKey,other/key")]}))],
        vec![],
    );
    let result = run(&mock, "drive", &["--resolve-shortcuts"], 5).await;
    assert_eq!(result["status"], "partial");
    assert!(!result.to_string().contains("syntheticKey"));
    assert_eq!(mock.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn valid_empty_range_counts_toward_partial_spreadsheet() {
    let sheet = json!({"spreadsheetId":"s","valueRanges":[{"range":"Tab!A1"},{"range":"Tab!B3"}]});
    let mock = Mock::new(vec![Ok(sheet)], vec![]);
    let result = run(
        &mock,
        "sheets",
        &["--spreadsheet-id", "s", "--range", "A1", "--range", "B2"],
        5,
    )
    .await;
    assert_eq!(result["status"], "partial");
    assert_eq!(result["matches"], json!([]));
    assert_eq!(result["errors"][0]["range"], "B2");
}

async fn sheet_report(ranges: &[&str], returned: Value) -> Value {
    let mock = Mock::new(
        vec![Ok(json!({"spreadsheetId":"s","valueRanges":returned}))],
        vec![],
    );
    let mut options = vec!["--spreadsheet-id", "s"];
    for range in ranges {
        options.extend(["--range", range]);
    }
    run(&mock, "sheets", &options, 10).await
}

#[tokio::test]
async fn clipped_ranges_keep_hits_and_distinguish_full_siblings() {
    let result = sheet_report(
        &["Tab!Z8:AC12", "Other!B3"],
        json!([
            {"range":"Tab!Z8:AA9","values":[[],["","needle"]]},
            {"range":"Other!B3","values":[["needle"]]}
        ]),
    )
    .await;
    assert_eq!(result["status"], "partial");
    assert_eq!(result["rangesRead"], 1);
    assert_eq!(result["rangesClipped"], 1);
    assert_eq!(result["filesRead"], 0);
    assert_eq!(result["matches"][0]["cell"], "'Tab'!AA9");
    assert_eq!(result["matches"][0]["returnedRange"], "Tab!Z8:AA9");
    assert_eq!(result["matches"][1]["cell"], "'Other'!B3");
    assert_eq!(result["errors"].as_array().unwrap().len(), 1);
    assert_eq!(result["errors"][0]["code"], "rangeClipped");
    assert_eq!(result["errors"][0]["returnedRange"], "Tab!Z8:AA9");
    assert_eq!(result["errors"][0]["range"], "Tab!Z8:AC12");
    let error = summarize(json!({"sheets":result})).unwrap_err();
    assert_ne!(incomplete_report(&error).unwrap().1, 0);
}

#[tokio::test]
async fn empty_clipped_ranges_are_partial_even_without_siblings() {
    for returned in ["Tab!A1:B20", "Tab!A1:E2"] {
        let result = sheet_report(&["A1:E20"], json!([{"range":returned}])).await;
        assert_eq!(result["status"], "partial");
        assert_eq!(result["rangesRead"], 0);
        assert_eq!(result["rangesClipped"], 1);
        assert_eq!(result["matches"], json!([]));
        assert_eq!(result["errors"][0]["returnedRange"], returned);
    }
}

#[tokio::test]
async fn invalid_ranges_cannot_contribute_hits_or_hide_valid_siblings() {
    for invalid in [
        json!({"range":"Other!B2:C3","values":[["needle"]]}),
        json!({"range":"Tab!B3:C3","values":[["needle"]]}),
        json!({"range":"Tab!B2:D3","values":[["needle"]]}),
        json!({"range":"Tab!B2:C4","values":[["needle"]]}),
        json!({"range":"Tab!B2:C3","majorDimension":"COLUMNS","values":[["needle"]]}),
        json!({"range":"Tab!B2:B3","values":[["needle","extra"]]}),
        json!({"range":"Tab!B2:C2","values":[["needle"],["extra"]]}),
        json!({"range":"Tab!B2:C3","values":[["needle",null]]}),
    ] {
        let result = sheet_report(
            &["Tab!B2:C3", "Tab!B2"],
            json!([invalid,{"range":"Tab!B2","values":[["needle"]]}]),
        )
        .await;
        assert_eq!(result["status"], "partial");
        assert_eq!(result["rangesRead"], 1);
        assert_eq!(result["rangesClipped"], 0);
        assert_eq!(result["errors"].as_array().unwrap().len(), 1);
        assert_eq!(result["errors"][0]["reason"], MALFORMED);
        assert_eq!(result["matches"].as_array().unwrap().len(), 1);
        assert_eq!(result["matches"][0]["range"], "Tab!B2");
    }
}

#[tokio::test]
async fn missing_and_extra_ranges_are_incomplete() {
    let missing = sheet_report(&["A1"], json!([])).await;
    assert_eq!(missing["status"], "blocked");
    assert_eq!(missing["errors"][0]["range"], "A1");
    let extra = sheet_report(
        &["A1"],
        json!([{"range":"Tab!A1"},{"range":"Tab!A2","values":[["needle"]]}]),
    )
    .await;
    assert_eq!(extra["status"], "partial");
    assert_eq!(extra["rangesRead"], 1);
    assert_eq!(extra["matches"], json!([]));
}
