//! #188 Dioxus trial — UI-only replica of the tissue GUI as a pure API client
//! (ADR-002): reads GET /api/issues exactly like src/gui/app.ts does. Never
//! lands on main; adoption is the owner's call recorded in ADR-003.
use dioxus::prelude::*;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
struct IssueSummary {
    id: String,
    title: String,
    status: String,
}

#[derive(Debug, Clone, Deserialize)]
struct IssueList {
    issues: Vec<IssueSummary>,
}

fn main() {
    dioxus::launch(app);
}

fn app() -> Element {
    let issues = use_resource(move || async move {
        match reqwest::get("/api/issues").await {
            Ok(r) => r.json::<IssueList>().await.ok().map(|l| l.issues),
            Err(_) => None,
        }
        .unwrap_or_default()
    });
    let list = issues.read().clone().unwrap_or_default();
    rsx! {
        h1 { "tissue (dioxus trial #188)" }
        if list.is_empty() {
            p { "No issues." }
        } else {
            ul {
                for i in list.iter() {
                    li { key: "{i.id}", "{i.id} — {i.title} [{i.status}]" }
                }
            }
        }
    }
}
