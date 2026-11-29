//! Agent write path for the serve API (#80): thin wrappers over
//! `tissue-core` so every write goes through the core loop and produces
//! its commit. The API never writes the human format directly
//! (STATE.md decision 4): create writes the initial issue.md (the
//! creation, not a mutation of an existing human record), append adds
//! an agent record, propose goes through the proposal loop.
//!
//! Stage 4 (#99) adds the two human-facing endpoints, both explicitly
//! human-driven (GUI buttons, human actors): `sync` records a human edit
//! in the AI stream via the core loop, and `edit` applies a human front-
//! matter edit through the #78 revision guard (optimistic concurrency;
//! conflicts refuse, never silently overwrite).

use std::path::Path;

use tissue_core::agent::{AgentStream, RecordData};
use tissue_core::git;
use tissue_core::human::{valid_issue_id, IssueFile, IssueStatus, IssueType};
use tissue_core::sync::{Actor, Core, Field, ProposalDraft};

use crate::{issue_dir, now_utc};

fn actor_from(id: &str) -> Actor {
    let author = git::Author {
        name: id.to_string(),
        email: format!("{}@tissue.local", id.replace(':', "-")),
    };
    Actor {
        author,
        id: id.to_string(),
    }
}

/// POST /api/issues: create parameters (one struct — the arg list grew
/// past clippy's limit with #211's type/parent).
#[derive(Clone, Copy)]
pub struct CreateIssue<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub body: Option<&'a str>,
    pub actor_id: &'a str,
    pub project: Option<&'a str>,
    /// #211: `feature` | `task` | `bug` (None = task).
    pub issue_type: Option<&'a str>,
    /// #211: parent feature id.
    pub parent: Option<&'a str>,
    /// #250: optional summary paragraph (multi-line allowed).
    pub summary: Option<&'a str>,
}

