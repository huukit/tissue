//! Tissue CLI: thin layer over `tissue-core`.
//!
//! Every command is a thin shell over the core library — no business logic
//! lives here. Commands that need the sync/proposal loop (#12) report a
//! clear "not yet available" error until that lands.

mod api_write;
mod auth_limit;
mod bootstrap;
mod serve;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;

use tissue_cli::cli::{
    AccountCommands, Cli, Commands, ProjectCommands, ReleaseCommands, TokenCommands,
};
use tissue_core::git;
use tissue_core::human::{matches_query, valid_issue_id, IssueFile, IssueStatus, IssueType};
use tissue_core::releases::Releases;
use tissue_core::state::Decision;
use tissue_core::sync::{Actor, Core, Field, ProposalDraft};

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

// ---------------------------------------------------------------------------
// Repo layout
// ---------------------------------------------------------------------------

fn repo_dir(cli_repo: Option<&PathBuf>) -> PathBuf {
    match cli_repo {
        Some(p) => p.clone(),
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    }
}

fn tissue_dir(repo: &Path) -> PathBuf {
    repo.join(".tissue")
}

fn issues_dir(repo: &Path) -> PathBuf {
    tissue_dir(repo).join("issues")
}

fn issue_dir(repo: &Path, id: &str) -> PathBuf {
    issues_dir(repo).join(id)
}

/// Validate a user-supplied issue id against the spec pattern. Rejecting
/// invalid ids here also blocks path traversal into sibling directories.
fn check_issue_id(id: &str) -> Result<(), String> {
    if valid_issue_id(id) {
        Ok(())
    } else {
        Err(format!(
            "invalid issue id `{id}`: must match [A-Z]+-<number>"
        ))
    }
}

