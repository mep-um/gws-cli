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

#[derive(Debug, PartialEq)]
pub(super) struct Rectangle {
    sheet: Option<String>,
    first: (usize, usize),
    last: (usize, usize),
}

fn cell(s: &str) -> Result<(usize, usize), &'static str> {
    let s = s.strip_prefix('$').unwrap_or(s);
    let split = s
        .find(|c: char| !c.is_ascii_alphabetic())
        .ok_or(MALFORMED)?;
    let (letters, digits) = s.split_at(split);
    let digits = digits.strip_prefix('$').unwrap_or(digits);
    if letters.is_empty()
        || letters.len() > 3
        || digits.starts_with('0')
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(MALFORMED);
    }
    let column = letters.bytes().fold(0, |n, c| {
        26 * n + usize::from(c.to_ascii_uppercase() - b'A' + 1)
    });
    let row = digits.parse::<usize>().map_err(|_| MALFORMED)?;
    Ok((column, row))
}

pub(super) fn rectangle(range: &str) -> Result<Rectangle, &'static str> {
    if range.contains(char::is_control) {
        return Err(MALFORMED);
    }
    let (sheet, cells) = if let Some((name, cells)) = range.rsplit_once('!') {
        let name = if let Some(inner) = name.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
            if inner.replace("''", "").contains('\'') {
                return Err(MALFORMED);
            }
            inner.replace("''", "'")
        } else {
            if !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                return Err(MALFORMED);
            }
            name.to_owned()
        };
        if name.is_empty() || name.contains([':', '/', '\\', '?', '*', '[', ']']) {
            return Err(MALFORMED);
        }
        (Some(name), cells)
    } else {
        (None, range)
    };
    let (first, last) = cells.split_once(':').unwrap_or((cells, cells));
    let (first, last) = (cell(first)?, cell(last)?);
    if last.0 < first.0 || last.1 < first.1 {
        return Err(MALFORMED);
    }
    Ok(Rectangle { sheet, first, last })
}

fn address(sheet: &str, mut column: usize, row: usize) -> String {
    let mut letters = String::new();
    while column > 0 {
        column -= 1;
        letters.insert(0, (b'A' + (column % 26) as u8) as char);
        column /= 26;
    }
    format!("'{}'!{letters}{row}", sheet.replace('\'', "''"))
}

pub(super) async fn search(
    plan: &Plan<'_>,
    session: &mut Session<'_, impl Transport>,
    id: &str,
    report: &mut Report,
) -> Result<(), &'static str> {
    let path = validate::encode_path_segment(id);
    let mut request = session
        .client
        .get(format!(
            "https://sheets.googleapis.com/v4/spreadsheets/{path}/values:batchGet"
        ))
        .query(&[
            ("majorDimension", "ROWS"),
            (
                "valueRenderOption",
                if plan.formulas {
                    "FORMULA"
                } else {
                    "FORMATTED_VALUE"
                },
            ),
        ]);
    for range in &plan.ranges {
        request = request.query(&[("ranges", range)]);
    }
    let response = session.get(request).await?;
    if response["spreadsheetId"] != id || response.get("error").is_some() {
        return Err(MALFORMED);
    }
    let ranges = response["valueRanges"].as_array().ok_or(MALFORMED)?;
    let mut seen = HashSet::new();
    if ranges.len() > plan.ranges.len() {
        report
            .errors
            .push(json!({"stage":"range","id":id,"reason":"unexpected extra ranges"}));
    }
    for (index, wanted) in plan.ranges.iter().enumerate() {
        let Some(data) = ranges.get(index) else {
            report
                .errors
                .push(json!({"stage":"range","id":id,"range":wanted,"reason":"missing range"}));
            continue;
        };
        match read_range(plan, id, wanted, data, report, &mut seen) {
            Ok(Coverage::Full) => report.ranges_read += 1,
            Ok(Coverage::Clipped) => {
                report.ranges_clipped += 1;
                report.errors.push(json!({"stage":"range","id":id,"range":wanted,"returnedRange":data["range"],"reason":"range clipped","code":"rangeClipped"}));
            }
            Err(reason) => report
                .errors
                .push(json!({"stage":"range","id":id,"range":wanted,"reason":reason})),
        }
    }
    Ok(())
}

enum Coverage {
    Full,
    Clipped,
}

fn read_range(
    plan: &Plan<'_>,
    id: &str,
    wanted: &str,
    data: &Value,
    report: &mut Report,
    seen: &mut HashSet<String>,
) -> Result<Coverage, &'static str> {
    let requested = rectangle(wanted)?;
    let actual = rectangle(data["range"].as_str().ok_or(MALFORMED)?)?;
    let sheet = actual.sheet.as_deref().ok_or(MALFORMED)?;
    if requested.sheet.is_some_and(|name| name != sheet)
        || requested.first != actual.first
        || actual.last.0 > requested.last.0
        || actual.last.1 > requested.last.1
        || data.get("majorDimension").is_some_and(|d| d != "ROWS")
    {
        return Err(MALFORMED);
    }
    let coverage = if actual.last == requested.last {
        Coverage::Full
    } else {
        Coverage::Clipped
    };
    let Some(values) = data.get("values") else {
        return Ok(coverage);
    };
    // Validate the entire rectangle before committing any hits or suppressing
    // overlapping cells from a later, valid sibling.
    let rows = values.as_array().ok_or(MALFORMED)?;
    if rows.len() > actual.last.1 - actual.first.1 + 1 {
        return Err(MALFORMED);
    }
    for row in rows {
        let cells = row.as_array().ok_or(MALFORMED)?;
        if cells.len() > actual.last.0 - actual.first.0 + 1
            || cells
                .iter()
                .any(|v| !v.is_string() && !v.is_boolean() && !v.is_number())
        {
            return Err(MALFORMED);
        }
    }
    for (y, row) in rows.iter().enumerate() {
        for (x, value) in row.as_array().ok_or(MALFORMED)?.iter().enumerate() {
            let text = match value {
                Value::String(s) => s.clone(),
                Value::Bool(_) | Value::Number(_) => value.to_string(),
                _ => return Err(MALFORMED),
            };
            if let Some(hit) = excerpt(&text, plan.query) {
                let a1 = address(sheet, actual.first.0 + x, actual.first.1 + y);
                if seen.insert(a1.clone()) {
                    report.add(
                        json!({"spreadsheetId":id,"range":wanted,"returnedRange":data["range"],"cell":a1,"excerpt":hit}),
                        plan.max,
                    );
                }
            }
        }
    }
    Ok(coverage)
}