/// POST /api/issues: create an issue. Human actors write the human format
/// directly (they own it, decision 4); agent actors (#139) never do —
/// their create becomes a creation proposal (needs-review) that a human
/// approves, which is when issue.md is written.
pub fn create_issue(repo: &Path, p: &CreateIssue<'_>) -> Result<(), String> {
    let CreateIssue {
        id,
        title,
        body,
        actor_id,
        project,
        issue_type,
        parent,
        summary,
    } = *p;
    if !valid_issue_id(id) {
        return Err(format!(
            "invalid issue id `{id}`: must match [A-Z]+-<number>"
        ));
    }
    if title.contains('\n') {
        return Err("title must be one line".into());
    }
    // #172/#176: same shared validation as the CLI — the id prefix must
    // match the given (or default) project; never a hardcoded prefix.
    tissue_core::projects::validate_create_id(repo, project, id)?;
    // #211: type (default task) + parent (must exist and be a feature).
    let itype = match issue_type {
        Some(t) => IssueType::parse(t).map_err(|e| format!("type: {e}"))?,
        None => IssueType::Task,
    };
    if let Some(p) = parent {
        core_for(repo)?
            .validate_parent(id, itype, p)
            .map_err(|e| format!("parent: {e}"))?;
    }
    // #139: the four-case contract — an agent's create is a proposal.
    // The draft (title+body) lives in the stream; a human approves, and
    // only then does issue.md exist.
    if actor_id.starts_with("agent:") {
        let core = core_for(repo)?;
        let actor = actor_from(actor_id);
        core.propose_create(
            id,
            &actor,
            &now_utc(),
            title,
            body.unwrap_or(""),
            "agent-created issue awaiting review",
        )
        .map_err(|e| format!("propose create: {e}"))?;
        return Ok(());
    }
    let dir = issue_dir(repo, id);
    if dir.exists() {
        return Err(format!("issue `{id}` already exists"));
    }
    let body_text = body.unwrap_or("");
    let now = now_utc();
    let mut issue = IssueFile::new(id, title, IssueStatus::Open, body_text, &now)
        .map_err(|e| format!("building issue: {e}"))?;
    issue.set_issue_type(itype, &now);
    if let Some(p) = parent {
        issue
            .set_parent(Some(p.to_string()), &now)
            .map_err(|e| format!("parent: {e}"))?;
    }
    // #250: optional summary paragraph on the human-actor create path.
    if let Some(s) = summary {
        issue.set_summary(Some(s.to_string()), &now);
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    issue
        .write(&dir.join("issue.md"))
        .map_err(|e| format!("writing issue.md: {e}"))?;
    let grepo = git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    let actor = actor_from(actor_id);
    grepo
        .commit_all(&actor.author, &format!("create {id}: {title} (api)"))
        .map_err(|e| format!("committing issue: {e}"))?;
    Ok(())
}

/// POST /api/issues/<id>/records: append an agent-writable record to the
/// issue's stream (type/actor rules enforced by tissue-core::agent).
/// One commit per append (audit trail invariant).
pub fn append_record(
    repo: &Path,
    id: &str,
    actor_id: &str,
    data: &serde_json::Value,
) -> Result<u64, String> {
    if !valid_issue_id(id) {
        return Err(format!(
            "invalid issue id `{id}`: must match [A-Z]+-<number>"
        ));
    }
    let dir = issue_dir(repo, id);
    if !dir.is_dir() {
        return Err(format!("issue {id} not found"));
    }
    let data: RecordData =
        serde_json::from_value(data.clone()).map_err(|e| format!("invalid record data: {e}"))?;
    let mut stream = AgentStream::open(dir.join("agent.jsonl"))
        .map_err(|e| format!("opening agent stream: {e}"))?;
    let now = now_utc();
    let record = stream
        .append_agent(data, actor_id, &now)
        .map_err(|e| format!("append: {e}"))?;
    let seq = record.seq;
    let grepo = git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    let actor = actor_from(actor_id);
    grepo
        .commit_all(
            &actor.author,
            &format!("record {id}: append via api (seq {seq})"),
        )
        .map_err(|e| format!("committing record: {e}"))?;
    Ok(seq)
}

/// POST /api/issues/<id>/propose: create a proposal through the core
/// loop — tags needs-review, exactly one commit, human format never
/// written directly. Stale `current` values are refused (fail-safe).
pub fn propose(
    repo: &Path,
    id: &str,
    field: &str,
    current: &str,
    proposed: &str,
    rationale: &str,
    actor_id: &str,
) -> Result<String, String> {
    let field = match field {
        "title" => Field::Title,
        "summary" => Field::Summary,
        "status" => Field::Status,
        "release" => Field::Release,
        "type" => Field::Type,
        "parent" => Field::Parent,
        other => {
            return Err(format!(
                "invalid field `{other}`: expected title, summary, status, release, type, or parent"
            ))
        }
    };
    let grepo = git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    let core = Core::new(grepo);
    let actor = actor_from(actor_id);
    let draft = ProposalDraft {
        now: &now_utc(),
        field,
        current,
        proposed,
        rationale,
    };
    core.propose(id, &actor, &draft)
        .map_err(|e| format!("propose: {e}"))
}

/// POST /api/issues/<id>/sync: record a human edit in the AI stream —
/// the sync button's server side (#99, decision 4's human->AI handoff).
/// Same core path as the CLI: one `human-sync` record + one commit.
/// #137: when an `agent:` block is configured, the agent is invoked after
/// the record and its outcome is appended as an `agent-run` record; the
/// outcome is returned so the GUI can show it.
pub fn sync(
    repo: &Path,
    id: &str,
    summary: &str,
    actor_id: &str,
) -> Result<Option<tissue_core::config::AgentRunOutcome>, String> {
    let core = core_for(repo)?;
    let actor = actor_from(actor_id);
    let (_commit, outcome) = core
        .sync_and_run_agent(id, &actor, &now_utc(), summary)
        .map_err(|e| format!("sync: {e}"))?;
    Ok(outcome)
}

/// POST /api/issues/<id>/edit: human front-matter edit parameters (#99's
/// revision guard plus #211's type/parent).
#[derive(Clone, Copy)]
pub struct EditIssue<'a> {
    pub id: &'a str,
    pub expected_revision: u64,
    pub title: Option<&'a str>,
    /// #250: summary paragraph (empty string clears).
    pub summary: Option<&'a str>,
    pub status: Option<&'a str>,
    pub release: Option<&'a str>,
    /// #211: `feature` | `task` | `bug`.
    pub issue_type: Option<&'a str>,
    /// #211: parent feature id (empty string clears).
    pub parent: Option<&'a str>,
    pub actor_id: &'a str,
}

