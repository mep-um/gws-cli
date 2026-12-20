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

pub(super) async fn search(
    plan: &Plan<'_>,
    session: &mut Session<'_, impl Transport>,
    id: &str,
    report: &mut Report,
) -> Result<(), &'static str> {
    let path = validate::encode_path_segment(id);
    let request = session
        .client
        .get(format!("https://docs.googleapis.com/v1/documents/{path}"))
        .query(&[("includeTabsContent", "true")]);
    let doc = session.get(request).await?;
    if doc["documentId"] != id || doc.get("error").is_some() {
        return Err(MALFORMED);
    }
    let tabs = doc["tabs"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or(MALFORMED)?;
    for tab in tabs {
        visit_tab(tab, id, plan, report)?;
    }
    Ok(())
}

fn visit_tab(
    tab: &Value,
    id: &str,
    plan: &Plan<'_>,
    report: &mut Report,
) -> Result<(), &'static str> {
    let tab_id = tab["tabProperties"]["tabId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(MALFORMED)?;
    let title = tab["tabProperties"]["title"].as_str().ok_or(MALFORMED)?;
    let mut body = Body {
        plan,
        report,
        id,
        tab_id,
        title,
        heading: String::new(),
        paragraph: 0,
    };
    body.visit(&tab["documentTab"]["body"]["content"])?;
    if let Some(children) = tab.get("childTabs") {
        for child in children.as_array().ok_or(MALFORMED)? {
            visit_tab(child, id, plan, report)?;
        }
    }
    Ok(())
}

struct Body<'a> {
    plan: &'a Plan<'a>,
    report: &'a mut Report,
    id: &'a str,
    tab_id: &'a str,
    title: &'a str,
    heading: String,
    paragraph: usize,
}

impl Body<'_> {
    fn visit(&mut self, content: &Value) -> Result<(), &'static str> {
        for item in content.as_array().ok_or(MALFORMED)? {
            if let Some(p) = item.get("paragraph") {
                self.paragraph += 1;
                let mut text = String::new();
                for element in p["elements"].as_array().ok_or(MALFORMED)? {
                    if let Some(run) = element.get("textRun") {
                        text.push_str(run["content"].as_str().ok_or(MALFORMED)?);
                    } else if element.is_object() {
                        text.push('\u{fffc}');
                    } else {
                        return Err(MALFORMED);
                    }
                }
                if p["paragraphStyle"]["namedStyleType"]
                    .as_str()
                    .is_some_and(|style| style.starts_with("HEADING_"))
                {
                    self.heading = text.trim().chars().take(180).collect();
                }
                if let Some(hit) = excerpt(&text, self.plan.query) {
                    self.report.add(json!({"documentId":self.id,"tabId":self.tab_id,"tabTitle":self.title,"heading":self.heading,"paragraph":self.paragraph,"startIndex":item["startIndex"],"excerpt":hit}),self.plan.max);
                }
            } else if let Some(table) = item.get("table") {
                for row in table["tableRows"].as_array().ok_or(MALFORMED)? {
                    for cell in row["tableCells"].as_array().ok_or(MALFORMED)? {
                        self.visit(&cell["content"])?;
                    }
                }
            } else if let Some(toc) = item.get("tableOfContents") {
                self.visit(&toc["content"])?;
            } else if !item["sectionBreak"].is_object() {
                return Err(MALFORMED);
            }
        }
        Ok(())
    }
}