fn require_repo(repo: &Path) -> Result<(), String> {
    if tissue_dir(repo).is_dir() {
        Ok(())
    } else {
        Err(format!(
            "not a tissue repository (no `{}` in {})",
            tissue_dir(repo).display(),
            repo.display()
        ))
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

fn run(cli: Cli) -> Result<(), String> {
    let repo = repo_dir(cli.repo.as_ref());
    match cli.command {
        Commands::Init {
            project,
            from_github,
            remote,
            dir,
            id_prefix,
            dry_run,
            force,
        } => bootstrap::run(
            &repo,
            &bootstrap::InitOptions {
                project,
                from_github,
                remote,
                dir,
                id_prefix,
                dry_run,
                force,
            },
        ),
        Commands::Create {
            id,
            title,
            title_flag,
            body,
            project,
            issue_type,
            parent,
            summary,
        } => {
            // #145: accept both `tissue create <ID> <TITLE>` and
            // `tissue create <ID> --title <TITLE>`; exactly one required.
            let title = match (title, title_flag) {
                (Some(t), None) | (None, Some(t)) => t,
                (Some(_), Some(_)) => {
                    return Err(
                        "pass the title either positionally or with --title, not both".into(),
                    )
                }
                (None, None) => {
                    return Err("missing title: pass it positionally or with --title <TEXT>".into())
                }
            };
            create(
                &repo,
                &id,
                &CreateOpts {
                    title: &title,
                    body,
                    project: project.as_deref(),
                    issue_type: issue_type.as_deref(),
                    parent: parent.as_deref(),
                    summary: summary.as_deref(),
                },
            )
        }
        Commands::List {
            status,
            issue_type,
            project,
            all,
            search,
        } => list(
            &repo,
            &status,
            issue_type.as_deref(),
            project.as_deref(),
            all,
            search.as_deref(),
        ),
        Commands::Show { id } => show(&repo, &id),
        Commands::Sync { id, summary, actor } => sync_cmd(&repo, &id, &summary, &actor),
        Commands::Propose {
            id,
            field,
            current,
            proposed,
            rationale,
            actor,
        } => propose_cmd(&repo, &id, &field, &current, &proposed, &rationale, &actor),
        Commands::Approve {
            id,
            proposal_id,
            actor,
        } => decide_cmd(&repo, &id, &proposal_id, Decision::Approve, None, &actor),
        Commands::Reject {
            id,
            proposal_id,
            reason,
            actor,
        } => decide_cmd(
            &repo,
            &id,
            &proposal_id,
            Decision::Reject,
            Some(&reason),
            &actor,
        ),
        Commands::Serve {
            port,
            bind,
            project,
        } => serve_cmd(&repo, port, bind.as_deref(), project.as_deref()),
        Commands::Pull {} => pull_cmd(&repo),
        Commands::Push { force_with_lease } => push_cmd(&repo, force_with_lease),
        Commands::Release { command } => release_cmd(&repo, command),
        Commands::Project { command } => project_cmd(&repo, command),
        Commands::Account { command } => account_cmd(&repo, command),
        Commands::Token { command } => token_cmd(&repo, command),
        Commands::DevFixture { id, scenario, seed } => dev_fixture_cmd(&repo, &id, &scenario, seed),
    }
}

/// #171: dev-fixture generator — thin wrapper over tissue-core::fixture;
/// the core enforces the `dev_fixtures: true` opt-in and the invariants.
fn dev_fixture_cmd(repo: &Path, id: &str, scenario: &str, seed: u64) -> Result<(), String> {
    require_repo(repo)?;
    let grepo = git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    let summary = tissue_core::fixture::generate(&grepo, id, scenario, seed)?;
    println!("{summary}");
    Ok(())
}

// ---------------------------------------------------------------------------
// Projects (#119): manage the name -> prefix mapping in config.yml
// ---------------------------------------------------------------------------

/// Shared project-config logic (tissue-core #135): CLI and the write API
/// go through the same module so validation can't drift (#118's lesson).
fn projects_for(repo: &Path) -> Result<tissue_core::projects::Projects, String> {
    let grepo = git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    Ok(tissue_core::projects::Projects::new(grepo))
}

fn tissue_author() -> git::Author {
    git::Author {
        name: "tissue".to_string(),
        email: "tissue@localhost".to_string(),
    }
}

fn project_cmd(repo: &Path, command: ProjectCommands) -> Result<(), String> {
    require_repo(repo)?;
    let projects = projects_for(repo)?;
    match command {
        ProjectCommands::List => {
            let list = projects.list()?;
            let default = projects.default_name()?;
            if list.is_empty() {
                println!("no projects configured");
                return Ok(());
            }
            for (name, prefix) in &list {
                let marker = if *name == default { " (default)" } else { "" };
                println!("{name}\t{prefix}{marker}");
            }
            Ok(())
        }
        ProjectCommands::Add { name, prefix } => {
            projects
                .add(&name, &prefix, &tissue_author())
                .map_err(|e| e.to_string())?;
            println!("added project {name} -> {prefix}");
            Ok(())
        }
        ProjectCommands::Remove { name, force } => {
            projects
                .remove(&name, force, &tissue_author())
                .map_err(|e| e.to_string())?;
            let list = projects.list()?;
            let prefix = list
                .iter()
                .find(|(n, _)| n == &name)
                .map(|(_, p)| p.clone())
                .unwrap_or_default();
            println!("removed project {name} (prefix {prefix})");
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Accounts (#276): argon2id credentials in gitignored storage
// ---------------------------------------------------------------------------

fn converge_auth_gitignore(
    repo: &Path,
    grepo: &git::Repo,
    author: &git::Author,
) -> Result<(), String> {
    let missing = tissue_core::accounts::missing_auth_gitignore_entries(repo)?;
    if missing.is_empty() {
        return Ok(());
    }
    let path = repo.join(".gitignore");
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    for entry in missing {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(entry);
        text.push('\n');
    }
    std::fs::write(&path, text).map_err(|e| format!("writing .gitignore: {e}"))?;
    grepo
        .commit_path(
            ".gitignore",
            author,
            "account auth: converge secret gitignore",
        )
        .map_err(|e| format!("committing .gitignore: {e}"))?;
    Ok(())
}

fn read_account_password() -> Result<String, String> {
    match std::env::var("TISSUE_ACCOUNT_PASSWORD") {
        Ok(password) => Ok(password),
        Err(std::env::VarError::NotPresent) => {
            rpassword::prompt_password("Password: ").map_err(|e| format!("reading password: {e}"))
        }
        Err(std::env::VarError::NotUnicode(_)) => {
            Err("TISSUE_ACCOUNT_PASSWORD is not valid UTF-8".to_string())
        }
    }
}

fn account_cmd(repo: &Path, command: AccountCommands) -> Result<(), String> {
    require_repo(repo)?;
    let grepo = git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    let store = tissue_core::accounts::AccountStore::new(grepo.clone());
    match command {
        AccountCommands::List => {
            let accounts = store.list()?;
            if accounts.is_empty() {
                println!("no accounts");
            }
            for account in accounts {
                println!("{}\tcreated {}", account.username, account.created);
            }
            Ok(())
        }
        AccountCommands::Add { name, actor } => {
            let author = actor_from(&actor).author;
            converge_auth_gitignore(repo, &grepo, &author)?;
            let password = read_account_password()?;
            store.add(&name, &password, &now_utc())?;
            grepo
                .commit_empty(&author, &format!("account add: {name}"))
                .map_err(|e| format!("writing account audit commit: {e}"))?;
            println!("added account {name}");
            Ok(())
        }
        AccountCommands::Remove { name, actor } => {
            let author = actor_from(&actor).author;
            converge_auth_gitignore(repo, &grepo, &author)?;
            let sessions = tissue_core::accounts::SessionStore::from_env(grepo.clone());
            sessions.revoke_user(&name, tissue_core::accounts::now_unix())?;
            store.remove(&name)?;
            grepo
                .commit_empty(&author, &format!("account remove: {name}"))
                .map_err(|e| format!("writing account audit commit: {e}"))?;
            println!("removed account {name} and revoked its sessions");
            Ok(())
        }
        AccountCommands::Passwd { name, actor } => {
            let author = actor_from(&actor).author;
            converge_auth_gitignore(repo, &grepo, &author)?;
            let password = read_account_password()?;
            let sessions = tissue_core::accounts::SessionStore::from_env(grepo.clone());
            sessions.revoke_user(&name, tissue_core::accounts::now_unix())?;
            store.passwd(&name, &password)?;
            grepo
                .commit_empty(&author, &format!("account passwd: {name}"))
                .map_err(|e| format!("writing account audit commit: {e}"))?;
            println!("updated password for {name} and revoked its sessions");
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Tokens (#159): issue/list/revoke, hash-only storage in config.yml
// ---------------------------------------------------------------------------

fn token_cmd(repo: &Path, command: TokenCommands) -> Result<(), String> {
    require_repo(repo)?;
    let grepo = git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    let store = tissue_core::tokens::TokenStore::new(grepo);
    // #174: a legacy plaintext `api_token:` line is migrated to hash-only
    // storage (one commit) on the first `token list` / `token issue` /
    // `token rotate`.
    let migrate = matches!(
        command,
        TokenCommands::List | TokenCommands::Issue { .. } | TokenCommands::Rotate { .. }
    );
    if migrate {
        match store.migrate_legacy(&tissue_author(), &now_utc()) {
            Ok(true) => println!("migrated legacy plaintext `api_token:` line to a hash-only `tokens:` entry (one commit; the plaintext stays in git history — rotate if that matters)"),
            Ok(false) => {}
            Err(e) => return Err(format!("legacy token migration failed: {e}")),
        }
    }
    match command {
        TokenCommands::Issue { label } => {
            let (secret, id) = store
                .issue(&label, &tissue_author(), &now_utc())
                .map_err(|e| e.to_string())?;
            println!("issued {id} ({label})");
            println!("token: {secret}");
            println!("stored as sha256 only in .tissue/config.yml — this is the only time the secret is shown");
            Ok(())
        }
        TokenCommands::List => {
            let entries = store.list()?;
            if store.has_legacy_plaintext_token() {
                println!("note: legacy plaintext `api_token:` line still in config.yml (migration failed or was skipped)");
            }
            if entries.is_empty() {
                println!("no managed tokens");
            }
            for t in &entries {
                println!("{}\t{}\tcreated {}", t.id, t.label, t.created);
            }
            if std::env::var("TISSUE_API_TOKEN")
                .ok()
                .filter(|t| !t.trim().is_empty())
                .is_some()
            {
                println!("(env override TISSUE_API_TOKEN is set and takes precedence for writes)");
            }
            Ok(())
        }
        TokenCommands::Revoke { id } => {
            let removed = store
                .revoke(&id, &tissue_author())
                .map_err(|e| e.to_string())?;
            println!(
                "revoked {} ({}) — it now fails closed",
                removed.id, removed.label
            );
            Ok(())
        }
        TokenCommands::Rotate { label } => {
            // #282: any legacy plaintext `api_token:` was migrated to a
            // hash-only entry above; now issue a fresh secret, printed once.
            let (secret, id) = store
                .issue(&label, &tissue_author(), &now_utc())
                .map_err(|e| e.to_string())?;
            println!("rotated: issued {id} ({label})");
            println!("token: {secret}");
            println!("stored as sha256 only in .tissue/config.yml — this is the only time the secret is shown");
            if store.has_legacy_plaintext_token() {
                eprintln!("warning: legacy plaintext `api_token:` still in config.yml — remove the line manually");
            } else {
                println!("no legacy plaintext `api_token:` line remains; revoke old tokens with `tissue token revoke` (a migrated plaintext may persist in git history)");
            }
            Ok(())
        }
    }
}

fn release_cmd(repo: &Path, command: ReleaseCommands) -> Result<(), String> {
    require_repo(repo)?;
    let grepo = git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    let releases = Releases::new(grepo);
    match command {
        ReleaseCommands::Create {
            id,
            title,
            body,
            actor,
        } => {
            let author = actor_from(&actor).author;
            releases
                .create(&id, &title, &body, &now_utc(), &author)
                .map_err(|e| format!("release create: {e}"))?;
            println!("created release {id}: {title}");
        }
        ReleaseCommands::List => {
            for rel in releases.list().map_err(|e| format!("release list: {e}"))? {
                println!("{}\t{}\t{}", rel.id, rel.status.as_str(), rel.title);
            }
        }
        ReleaseCommands::Show { id } => {
            let rel = releases
                .load(&id)
                .map_err(|e| format!("release show: {e}"))?;
            println!("id:      {}", rel.id);
            println!("title:   {}", rel.title);
            println!("status:  {}", rel.status.as_str());
            if let Some(target) = &rel.target {
                println!("target:  {target}");
            }
            println!("created: {}", rel.created);
            println!("updated: {}", rel.updated);
            let issues = releases
                .assigned_issues(&id)
                .map_err(|e| format!("release show: {e}"))?;
            println!("issues:");
            if issues.is_empty() {
                println!("  (none assigned)");
            }
            for issue in issues {
                println!("  {}\t{}\t{}", issue.id, issue.status.as_str(), issue.title);
            }
            println!("\n{}", rel.body);
        }
        ReleaseCommands::Assign {
            issue_id,
            release_id,
            actor,
        } => {
            let actor = actor_from(&actor);
            releases
                .assign(&issue_id, &release_id, &now_utc(), &actor.author, &actor.id)
                .map_err(|e| format!("release assign: {e}"))?;
            println!("assigned {issue_id} -> {release_id}");
        }
        ReleaseCommands::Cut { id, actor } => {
            let actor = actor_from(&actor);
            releases
                .cut(&id, &now_utc(), &actor.author, &actor.id)
                .map_err(|e| format!("release cut: {e}"))?;
            println!("cut {id}: status=cut, tag {id} created");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Sync / proposal loop (thin wrappers over tissue-core::sync)
// ---------------------------------------------------------------------------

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

fn core_for(repo: &Path) -> Result<Core, String> {
    require_repo(repo)?;
    let grepo = git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    Ok(Core::new(grepo))
}

fn sync_cmd(repo: &Path, id: &str, summary: &str, actor_id: &str) -> Result<(), String> {
    check_issue_id(id)?;
    let core = core_for(repo)?;
    let actor = actor_from(actor_id);
    // #137: when an `agent:` block is configured, sync also invokes the
    // agent and records the outcome; without it, record-only (unchanged).
    let (commit, agent) = core
        .sync_and_run_agent(id, &actor, &now_utc(), summary)
        .map_err(|e| format!("sync: {e}"))?;
    println!("synced {id} ({commit})");
    match agent {
        None => {
            println!("no agent configured — sync recorded the change note only");
        }
        Some(outcome) if outcome.success() => {
            println!(
                "agent run ok ({} ms) — outcome recorded",
                outcome.duration_ms
            );
        }
        Some(outcome) if outcome.timed_out => {
            println!(
                "agent run timed out after {} ms — recorded as a sync failure note",
                outcome.duration_ms
            );
        }
        Some(outcome) => {
            println!(
                "agent run failed: exit {:?} ({} ms) — recorded as a sync failure note",
                outcome.exit_code, outcome.duration_ms
            );
        }
    }
    Ok(())
}

fn propose_cmd(
    repo: &Path,
    id: &str,
    field: &str,
    current: &str,
    proposed: &str,
    rationale: &str,
    actor_id: &str,
) -> Result<(), String> {
    check_issue_id(id)?;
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
    let core = core_for(repo)?;
    let actor = actor_from(actor_id);
    let now = now_utc();
    let draft = ProposalDraft {
        now: &now,
        field,
        current,
        proposed,
        rationale,
    };
    let proposal_id = core
        .propose(id, &actor, &draft)
        .map_err(|e| format!("propose: {e}"))?;
    println!("proposed {id}/{proposal_id}: awaiting your decision (stored tag: needs-review)");
    Ok(())
}

fn decide_cmd(
    repo: &Path,
    id: &str,
    proposal_id: &str,
    decision: Decision,
    reason: Option<&str>,
    actor_id: &str,
) -> Result<(), String> {
    check_issue_id(id)?;
    let core = core_for(repo)?;
    let actor = actor_from(actor_id);
    let commit = core
        .decide(id, &actor, &now_utc(), proposal_id, decision, reason)
        .map_err(|e| format!("decide: {e}"))?;
    let verb = match decision {
        Decision::Approve => "approved",
        Decision::Reject => "rejected",
    };
    println!("{verb} {id}/{proposal_id} ({commit})");
    Ok(())
}

/// Current time as RFC3339 UTC, no external deps.
fn now_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (y, mo, d, h, mi, s) = civil_from_unix(secs);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// Days-to-civil algorithm (Howard Hinnant).
fn civil_from_unix(secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (
        y,
        m as u32,
        d as u32,
        (rem / 3600) as u32,
        ((rem % 3600) / 60) as u32,
        (rem % 60) as u32,
    )
}

/// Options for `create` (grouped — the param list was at clippy's limit).
struct CreateOpts<'a> {
    title: &'a str,
    body: Option<String>,
    project: Option<&'a str>,
    issue_type: Option<&'a str>,
    parent: Option<&'a str>,
    /// #250: optional summary paragraph.
    summary: Option<&'a str>,
}

fn create(repo: &Path, id: &str, o: &CreateOpts<'_>) -> Result<(), String> {
    let title = o.title;
    let body = o.body.clone();
    let project = o.project;
    let issue_type = o.issue_type;
    let parent = o.parent;
    let summary = o.summary;
    require_repo(repo)?;
    check_issue_id(id)?;
    // #172/#176: the id prefix must match the chosen (or default) project —
    // no silent fallback prefix.
    tissue_core::projects::validate_create_id(repo, project, id)?;
    // #211: type (default task) and parent (must exist and be a feature;
    // only task/bug may have one).
    let itype = match issue_type {
        Some(t) => IssueType::parse(t).map_err(|e| format!("type: {e}"))?,
        None => IssueType::Task,
    };
    if let Some(p) = parent {
        core_for(repo)?
            .validate_parent(id, itype, p)
            .map_err(|e| format!("parent: {e}"))?;
    }
    if issue_dir(repo, id).exists() {
        return Err(format!("issue `{id}` already exists"));
    }
    let body_text = match body {
        Some(b) => b,
        None => {
            let template = "## Summary\n\nDescribe the issue.\n\n## Acceptance criteria\n\n- [ ] First criterion\n";
            edit_body(template)?
        }
    };
    let now = now_utc();
    let mut issue = IssueFile::new(id, title, IssueStatus::Open, &body_text, &now)
        .map_err(|e| format!("building issue: {e}"))?;
    issue.set_issue_type(itype, &now);
    if let Some(p) = parent {
        issue
            .set_parent(Some(p.to_string()), &now)
            .map_err(|e| format!("parent: {e}"))?;
    }
    // #250: optional summary paragraph (multi-line allowed).
    if let Some(s) = summary {
        issue.set_summary(Some(s.to_string()), &now);
    }
    let dir = issue_dir(repo, id);
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    issue
        .write(&dir.join("issue.md"))
        .map_err(|e| format!("writing issue.md: {e}"))?;
    let grepo = git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    let author = git::Author {
        name: "tissue".to_string(),
        email: "tissue@localhost".to_string(),
    };
    grepo
        .commit_all(&author, &format!("create {id}: {title}"))
        .map_err(|e| format!("committing issue: {e}"))?;
    println!("created {id}: {title}");
    Ok(())
}

fn edit_body(template: &str) -> Result<String, String> {
    let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vi".to_string());
    let tmp = std::env::temp_dir().join(format!("tissue-{}.md", std::process::id()));
    std::fs::write(&tmp, template).map_err(|e| format!("writing template: {e}"))?;
    let status = std::process::Command::new(&editor)
        .arg(&tmp)
        .status()
        .map_err(|e| format!("running editor `{editor}`: {e}"))?;
    if !status.success() {
        return Err(format!("editor `{editor}` exited with failure"));
    }
    let text = std::fs::read_to_string(&tmp).map_err(|e| format!("reading edited body: {e}"))?;
    let _ = std::fs::remove_file(&tmp);
    Ok(text)
}

/// Resolve a project name to its issue-id prefix via `.tissue/config.yml`.
/// Returns the prefix (e.g. `IAM`) or a clear error.
fn project_prefix(repo: &Path, name: &str) -> Result<String, String> {
    tissue_core::projects::prefix_for(repo, name)
}

fn list(
    repo: &Path,
    status_filter: &[String],
    type_filter: Option<&str>,
    project: Option<&str>,
    all: bool,
    search: Option<&str>,
) -> Result<(), String> {
    require_repo(repo)?;
    for f in status_filter {
        parse_status(f)?;
    }
    // #211: --type filter (feature, task, bug).
    let type_filter = match type_filter {
        Some(t) => {
            Some(IssueType::parse(&t.to_ascii_lowercase()).map_err(|e| format!("type: {e}"))?)
        }
        None => None,
    };
    let prefix = match project {
        Some(name) => Some(project_prefix(repo, name)?),
        None => None,
    };
    let _ = all; // listing every project is the default; --all makes it explicit
    let dir = issues_dir(repo);
    let mut entries: Vec<_> = match std::fs::read_dir(&dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect(),
        Err(e) => return Err(format!("reading {}: {e}", dir.display())),
    };
    entries.sort();
    let mut any = false;
    for dir_path in entries {
        let Some(name) = dir_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
        else {
            continue;
        };
        // #154: a pending create-proposal has a directory + stream but no
        // issue.md yet — list it marked (like the API/GUI do) instead of
        // warning "skipping unreadable issue directory".
        let issue = match IssueFile::from_path(&dir_path.join("issue.md")) {
            Ok(issue) => issue,
            Err(_) => {
                let draft = core_for(repo)
                    .and_then(|core| core.creation_draft(&name).map_err(|e| e.to_string()))
                    .ok()
                    .flatten();
                match draft {
                    Some((_pid, title, _body)) => {
                        if let Some(p) = &prefix {
                            if !name.starts_with(&format!("{p}-")) {
                                continue;
                            }
                        }
                        if !status_filter.is_empty()
                            && !status_filter.iter().any(|s| s.eq_ignore_ascii_case("open"))
                        {
                            continue;
                        }
                        // #211: a creation draft is a task until approved.
                        if let Some(t) = &type_filter {
                            if *t != IssueType::Task {
                                continue;
                            }
                        }
                        // #212: drafts have no issue.md yet — match id+title.
                        if let Some(q) = search {
                            let hay = format!("{name} {title}").to_lowercase();
                            if !hay.contains(&q.to_lowercase()) {
                                continue;
                            }
                        }
                        any = true;
                        println!(
                            "{name}  (pending proposal)  {title}  [ai-proposal] [awaiting decision]"
                        );
                        continue;
                    }
                    None => {
                        eprintln!("warning: skipping unreadable issue directory {name}");
                        continue;
                    }
                }
            }
        };
        if let Some(p) = &prefix {
            if !name.starts_with(&format!("{p}-")) {
                continue;
            }
        }
        if !status_filter.is_empty()
            && !status_filter.iter().any(|s| {
                // #211: compare parsed statuses so the `closed` alias for
                // `done` matches migrated issues.
                parse_status(s)
                    .map(|st| st == issue.status)
                    .unwrap_or(false)
            })
        {
            continue;
        }
        if let Some(t) = &type_filter {
            if issue.issue_type != *t {
                continue;
            }
        }
        // #212: one shared matcher with the API (`GET /api/issues?q=`).
        if let Some(q) = search {
            if !matches_query(&issue, q) {
                continue;
            }
        }
        any = true;
        let flag = if issue.needs_review() {
            " [awaiting decision]"
        } else {
            ""
        };
        // #138: derived last-touch — who last touched the issue.
        let last_touch = core_for(repo)
            .and_then(|core| core.last_touch(&name).map_err(|e| e.to_string()))
            .unwrap_or("human");
        println!(
            "{}  {}  {}  {}  [{}]{}",
            issue.id,
            issue.status.as_str(),
            issue.issue_type.as_str(),
            issue.title,
            last_touch,
            flag
        );
    }
    if !any {
        println!("no issues");
    }
    Ok(())
}

fn parse_status(s: &str) -> Result<IssueStatus, String> {
    match s.to_ascii_lowercase().as_str() {
        "open" => Ok(IssueStatus::Open),
        "in-progress" => Ok(IssueStatus::InProgress),
        "review" => Ok(IssueStatus::Review),
        "done" | "closed" => Ok(IssueStatus::Done),
        "rejected" => Ok(IssueStatus::Rejected),
        other => Err(format!(
            "invalid status `{other}`: expected open, in-progress, review, done, or rejected"
        )),
    }
}

fn show(repo: &Path, id: &str) -> Result<(), String> {
    require_repo(repo)?;
    check_issue_id(id)?;
    let path = issue_dir(repo, id).join("issue.md");
    let issue = match IssueFile::from_path(&path) {
        Ok(issue) => issue,
        Err(_) => {
            // #154: a pending create-proposal has no issue.md yet — say so
            // clearly instead of a bare read error.
            let draft = core_for(repo)
                .and_then(|core| core.creation_draft(id).map_err(|e| e.to_string()))
                .ok()
                .flatten();
            if let Some((pid, title, body)) = draft {
                println!("id:      {id}");
                println!("title:   {title} (pending proposal {pid})");
                println!("status:  (pending approval — no issue.md yet)");
                println!("review:  AWAITING DECISION — approve the proposal to create issue.md");
                println!();
                println!("{}", body.trim_end());
                return Ok(());
            }
            return Err(format!("reading {}: {e}", path.display(), e = "not found"));
        }
    };
    println!("id:      {}", issue.id);
    println!("title:   {}", issue.title);
    match &issue.summary {
        // #250: absent summary displays as the title (spec fallback).
        Some(s) => println!("summary: {s}"),
        None => println!("summary: (title above)"),
    }
    println!("type:    {}", issue.issue_type.as_str());
    println!("status:  {}", issue.status.as_str());
    match &issue.parent {
        Some(p) => println!("parent:  {p}"),
        None => println!("parent:  (none)"),
    }
    match &issue.release {
        Some(r) => println!("release: {r}"),
        None => println!("release: (unscheduled)"),
    }
    println!(
        "tags:    {}",
        if issue.tags.is_empty() {
            "(none)".to_string()
        } else {
            issue.tags.join(", ")
        }
    );
    println!("created: {}", issue.created);
    println!("updated: {}", issue.updated);
    if issue.needs_review() {
        println!("review:  AWAITING DECISION — a proposal awaits your decision");
    }
    println!();
    println!("{}", issue.body.trim_end());
    Ok(())
}

/// `tissue serve`: read-only loopback viewer wrapping the core scan (#30).
fn pull_cmd(repo: &Path) -> Result<(), String> {
    require_repo(repo)?;
    let grepo = git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    let report = grepo.pull_rebase().map_err(|e| format!("pull: {e}"))?;
    if report.rebased {
        println!(
            "pulled: rebased onto origin ({} commit{} behind); history stays linear",
            report.commits,
            if report.commits == 1 { "" } else { "s" }
        );
        println!("next: `tissue push --force-with-lease` to update the remote");
    } else {
        println!("pulled: {}", report.note);
    }
    Ok(())
}

fn push_cmd(repo: &Path, force_with_lease: bool) -> Result<(), String> {
    require_repo(repo)?;
    let grepo = git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    grepo
        .push(force_with_lease)
        .map_err(|e| format!("push: {e}"))?;
    if force_with_lease {
        println!("pushed: fast-forwarded the remote to the rebased history (force-with-lease)");
    } else {
        println!("pushed: fast-forward");
    }
    Ok(())
}

fn serve_cmd(
    repo: &Path,
    port: Option<u16>,
    bind: Option<&str>,
    project: Option<&str>,
) -> Result<(), String> {
    let port = port.unwrap_or(serve::DEFAULT_PORT);
    // #277: loopback is the default; a non-loopback bind is only possible
    // via the explicit --bind flag (serve() warns loudly for it).
    let bind_addr = match bind {
        Some(b) => b
            .parse::<std::net::IpAddr>()
            .map_err(|e| format!("invalid --bind address `{b}`: {e}"))?,
        None => std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
    };
    let prefix = match project {
        Some(name) => Some(project_prefix(repo, name)?),
        None => None,
    };
    let gui_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../gui");
    serve::serve(
        repo.to_path_buf(),
        bind_addr,
        port,
        gui_root,
        prefix.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_from_unix_epoch() {
        // 2026-10-08T00:00:00Z = 1791436800 (a known Wednesday).
        let (y, m, d, h, mi, s) = civil_from_unix(1_791_417_600);
        assert_eq!((y, m, d, h, mi, s), (2026, 10, 8, 0, 0, 0));
    }

    #[test]
    fn parse_status_accepts_known_values() {
        assert!(parse_status("open").is_ok());
        assert!(parse_status("IN-PROGRESS").is_ok());
        assert!(parse_status("review").is_ok());
        assert!(parse_status("done").is_ok());
        assert!(parse_status("closed").is_ok(), "legacy alias for done");
        assert!(parse_status("rejected").is_ok());
        assert_eq!(parse_status("closed").unwrap(), IssueStatus::Done);
        assert!(parse_status("nope").is_err());
    }
}