/// POST /api/issues/<id>/edit: apply a human front-matter edit with the
/// #78 revision guard. `expected_revision` is the `revision` the GUI
/// read when it opened the form; if the file changed since, the edit is
/// refused as a conflict (re-read and re-apply — no silent overwrite).
pub fn edit_issue(repo: &Path, p: &EditIssue<'_>) -> Result<(), String> {
    let EditIssue {
        id,
        expected_revision,
        title,
        summary,
        status,
        release,
        issue_type,
        parent,
        actor_id,
    } = *p;
    let dir = issue_dir(repo, id);
    if !dir.is_dir() {
        return Err(format!("issue {id} not found"));
    }
    let path = dir.join("issue.md");
    let expected =
        std::fs::read_to_string(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let mut issue = IssueFile::from_path(&path).map_err(|e| format!("parsing issue: {e}"))?;
    if issue.revision != expected_revision {
        return Err(format!(
            "CONFLICT: issue changed while you were editing (revision is now {}, you edited {}) — re-read and re-apply",
            issue.revision, expected_revision
        ));
    }
    let now = now_utc();
    if let Some(t) = title {
        if t.contains('\n') {
            return Err("title must be one line".into());
        }
        issue.set_title(t.to_string(), &now);
    }
    if let Some(s) = summary {
        // #250: multi-line summary; empty string clears the field.
        let summary = if s.is_empty() {
            None
        } else {
            Some(s.to_string())
        };
        issue.set_summary(summary, &now);
    }
    if let Some(s) = status {
        let st = IssueStatus::parse(s).map_err(|e| format!("status: {e}"))?;
        // #211: workflow transitions enforced on programmatic status changes.
        issue
            .transition_to(st, &now)
            .map_err(|e| format!("status: {e}"))?;
    }
    if let Some(t) = issue_type {
        let it = IssueType::parse(t).map_err(|e| format!("type: {e}"))?;
        // #211: a feature cannot carry a parent.
        if it == IssueType::Feature && issue.parent.is_some() {
            return Err("a feature cannot have a parent — clear parent first".into());
        }
        issue.set_issue_type(it, &now);
    }
    if let Some(p) = parent {
        if p.is_empty() {
            issue
                .set_parent(None, &now)
                .map_err(|e| format!("parent: {e}"))?;
        } else {
            // #211: parent must exist and be a feature; only task/bug may
            // have one (checked against the post-edit type when both change).
            let effective_type = issue.issue_type;
            core_for(repo)?
                .validate_parent(id, effective_type, p)
                .map_err(|e| format!("parent: {e}"))?;
            issue
                .set_parent(Some(p.to_string()), &now)
                .map_err(|e| format!("parent: {e}"))?;
        }
    }
    if let Some(r) = release {
        if !r.is_empty() && !tissue_core::human::valid_release_id(r) {
            return Err(format!(
                "release `{r}` is not v+semver (empty string unassigns)"
            ));
        }
        let rel = if r.is_empty() {
            None
        } else {
            Some(r.to_string())
        };
        issue.set_release(rel, &now);
    }
    let grepo = git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    let actor = actor_from(actor_id);
    // #242: hold the per-repo mutation lock across the whole write+commit so
    // a concurrent `git add -A` can never stat a `.issue.md.tmp` mid-rename
    // ("unable to stat ... No such file or directory" -> spurious HTTP 400).
    grepo.mutate(|g: &git::Repo| -> Result<String, String> {
        issue
            .write_if_unchanged(&path, &expected)
            .map_err(|e| format!("edit: {e}"))?;
        g.commit_all_locked(&actor.author, &format!("edit {id} via api"))
            .map_err(|e| format!("committing edit: {e}"))
    })?;
    Ok(())
}

fn core_for(repo: &Path) -> Result<Core, String> {
    let grepo = git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    Ok(Core::new(grepo))
}

/// POST /api/issues/<id>/approve and /reject: decide a proposal through
/// the core loop — one commit, stream records identical to the CLI path.
pub fn decide(
    repo: &Path,
    id: &str,
    proposal_id: &str,
    decision: tissue_core::state::Decision,
    reason: Option<&str>,
    actor_id: &str,
) -> Result<String, String> {
    if !valid_issue_id(id) {
        return Err(format!(
            "invalid issue id `{id}`: must match [A-Z]+-<number>"
        ));
    }
    let grepo = git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    let core = Core::new(grepo);
    let actor = actor_from(actor_id);
    core.decide(id, &actor, &now_utc(), proposal_id, decision, reason)
        .map_err(|e| format!("decide: {e}"))
}

/// GET /api/issues/<id>/proposals: pending proposals with enough context
/// to review (field, current, proposed, rationale). Read-only.
pub fn pending_proposals(repo: &Path, id: &str) -> Result<Vec<serde_json::Value>, String> {
    if !valid_issue_id(id) {
        return Err(format!(
            "invalid issue id `{id}`: must match [A-Z]+-<number>"
        ));
    }
    let grepo = git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    let core = Core::new(grepo);
    let records = core
        .read_stream(id)
        .map_err(|e| format!("reading stream: {e}"))?;
    let mut pending = Vec::new();
    for r in &records {
        let ty = r.get("type").and_then(|t| t.as_str());
        if ty != Some("proposal") {
            continue;
        }
        let data = r.get("data").cloned().unwrap_or(serde_json::Value::Null);
        let pid = data.get("proposal_id").and_then(|p| p.as_str());
        let Some(pid) = pid else { continue };
        // Effective state: a later approval/rejection record for the same
        // id decides it (append-only stream, records are never edited).
        let decided = records.iter().rev().find_map(|r2| {
            let ty2 = r2.get("type").and_then(|t| t.as_str())?;
            if ty2 != "approval" && ty2 != "rejection" {
                return None;
            }
            let d = r2.get("data")?;
            if d.get("proposal_id").and_then(|p| p.as_str()) == Some(pid) {
                Some(ty2)
            } else {
                None
            }
        });
        if decided.is_some() {
            continue;
        }
        pending.push(serde_json::json!({
            "proposal_id": pid,
            "state": "proposed",
            "field": data.get("field").cloned().unwrap_or(serde_json::Value::Null),
            "current": data.get("current").cloned().unwrap_or(serde_json::Value::Null),
            "proposed": data.get("proposed").cloned().unwrap_or(serde_json::Value::Null),
            "rationale": data.get("rationale").cloned().unwrap_or(serde_json::Value::Null),
            "ts": r.get("ts").cloned().unwrap_or(serde_json::Value::Null),
        }));
    }
    Ok(pending)
}

/// GET /api/issues/<id>/records: the agent stream for the timeline view.
/// Read-only; returns raw records in seq order.
pub fn records(repo: &Path, id: &str) -> Result<Vec<serde_json::Value>, String> {
    if !valid_issue_id(id) {
        return Err(format!(
            "invalid issue id `{id}`: must match [A-Z]+-<number>"
        ));
    }
    let grepo = git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    let core = Core::new(grepo);
    core.read_stream(id)
        .map_err(|e| format!("reading stream: {e}"))
}
