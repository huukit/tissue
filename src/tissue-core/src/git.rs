//! Git operations: every mutation is a commit; offline local repo only (PoC).
//!
//! PoC decision: shell out to the git CLI; `gix` deferred (ADR-001).
//! A [`Repo`] is a working tree plus its `.git`; operations stay inside it.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::human;

#[derive(Debug)]
pub enum Error {
    /// git CLI missing or unusable.
    GitUnavailable,
    Io(String),
    /// git exited non-zero: (args summary, stderr).
    CommandFailed(String, String),
    /// A path resolved outside the issue repo working tree.
    PathOutsideRepo(String),
    Human(human::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::GitUnavailable => write!(f, "git CLI not found or not executable"),
            Error::Io(m) => write!(f, "io error: {m}"),
            Error::CommandFailed(args, stderr) => write!(f, "git {args} failed: {stderr}"),
            Error::PathOutsideRepo(p) => write!(f, "path escapes the issue repo: {p}"),
            Error::Human(e) => write!(f, "human format error: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<human::Error> for Error {
    fn from(e: human::Error) -> Self {
        Error::Human(e)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// A commit author, expressed as git name/email. Human approvals are
/// authored by the human identity; agent writes by the agent identity
/// (issue #12: "author = the actor").
#[derive(Debug, Clone)]
pub struct Author {
    pub name: String,
    pub email: String,
}

/// Run one git command inside the repo working tree.
fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        // #228: commit/rebase spawn `git maintenance run --auto --detach`,
        // which git never reaps; in a sandbox with a non-reaping PID 1 those
        // become permanent zombies and eventually fork() fails with EAGAIN.
        .arg("-c")
        .arg("gc.auto=0")
        .arg("-c")
        .arg("maintenance.auto=0")
        .args(args)
        .output()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => Error::GitUnavailable,
            _ => Error::Io(e.to_string()),
        })?;
    if !output.status.success() {
        return Err(Error::CommandFailed(
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// An issue repo: a git working tree containing `.tissue/`.
#[derive(Clone)]
pub struct Repo {
    root: PathBuf,
    /// #194: serializes mutating git operations (add+commit) within this
    /// process, keyed by repo root — concurrent serve handlers on the same
    /// repo cannot interleave `git add -A` / `git commit`.
    mutation_lock: std::sync::Arc<std::sync::Mutex<()>>,
}

/// Process-wide map of per-repo mutation locks (#194).
static MUTATION_LOCKS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<std::sync::Mutex<()>>>>,
> = std::sync::OnceLock::new();

fn mutation_lock_for(root: &Path) -> std::sync::Arc<std::sync::Mutex<()>> {
    let map =
        MUTATION_LOCKS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut map = map.lock().unwrap();
    map.entry(root.to_path_buf()).or_default().clone()
}

/// Outcome of `tissue pull` (#110).
#[derive(Debug, Default)]
pub struct PullReport {
    /// Whether HEAD moved (a rebase actually happened).
    pub rebased: bool,
    /// How many commits HEAD and the remote tip were apart.
    pub commits: usize,
    /// Human-facing note (e.g. remote has no branch yet).
    pub note: String,
}

impl Repo {
    /// Wrap an existing working tree; verifies it is a git repository.
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        git(&root, &["rev-parse", "--git-dir"])?;
        Ok(Repo {
            mutation_lock: mutation_lock_for(&root),
            root,
        })
    }

    pub fn open_without_cli(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        if !root.join(".git").exists() {
            return Err(Error::Io(format!(
                "not a git working tree (no `.git` in {})",
                root.display()
            )));
        }
        Ok(Repo {
            mutation_lock: mutation_lock_for(&root),
            root,
        })
    }

    /// `tissue init`: create a fresh issue repo at `root`
    /// (git init + initial empty commit + `.tissue/` skeleton).
    pub fn init(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        std::fs::create_dir_all(&root)?;
        // `main` matches the repo convention and the bare-remote default;
        // older gits default to `master`, which would desync clones.
        git(&root, &["init", "--initial-branch", "main"])?;
        git(&root, &["config", "user.name", "tissue"])?;
        git(&root, &["config", "user.email", "tissue@localhost"])?;
        let tissue = root.join(".tissue");
        std::fs::create_dir_all(tissue.join("issues"))?;
        std::fs::create_dir_all(tissue.join("releases"))?;
        let repo = Repo {
            mutation_lock: mutation_lock_for(&root),
            root: root.clone(),
        };
        // Initial (empty) commit so every later mutation has a base; keeps history linear.
        git(
            &root,
            &[
                "-c",
                "user.name=tissue",
                "-c",
                "user.email=tissue@localhost",
                "commit",
                "--allow-empty",
                "-m",
                "tissue init",
            ],
        )?;
        Ok(repo)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolve a relative path inside the working tree, rejecting traversal.
    pub fn resolve(&self, rel: &[&str]) -> Result<PathBuf> {
        let mut path = self.root.clone();
        for part in rel {
            if part.contains("..") || part.contains('/') || part.contains('\\') || part.is_empty() {
                return Err(Error::PathOutsideRepo(part.to_string()));
            }
            path.push(part);
        }
        Ok(path)
    }

    /// The last commit's short id, for tests and diagnostics.
    pub fn head_short(&self) -> Result<String> {
        Ok(git(&self.root, &["rev-parse", "--short", "HEAD"])?
            .trim()
            .to_string())
    }

    /// A file's contents as committed at HEAD (repo-root-relative path).
    /// Errors when there is no HEAD yet or the path is not tracked.
    pub fn show_file_at_head(&self, rel_path: &str) -> Result<String> {
        git(&self.root, &["show", &format!("HEAD:{rel_path}")])
    }

    /// Stage everything and create exactly one commit. Returns its short id.
    pub fn commit_all(&self, author: &Author, message: &str) -> Result<String> {
        // #194: serialize add+commit per repo so concurrent writers cannot
        // interleave (a torn add would commit another handler's half-write).
        let _guard = self.mutation_lock.lock().unwrap();
        self.commit_all_locked(author, message)
    }

    pub fn commit_empty(&self, author: &Author, message: &str) -> Result<String> {
        let _guard = self.mutation_lock.lock().unwrap();
        let tree = git(&self.root, &["rev-parse", "HEAD^{tree}"])?;
        let parent = git(&self.root, &["rev-parse", "HEAD"])?;
        let tree = tree.trim();
        let parent = parent.trim();
        let commit = git(
            &self.root,
            &[
                "-c",
                &format!("user.name={}", author.name),
                "-c",
                &format!("user.email={}", author.email),
                "commit-tree",
                tree,
                "-p",
                parent,
                "-m",
                message,
            ],
        )?;
        let commit = commit.trim();
        git(&self.root, &["update-ref", "HEAD", commit])?;
        self.head_short()
    }

    pub fn commit_path(&self, rel_path: &str, author: &Author, message: &str) -> Result<String> {
        if rel_path.is_empty()
            || rel_path.starts_with('/')
            || rel_path
                .split('/')
                .any(|part| part.is_empty() || matches!(part, "." | ".."))
        {
            return Err(Error::PathOutsideRepo(rel_path.to_string()));
        }
        let _guard = self.mutation_lock.lock().unwrap();
        git(&self.root, &["add", "--", rel_path])?;
        git(
            &self.root,
            &[
                "-c",
                &format!("user.name={}", author.name),
                "-c",
                &format!("user.email={}", author.email),
                "commit",
                "--only",
                "-m",
                message,
                "--",
                rel_path,
            ],
        )?;
        self.head_short()
    }

    /// #242: run `f` while holding this repo's mutation lock. Use for
    /// write+commit sequences that must be atomic: a concurrent `git add -A`
    /// must never observe a temp file mid-rename (readdir lists
    /// `.issue.md.tmp`, the writer renames it away, git then stats the
    /// vanished path and dies with "unable to stat" — the flake behind
    /// `serve_concurrent_writes_and_slow_client`).
    pub fn mutate<T, E>(
        &self,
        f: impl FnOnce(&Self) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let _guard = self.mutation_lock.lock().unwrap();
        f(self)
    }

    /// Stage everything and create exactly one commit. The caller must
    /// already hold the mutation lock (via [`Repo::mutate`]); same #194
    /// semantics as `commit_all`.
    pub fn commit_all_locked(&self, author: &Author, message: &str) -> Result<String> {
        // #242: stage everything EXCEPT in-flight temp files. Writers outside
        // the mutation lock (CLI, core stream appends) can rename their
        // `.foo.tmp` away mid-scan, and a plain `git add -A` then dies with
        // "unable to stat" — excluding tmp pathspecs removes the race at the
        // git level for every writer. Each writer renames its own tmp to the
        // real name before committing, so nothing staged is lost.
        git(&self.root, &["add", "-A", "--", ".", ":(exclude)**/*.tmp"])?;
        // #194/#242: the "already committed" check must ignore untracked
        // leftovers (e.g. a tmp from a crashed writer) — never staged anyway.
        let status = git(
            &self.root,
            &["status", "--porcelain", "--untracked-files=no"],
        )?;
        if status.trim().is_empty() {
            return self.head_short();
        }
        git(
            &self.root,
            &[
                "-c",
                &format!("user.name={}", author.name),
                "-c",
                &format!("user.email={}", author.email),
                "commit",
                "-m",
                message,
            ],
        )?;
        self.head_short()
    }

    /// Working-tree status in `--porcelain` form; empty when clean.
    pub fn status_porcelain(&self) -> Result<String> {
        git(&self.root, &["status", "--porcelain"])
    }

    /// Stage everything and create one commit; nothing if the tree is clean.
    pub fn commit_all_if_changed(&self, author: &Author, message: &str) -> Result<Option<String>> {
        let status = git(&self.root, &["status", "--porcelain"])?;
        if status.trim().is_empty() {
            return Ok(None);
        }
        self.commit_all(author, message).map(Some)
    }

    /// Create an annotated tag `name` at HEAD. Fails if the tag exists.
    pub fn create_tag(&self, name: &str, message: &str) -> Result<()> {
        git(
            &self.root,
            &[
                "-c",
                "user.name=tissue",
                "-c",
                "user.email=tissue@localhost",
                "tag",
                "-a",
                name,
                "-m",
                message,
            ],
        )
        .map(|_| ())
    }

    /// `tissue pull` (#110): fetch origin and rebase onto it. Never a
    /// merge commit (audit-trail invariant, AGENTS.md §2). On a conflicted
    /// rebase the operation is aborted, leaving the tree untouched, and
    /// the affected issue ids are returned for manual resolution guidance.
    pub fn pull_rebase(&self) -> Result<PullReport> {
        git(&self.root, &["fetch", "origin"])?;
        let branch = self.current_branch().unwrap_or_else(|_| "main".to_string());
        let upstream_ref = format!("origin/{branch}");
        let has_upstream = git(&self.root, &["rev-parse", "--verify", &upstream_ref]).is_ok();
        if !has_upstream {
            return Ok(PullReport {
                rebased: false,
                commits: 0,
                note: format!("remote has no `{branch}` branch yet — nothing to rebase onto"),
            });
        }
        let head_before = git(&self.root, &["rev-parse", "HEAD"])?;
        let behind = git(
            &self.root,
            &["rev-list", "--count", &format!("HEAD..{upstream_ref}")],
        )?
        .trim()
        .parse::<usize>()
        .unwrap_or(0);
        if git(&self.root, &["rev-parse", &upstream_ref])?.trim() == head_before.trim() {
            return Ok(PullReport {
                rebased: false,
                commits: 0,
                note: "already up to date".into(),
            });
        }
        match git(&self.root, &["rebase", &upstream_ref]) {
            Ok(_) => {}
            Err(e) => {
                // Abort the in-progress rebase so the tree is untouched,
                // then name the conflicted issues (both sides' changes).
                let _ = git(&self.root, &["rebase", "--abort"]);
                let ids = self
                    .changed_issue_ids(head_before.trim(), &upstream_ref)
                    .unwrap_or_default();
                return Err(Error::CommandFailed(
                    format!(
                        "rebase onto {upstream_ref} conflicted (aborted, tree untouched) — affected issues: {} — resolve manually with plain git and re-run tissue pull. {e}",
                        if ids.is_empty() {
                            "(none identified)".to_string()
                        } else {
                            ids.join(", ")
                        }
                    ),
                    String::new(),
                ));
            }
        }
        let head_after = git(&self.root, &["rev-parse", "HEAD"])?;
        Ok(PullReport {
            rebased: head_before.trim() != head_after.trim(),
            commits: behind,
            note: String::new(),
        })
    }

    /// Current branch name (HEAD symbolic ref).
    pub fn current_branch(&self) -> Result<String> {
        let out = git(&self.root, &["rev-parse", "--abbrev-ref", "HEAD"])?;
        Ok(out.trim().to_string())
    }

    /// Issues whose files changed between two commits — used by pull's
    /// conflict guidance to name exactly what needs manual attention.
    pub fn changed_issue_ids(&self, from: &str, to: &str) -> Result<Vec<String>> {
        let out = git(
            &self.root,
            &["diff", "--name-only", from, to, "--", ".tissue/issues"],
        )?;
        let mut ids = Vec::new();
        for line in out.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.split('/').collect();
            if parts.len() >= 3 && parts[0] == ".tissue" && parts[1] == "issues" {
                ids.push(parts[2].to_string());
            }
        }
        Ok(ids)
    }

    /// `tissue push` (#110): FF-only push; after a rebase the local history
    /// diverged from the remote's old tip, so `--force-with-lease` is the
    /// correct non-destructive form. Refuses anything else.
    pub fn push(&self, force_with_lease: bool) -> Result<()> {
        let branch = self.current_branch().unwrap_or_else(|_| "main".to_string());
        let args: Vec<String> = if force_with_lease {
            vec![
                "push".into(),
                "--force-with-lease".into(),
                "origin".into(),
                format!("refs/heads/{branch}:refs/heads/{branch}"),
            ]
        } else {
            vec![
                "push".into(),
                "origin".into(),
                format!("refs/heads/{branch}:refs/heads/{branch}"),
            ]
        };
        let argrefs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        git(&self.root, &argrefs).map(|_| ())
    }

    /// Number of commits reachable from HEAD (commit-per-mutation check).
    pub fn commit_count(&self) -> Result<usize> {
        let out = git(&self.root, &["rev-list", "--count", "HEAD"])?;
        out.trim()
            .parse::<usize>()
            .map_err(|_| Error::CommandFailed("rev-list --count".into(), out))
    }

    /// Commit log for a repo-root-relative path (e.g. `.tissue/issues/IAM-1`),
    /// newest first. Empty when the path has no commits (#252 human-side
    /// history). The caller must validate the path segments (issue ids are
    /// charset-guarded upstream) — this runs `git log -- <path>` verbatim.
    pub fn log_path(&self, rel_path: &str) -> Result<Vec<CommitInfo>> {
        // %x1f (unit separator) keeps fields apart even with odd messages.
        let out = git(
            &self.root,
            &[
                "log",
                "--format=%h%x1f%cI%x1f%an <%ae>%x1f%s",
                "--",
                rel_path,
            ],
        )?;
        let mut entries = Vec::new();
        for line in out.lines() {
            let mut parts = line.splitn(4, '\u{1f}');
            let (Some(sha), Some(ts), Some(actor), Some(summary)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            entries.push(CommitInfo {
                sha: sha.to_string(),
                ts: ts.to_string(),
                actor: actor.to_string(),
                summary: summary.to_string(),
            });
        }
        Ok(entries)
    }
}

/// One commit as returned by `Repo::log_path` (#252).
#[derive(Debug, Clone, serde::Serialize)]
pub struct CommitInfo {
    pub sha: String,
    pub ts: String,
    pub actor: String,
    pub summary: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_repo(tag: &str) -> (PathBuf, Repo) {
        let dir =
            std::env::temp_dir().join(format!("tissue-git-test-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = Repo::init(&dir).unwrap();
        (dir, repo)
    }

    #[test]
    fn commit_all_never_stages_tmp_files_242() {
        // #242: a leftover/in-flight `.tmp` from a concurrent (or crashed)
        // writer must not break `git add` ("unable to stat") and must not be
        // committed.
        let (dir, repo) = temp_repo("tmp-242");
        let sub = dir.join("work");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("a.txt"), "a").unwrap();
        std::fs::write(sub.join(".a.txt.tmp"), "partial").unwrap();
        let author = Author {
            name: "t".into(),
            email: "t@localhost".into(),
        };
        let sha = repo.commit_all(&author, "add a").unwrap();
        assert!(!sha.is_empty());
        let tracked = git(&dir, &["ls-files"]).unwrap();
        assert!(
            tracked.contains("work/a.txt"),
            "real file committed: {tracked}"
        );
        assert!(!tracked.contains(".tmp"), "tmp excluded: {tracked}");
        // the already-committed check ignores the untracked tmp leftover
        let status = git(&dir, &["status", "--porcelain", "--untracked-files=no"]).unwrap();
        assert!(
            status.trim().is_empty(),
            "tree clean of tracked changes: {status}"
        );
        // second commit_all with no tracked changes = no new commit
        let sha2 = repo.commit_all(&author, "nothing").unwrap();
        assert_eq!(sha, sha2, "already-committed path returns HEAD");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn init_creates_linear_history_with_one_commit() {
        let (dir, repo) = temp_repo("init");
        assert!(dir.join(".tissue/issues").is_dir());
        assert!(dir.join(".tissue/releases").is_dir());
        assert_eq!(repo.commit_count().unwrap(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mutation_produces_exactly_one_commit_with_actor_author() {
        let (dir, repo) = temp_repo("commit");
        let author = Author {
            name: "agent:dev-1".into(),
            email: "agent-dev-1@tissue.local".into(),
        };
        std::fs::write(dir.join(".tissue/issues/IAM-1.md"), "x").unwrap();
        let head = repo.commit_all(&author, "add issue").unwrap();
        assert_eq!(repo.commit_count().unwrap(), 2);
        let log = git(&dir, &["log", "-1", "--format=%an %s"]).unwrap();
        assert!(log.contains("agent:dev-1"));
        assert!(log.contains("add issue"));
        assert_eq!(repo.head_short().unwrap(), head);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_audit_commit_never_includes_staged_secrets() {
        let (dir, repo) = temp_repo("empty-audit");
        let author = Author {
            name: "human:alice".into(),
            email: "human-alice@tissue.local".into(),
        };
        std::fs::write(dir.join("tracked.txt"), "base").unwrap();
        repo.commit_all(&author, "base").unwrap();
        std::fs::write(dir.join(".tissue/accounts.yml"), "secret").unwrap();
        git(&dir, &["add", "-f", ".tissue/accounts.yml"]).unwrap();
        let tree_before = git(&dir, &["rev-parse", "HEAD^{tree}"]).unwrap();
        let count_before = repo.commit_count().unwrap();
        repo.commit_empty(&author, "account add: alice").unwrap();
        assert_eq!(repo.commit_count().unwrap(), count_before + 1);
        assert_eq!(
            git(&dir, &["rev-parse", "HEAD^{tree}"]).unwrap(),
            tree_before
        );
        let logged = git(&dir, &["log", "-1", "--format=%an <%ae> %s"]).unwrap();
        assert!(logged.contains("human:alice"), "{logged}");
        assert!(logged.contains("account add: alice"), "{logged}");
        let committed = git(&dir, &["ls-tree", "-r", "HEAD", "--name-only"]).unwrap();
        assert!(!committed.contains("accounts.yml"), "{committed}");
        let staged = git(&dir, &["diff", "--cached", "--name-only"]).unwrap();
        assert!(staged.contains("accounts.yml"), "{staged}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_limited_commit_excludes_other_staged_files() {
        let (dir, repo) = temp_repo("path-commit");
        let author = Author {
            name: "human:alice".into(),
            email: "human-alice@tissue.local".into(),
        };
        std::fs::write(dir.join(".gitignore"), ".tissue/accounts.yml\n").unwrap();
        std::fs::write(dir.join(".tissue/accounts.yml"), "secret").unwrap();
        git(&dir, &["add", "-f", ".tissue/accounts.yml"]).unwrap();
        repo.commit_path(".gitignore", &author, "converge gitignore")
            .unwrap();
        let committed = git(&dir, &["ls-tree", "-r", "HEAD", "--name-only"]).unwrap();
        assert!(committed.contains(".gitignore"), "{committed}");
        assert!(!committed.contains("accounts.yml"), "{committed}");
        let staged = git(&dir, &["diff", "--cached", "--name-only"]).unwrap();
        assert!(staged.contains("accounts.yml"), "{staged}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clean_tree_commit_is_skipped() {
        let (dir, repo) = temp_repo("clean");
        let author = Author {
            name: "n".into(),
            email: "e".into(),
        };
        assert!(repo
            .commit_all_if_changed(&author, "noop")
            .unwrap()
            .is_none());
        assert_eq!(repo.commit_count().unwrap(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_traversal_is_rejected() {
        let (dir, repo) = temp_repo("traversal");
        assert!(repo
            .resolve(&[".tissue", "issues", "..", "..", "etc"])
            .is_err());
        assert!(repo.resolve(&[".tissue", "is/sues"]).is_err());
        assert!(repo.resolve(&[".tissue", ""]).is_err());
        assert!(repo
            .resolve(&[".tissue", "issues", "IAM-42", "issue.md"])
            .is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_rejects_non_git_dir() {
        let dir =
            std::env::temp_dir().join(format!("tissue-git-test-nogit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(matches!(Repo::open(&dir), Err(Error::CommandFailed(_, _))));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
