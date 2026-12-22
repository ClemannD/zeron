//! Fork: worktree housekeeping behind the clemann-worktrees plugin
//! (apps/zgx/plugins-fork/clemann-worktrees), run on the device the call
//! reaches (forwarded there like the other repository calls).
//!
//!   `ForkListWorktrees {}` → `{ root, disks, worktrees }`: every linked
//!   worktree of the repositories this device's projects and chats use, what
//!   removing its folder would lose (`blockers`), whether its work is merged
//!   (`finished`), its chats, and its size once measured.
//!   `ForkRemoveWorktree { path, archiveChats?, discardLocal? }` → `{ path,
//!   branchDeleted, archived }`: removes one worktree's folder after checking
//!   it again.
//!   `ForkPruneWorktrees { repoPath }` → `{ pruned, skipped }`.
//!   `ForkDiskStatus {}` → `{ disks }`: free space where worktrees live.
//!
//! A folder is removed only with `git worktree remove` (never `--force`), which
//! refuses tracked or untracked changes itself. The branch stays unless it is
//! Zeron's own (`zeron/…`) and the default branch already contains it, so
//! commits that were never pushed are never lost.
//!
//! `git worktree remove` deletes ignored files without asking, so ignored
//! files that aren't build output or a copy of the main checkout's
//! (`localFiles`) stop a removal unless the call passes `discardLocal`.
//!
//! Kept in its own file so rpc.rs carries only the hooks.
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use zeron_proto::{ChangeRequestState, Chat, Session, SessionStatus};
use zeron_rpc::{RpcError, RpcReply, parse_params};

use super::EngineRpc;

pub(super) const LIST: &str = "ForkListWorktrees";
pub(super) const REMOVE: &str = "ForkRemoveWorktree";
pub(super) const PRUNE: &str = "ForkPruneWorktrees";
pub(super) const DISK: &str = "ForkDiskStatus";

const GIT_TIMEOUT: Duration = Duration::from_secs(30);
const PR_TTL: Duration = Duration::from_secs(10 * 60);
const PR_ERROR_TTL: Duration = Duration::from_secs(2 * 60);
const SIZE_TTL: Duration = Duration::from_secs(30 * 60);
/// How long a worktree must go without git activity before it counts as
/// removable. A new worktree has no commits of its own, so it looks merged.
const IDLE: Duration = Duration::from_secs(24 * 60 * 60);
/// Entries read while looking for local files. A folder with more counts as local.
const LOCAL_SCAN_LIMIT: usize = 20_000;
/// Larger files aren't compared with the main checkout's copy.
const LOCAL_COMPARE_LIMIT: u64 = 8 * 1024 * 1024;
const IN_PROGRESS: &[(&str, &str)] = &[
    ("rebase-merge", "rebase"),
    ("rebase-apply", "rebase"),
    ("MERGE_HEAD", "merge"),
    ("CHERRY_PICK_HEAD", "cherry-pick"),
    ("REVERT_HEAD", "revert"),
    ("BISECT_LOG", "bisect"),
];

pub(super) fn handles(method: &str) -> bool {
    matches!(method, LIST | REMOVE | PRUNE | DISK)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Disk {
    path: String,
    available_bytes: u64,
    total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PullRequest {
    number: u64,
    url: String,
    state: ChangeRequestState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ChatRef {
    id: String,
    title: Option<String>,
    archived: bool,
    busy: bool,
}

/// One entry of `git worktree list --porcelain`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Listed {
    path: PathBuf,
    head: Option<String>,
    branch: Option<String>,
    detached: bool,
    locked: bool,
    prunable: bool,
}

/// What git says about a linked worktree's folder and branch.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct GitState {
    missing: bool,
    changes: usize,
    operation: Option<&'static str>,
    default_ref: Option<String>,
    /// Commits on HEAD that the default branch lacks.
    ahead: Option<u64>,
    /// Commits on HEAD that no remote-tracking branch has.
    local_only: Option<u64>,
    /// Commits only a detached HEAD holds: removing the folder drops them.
    detached_only: u64,
    /// Ignored files and folders that exist only in this worktree.
    local_files: Vec<String>,
    /// Time since the last git activity, when it could be read.
    idle: Option<Duration>,
}

impl GitState {
    fn blockers(&self, listed: &Listed) -> Vec<String> {
        let mut out = Vec::new();
        if self.missing {
            out.push("The folder is already gone. Prune it instead.".into());
            return out;
        }
        if listed.locked {
            out.push("Locked with git worktree lock.".into());
        }
        if self.changes > 0 {
            out.push(match self.changes {
                usize::MAX => "git status failed, so it may have uncommitted changes.".into(),
                1 => "1 uncommitted change.".into(),
                n => format!("{n} uncommitted changes."),
            });
        }
        if let Some(op) = self.operation {
            out.push(format!("A {op} is in progress."));
        }
        if self.detached_only > 0 {
            out.push(format!(
                "{} commit(s) on a detached HEAD that no branch has.",
                self.detached_only
            ));
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Report {
    repo_path: String,
    path: String,
    branch: Option<String>,
    head: Option<String>,
    managed: bool,
    missing: bool,
    locked: bool,
    changes: usize,
    operation: Option<&'static str>,
    default_ref: Option<String>,
    ahead: Option<u64>,
    local_only: Option<u64>,
    pull_request: Option<PullRequest>,
    size_bytes: Option<u64>,
    sizing: bool,
    chats: Vec<ChatRef>,
    blockers: Vec<String>,
    local_files: Vec<String>,
    finished: bool,
    removable: bool,
}

impl EngineRpc {
    pub(super) async fn fork_worktrees(
        &self,
        method: &str,
        params: &Json,
    ) -> Result<RpcReply, RpcError> {
        match method {
            LIST => self.list_worktrees().await,
            REMOVE => self.remove_worktree(params.clone()).await,
            PRUNE => self.prune_worktrees(params.clone()).await,
            DISK => RpcReply::value(&json!({ "disks": disks(&[self.worktree_root(), home()]) })),
            other => Err(RpcError::Failed(format!("unknown method {other}"))),
        }
    }

    fn worktree_root(&self) -> PathBuf {
        PathBuf::from(self.repos.worktree_settings().effective_directory)
    }

    fn device_chats(&self) -> (Vec<Chat>, Vec<Session>) {
        let device = self.doc_host.device_id().to_owned();
        let chats = self
            .workspace
            .read_chats()
            .unwrap_or_default()
            .into_iter()
            .filter(|chat| chat.device_id == device)
            .collect();
        let sessions = self.workspace.read_sessions().unwrap_or_default();
        (chats, sessions)
    }

    async fn list_worktrees(&self) -> Result<RpcReply, RpcError> {
        let root = self.worktree_root();
        let (chats, sessions) = self.device_chats();
        let device = self.doc_host.device_id().to_owned();
        let mut seeds: Vec<PathBuf> = self
            .workspace
            .read_spaces()
            .unwrap_or_default()
            .into_iter()
            .filter(|space| space.device_id == device)
            .map(|space| PathBuf::from(space.path))
            .chain(
                chats
                    .iter()
                    .filter_map(|chat| chat.cwd.as_ref().map(PathBuf::from)),
            )
            .filter(|path| path.is_dir())
            .collect();
        seeds.sort();
        seeds.dedup();
        let commons: Vec<PathBuf> = futures::stream::iter(seeds)
            .map(|seed| async move { common_dir(&seed).await.ok() })
            .buffer_unordered(8)
            .filter_map(|found| async move { found })
            .collect::<HashSet<_>>()
            .await
            .into_iter()
            .collect();

        let mut entries = Vec::new();
        for common in &commons {
            let Ok(listed) = list(common).await else {
                continue;
            };
            let Some((main, linked)) = listed.split_first() else {
                continue;
            };
            for entry in linked {
                entries.push((common.clone(), main.path.clone(), entry.clone()));
            }
        }
        let mut reports: Vec<Report> = futures::stream::iter(entries)
            .map(|(common, main, entry)| {
                let (root, chats, sessions) = (&root, &chats, &sessions);
                async move {
                    let state = inspect(&common, &entry).await;
                    let pr = if state.missing || state.ahead == Some(0) || entry.branch.is_none() {
                        None
                    } else {
                        pull_request(&entry).await
                    };
                    report(&main, entry, state, pr, root, chats, sessions)
                }
            })
            .buffer_unordered(6)
            .collect()
            .await;
        reports.sort_by(|a, b| (&a.repo_path, &a.path).cmp(&(&b.repo_path, &b.path)));
        RpcReply::value(&json!({
            "root": root.to_string_lossy(),
            "disks": disks(&[root.clone(), home()]),
            "worktrees": reports,
        }))
    }

    async fn remove_worktree(&self, params: Json) -> Result<RpcReply, RpcError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct P {
            path: String,
            #[serde(default)]
            archive_chats: bool,
            #[serde(default)]
            discard_local: bool,
        }
        let p: P = parse_params(params)?;
        let failed = |why: String| RpcError::Failed(why);
        let path = std::fs::canonicalize(&p.path).map_err(|_| {
            failed("This worktree's folder is already gone. Prune it instead.".into())
        })?;
        let common = common_dir(&path).await.map_err(failed)?;
        let listed = list(&common).await.map_err(failed)?;
        let entry = listed
            .iter()
            .skip(1)
            .find(|entry| same_path(&entry.path, &path))
            .cloned()
            .ok_or_else(|| {
                failed("Only a linked worktree can be removed, never the main checkout.".into())
            })?;
        let state = inspect(&common, &entry).await;
        let blockers = state.blockers(&entry);
        if !blockers.is_empty() {
            return Err(failed(format!("Kept the worktree: {}", blockers.join(" "))));
        }
        if !state.local_files.is_empty() && !p.discard_local {
            return Err(failed(format!(
                "Kept the worktree: git ignores these files and they exist only here: {}.",
                state.local_files.join(", ")
            )));
        }
        let (chats, sessions) = self.device_chats();
        let using = chats_in(&path, &chats, &sessions);
        if using.iter().any(|chat| chat.busy) {
            return Err(failed("A chat is running in this worktree.".into()));
        }
        let open: Vec<String> = using
            .iter()
            .filter(|c| !c.archived)
            .map(|c| c.id.clone())
            .collect();
        if !open.is_empty() && !p.archive_chats {
            return Err(failed(format!(
                "{} chat(s) still use this worktree. Archive them first.",
                open.len()
            )));
        }
        for id in &open {
            self.workspace
                .set_chat_archived(id, true)
                .map_err(|err| failed(err.to_string()))?;
        }
        let removed = remove(&common, &entry, &state).await;
        let branch_deleted = match removed {
            Ok(deleted) => deleted,
            Err(why) => {
                for id in &open {
                    let _ = self.workspace.set_chat_archived(id, false);
                }
                return Err(failed(why));
            }
        };
        forget_size(&path);
        RpcReply::value(&json!({
            "path": path.to_string_lossy(),
            "branchDeleted": branch_deleted,
            "archived": open,
        }))
    }

    async fn prune_worktrees(&self, params: Json) -> Result<RpcReply, RpcError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct P {
            repo_path: String,
        }
        let p: P = parse_params(params)?;
        let common = common_dir(Path::new(&p.repo_path))
            .await
            .map_err(RpcError::Failed)?;
        let (pruned, skipped) = prune(&common).await.map_err(RpcError::Failed)?;
        RpcReply::value(&json!({ "pruned": pruned, "skipped": skipped }))
    }
}

fn home() -> PathBuf {
    crate::repos::home_dir()
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b || std::fs::canonicalize(a).is_ok_and(|a| a == b)
}

fn report(
    main: &Path,
    entry: Listed,
    state: GitState,
    pull_request: Option<PullRequest>,
    root: &Path,
    chats: &[Chat],
    sessions: &[Session],
) -> Report {
    let canonical = std::fs::canonicalize(&entry.path).unwrap_or_else(|_| entry.path.clone());
    let managed = std::fs::canonicalize(root).is_ok_and(|root| canonical.starts_with(root));
    let chats = chats_in(&canonical, chats, sessions);
    let blockers = state.blockers(&entry);
    let finished = state.ahead == Some(0)
        || pull_request
            .as_ref()
            .is_some_and(|pr| pr.state == ChangeRequestState::Merged);
    let removable = blockers.is_empty()
        && state.local_files.is_empty()
        && state.idle.is_some_and(|idle| idle >= IDLE)
        && finished
        && managed
        && chats.iter().all(|chat| chat.archived && !chat.busy);
    let (size_bytes, sizing) = if state.missing {
        (None, false)
    } else {
        size_of(&canonical)
    };
    Report {
        repo_path: main.to_string_lossy().into_owned(),
        path: entry.path.to_string_lossy().into_owned(),
        branch: entry.branch.clone(),
        head: entry.head.clone(),
        managed,
        missing: state.missing,
        locked: entry.locked,
        changes: state.changes,
        operation: state.operation,
        default_ref: state.default_ref.clone(),
        ahead: state.ahead,
        local_only: state.local_only,
        pull_request,
        size_bytes,
        sizing,
        chats,
        blockers,
        local_files: state.local_files,
        finished,
        removable,
    }
}

fn chats_in(worktree: &Path, chats: &[Chat], sessions: &[Session]) -> Vec<ChatRef> {
    let now = chrono::Utc::now();
    chats
        .iter()
        .filter(|chat| {
            chat.cwd.as_deref().is_some_and(|cwd| {
                let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| PathBuf::from(cwd));
                cwd.starts_with(worktree)
            })
        })
        .map(|chat| ChatRef {
            id: chat.id.clone(),
            title: chat.title.clone(),
            archived: chat.archived,
            busy: sessions.iter().any(|s| {
                s.chat_id == chat.id
                    && matches!(
                        s.activity_status(),
                        SessionStatus::Working | SessionStatus::AwaitingInput
                    )
                    && !zeron_proto::view::session_stale(s, now)
            }),
        })
        .collect()
}

async fn git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.as_std_mut().creation_flags(0x08000000);
    }
    cmd.arg("-C")
        .arg(cwd)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(GIT_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("git {} timed out", args.first().unwrap_or(&"")))?
        .map_err(|err| format!("git could not start: {err}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(match stderr.trim() {
            "" => format!("git {} failed", args.first().unwrap_or(&"")),
            message => format!("git: {message}"),
        })
    }
}

async fn count(cwd: &Path, args: &[&str]) -> Option<u64> {
    git(cwd, args).await.ok()?.trim().parse().ok()
}

/// The repository's shared git folder, as an absolute path.
pub(super) async fn common_dir(path: &Path) -> Result<PathBuf, String> {
    let out = git(path, &["rev-parse", "--git-common-dir"]).await?;
    let dir = PathBuf::from(out.trim());
    let dir = if dir.is_absolute() {
        dir
    } else {
        path.join(dir)
    };
    std::fs::canonicalize(&dir).map_err(|err| format!("{}: {err}", dir.display()))
}

/// `git worktree list`, the main worktree first.
pub(super) async fn list(common: &Path) -> Result<Vec<Listed>, String> {
    let out = match git(common, &["worktree", "list", "--porcelain", "-z"]).await {
        Ok(out) => out,
        Err(_) => git(common, &["worktree", "list", "--porcelain"])
            .await?
            .replace('\n', "\0"),
    };
    Ok(parse_porcelain(&out))
}

fn parse_porcelain(out: &str) -> Vec<Listed> {
    let mut all = Vec::new();
    let mut current: Option<Listed> = None;
    for field in out.split('\0') {
        if let Some(path) = field.strip_prefix("worktree ") {
            all.extend(current.take());
            current = Some(Listed {
                path: PathBuf::from(path),
                ..Listed::default()
            });
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        if field.is_empty() {
            all.extend(current.take());
        } else if let Some(head) = field.strip_prefix("HEAD ") {
            entry.head = Some(head.to_owned());
        } else if let Some(branch) = field.strip_prefix("branch ") {
            entry.branch = Some(
                branch
                    .strip_prefix("refs/heads/")
                    .unwrap_or(branch)
                    .to_owned(),
            );
        } else if field == "detached" {
            entry.detached = true;
        } else if field == "locked" || field.starts_with("locked ") {
            entry.locked = true;
        } else if field == "prunable" || field.starts_with("prunable ") {
            entry.prunable = true;
        }
    }
    all.extend(current);
    all
}

pub(super) async fn inspect(common: &Path, entry: &Listed) -> GitState {
    let path = entry.path.as_path();
    if entry.prunable || !path.is_dir() {
        return GitState {
            missing: true,
            ..GitState::default()
        };
    }
    let changes = match git(path, &["status", "--porcelain", "--untracked-files=normal"]).await {
        Ok(out) => out.lines().filter(|line| !line.is_empty()).count(),
        // Unknown counts as changed, so a failed status never clears removal.
        Err(_) => usize::MAX,
    };
    let (operation, idle) = match git(path, &["rev-parse", "--absolute-git-dir"]).await {
        Ok(dir) => {
            let dir = PathBuf::from(dir.trim());
            let operation = IN_PROGRESS
                .iter()
                .find(|(name, _)| dir.join(name).exists())
                .map(|(_, op)| *op);
            (operation, idle_for(&dir))
        }
        Err(_) => (Some("git check"), None),
    };
    let local_files = local_files(common, path).await;
    let default_ref = default_ref(common).await;
    let ahead = match &default_ref {
        Some(base) => count(path, &["rev-list", "--count", &format!("{base}..HEAD")]).await,
        None => None,
    };
    let has_remotes = git(common, &["remote"])
        .await
        .is_ok_and(|out| !out.trim().is_empty());
    let local_only = if has_remotes {
        count(path, &["rev-list", "--count", "HEAD", "--not", "--remotes"]).await
    } else {
        None
    };
    let detached_only = if entry.detached {
        count(
            path,
            &[
                "rev-list",
                "--count",
                "HEAD",
                "--not",
                "--branches",
                "--tags",
                "--remotes",
            ],
        )
        .await
        .unwrap_or(u64::MAX)
    } else {
        0
    };
    GitState {
        missing: false,
        changes,
        operation,
        default_ref,
        ahead,
        local_only,
        detached_only,
        local_files,
        idle,
    }
}

/// Time since the worktree was made or git last moved its HEAD. Not from the
/// index or the reflog file's own time: `git status` and `git gc` rewrite those.
fn idle_for(git_dir: &Path) -> Option<Duration> {
    let made = std::fs::metadata(git_dir.join("HEAD"))
        .ok()?
        .modified()
        .ok()?;
    let moved = std::fs::read_to_string(git_dir.join("logs/HEAD"))
        .ok()
        .and_then(|log| reflog_time(log.lines().last()?));
    let latest = moved.map_or(made, |moved| moved.max(made));
    Some(latest.elapsed().unwrap_or_default())
}

/// The time in a reflog line: `<old> <new> <name> <<email>> <seconds> <zone>\t<message>`.
fn reflog_time(line: &str) -> Option<std::time::SystemTime> {
    let (who, _) = line.split_once('\t').unwrap_or((line, ""));
    let seconds = who.rsplit(' ').nth(1)?.parse().ok()?;
    std::time::UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

/// Ignored entries that removing the worktree would lose for good.
async fn local_files(common: &Path, path: &Path) -> Vec<String> {
    let unknown = || vec!["(the ignored files could not be listed)".to_owned()];
    let args = [
        "status",
        "--porcelain",
        "-z",
        "--ignored",
        "--untracked-files=normal",
    ];
    let Ok(out) = git(path, &args).await else {
        return unknown();
    };
    let ignored: Vec<String> = out
        .split('\0')
        .filter_map(|line| line.strip_prefix("!! "))
        .map(str::to_owned)
        .collect();
    let main = common
        .file_name()
        .is_some_and(|name| name == ".git")
        .then(|| common.parent().map(Path::to_path_buf))
        .flatten();
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut budget = LOCAL_SCAN_LIMIT;
        ignored
            .into_iter()
            .filter(|entry| {
                let rel = Path::new(entry);
                !build_folder(rel, &path) && holds_local(&path, main.as_deref(), rel, &mut budget)
            })
            .collect()
    })
    .await
    .unwrap_or_else(|_| unknown())
}

/// An ignored folder with a build tool's usual name and no app archive in it.
/// Archives hold the debug symbols that crash reports need.
fn build_folder(rel: &Path, worktree: &Path) -> bool {
    let named = rel
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            matches!(
                name,
                "build" | "dist" | "out" | "target" | "coverage" | "test-results"
            )
        });
    named && !has_archive(&worktree.join(rel), 4)
}

fn has_archive(dir: &Path, depth: usize) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry.file_type().is_ok_and(|kind| kind.is_dir())
            && (entry
                .path()
                .extension()
                .is_some_and(|ext| ext == "xcarchive")
                || (depth > 1 && has_archive(&entry.path(), depth - 1)))
    })
}

/// Names that tools recreate wherever they appear.
fn regenerated(rel: &Path) -> bool {
    let name = rel
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    matches!(
        name,
        "node_modules"
            | ".next"
            | ".turbo"
            | ".build"
            | ".expo"
            | ".gradle"
            | "DerivedData"
            | "Pods"
            | "__pycache__"
            | ".venv"
            | ".DS_Store"
            | "next-env.d.ts"
    ) || name.ends_with(".tsbuildinfo")
        || name.ends_with(".log")
        || rel.ends_with(".wrangler/deploy")
        || rel.ends_with(".wrangler/tmp")
}

/// Whether `rel` is, or contains, a file only this worktree has.
fn holds_local(worktree: &Path, main: Option<&Path>, rel: &Path, budget: &mut usize) -> bool {
    if regenerated(rel) {
        return false;
    }
    if *budget == 0 {
        return true;
    }
    *budget -= 1;
    let here = worktree.join(rel);
    let Ok(meta) = std::fs::symlink_metadata(&here) else {
        return false;
    };
    if meta.is_dir() {
        if tagged_cache(&here) && !has_archive(&here, 4) {
            return false;
        }
        let Ok(entries) = std::fs::read_dir(&here) else {
            return true;
        };
        return entries
            .flatten()
            .any(|entry| holds_local(worktree, main, &rel.join(entry.file_name()), budget));
    }
    // Removing a symlink leaves what it points to.
    if meta.is_symlink() || meta.len() == 0 {
        return false;
    }
    !main.is_some_and(|main| {
        let there = main.join(rel);
        meta.len() <= LOCAL_COMPARE_LIMIT
            && std::fs::metadata(&there).is_ok_and(|other| other.len() == meta.len())
            && matches!((std::fs::read(&here), std::fs::read(&there)), (Ok(a), Ok(b)) if a == b)
    })
}

/// A cache folder tagged per https://bford.info/cachedir/, as Cargo and SwiftPM do.
fn tagged_cache(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join("CACHEDIR.TAG"))
        .is_ok_and(|tag| tag.starts_with("Signature: 8a477f597d28d172789f06886806bc55"))
}

/// `origin/HEAD`'s target, else `origin/main` or `origin/master`.
async fn default_ref(common: &Path) -> Option<String> {
    if let Ok(out) = git(common, &["rev-parse", "--abbrev-ref", "origin/HEAD"]).await {
        let name = out.trim();
        if !name.is_empty() && name != "origin/HEAD" {
            return Some(name.to_owned());
        }
    }
    for candidate in ["origin/main", "origin/master"] {
        let full = format!("refs/remotes/{candidate}");
        if git(common, &["rev-parse", "--verify", "--quiet", &full])
            .await
            .is_ok()
        {
            return Some(candidate.to_owned());
        }
    }
    None
}

/// Removes the folder and, when the default branch has every commit on it,
/// Zeron's own branch. Returns whether the branch was deleted.
pub(super) async fn remove(
    common: &Path,
    entry: &Listed,
    state: &GitState,
) -> Result<bool, String> {
    let path = entry.path.to_string_lossy();
    git(common, &["worktree", "remove", &path]).await?;
    let (Some(branch), Some(head), Some(base)) = (&entry.branch, &entry.head, &state.default_ref)
    else {
        return Ok(false);
    };
    if !branch.starts_with("zeron/")
        || git(common, &["merge-base", "--is-ancestor", head, base])
            .await
            .is_err()
    {
        return Ok(false);
    }
    // Deletes the ref only if it still points at `head`.
    let deleted = git(
        common,
        &["update-ref", "-d", &format!("refs/heads/{branch}"), head],
    )
    .await;
    Ok(deleted.is_ok())
}

/// `git worktree prune`, unless a missing folder may only be on a disk that
/// isn't connected, or holds commits nothing else has.
pub(super) async fn prune(common: &Path) -> Result<(usize, Vec<String>), String> {
    let before = list(common).await?;
    let mut skipped = Vec::new();
    let mut gone = 0;
    for entry in before.iter().skip(1) {
        if !(entry.prunable || !entry.path.exists()) {
            continue;
        }
        gone += 1;
        let shown = entry.path.display();
        if entry.locked {
            skipped.push(format!("{shown} is locked."));
        } else if on_missing_volume(&entry.path) {
            skipped.push(format!("{shown} may be on a disk that isn't connected."));
        } else if entry.detached
            && let Some(head) = &entry.head
            && count(
                common,
                &[
                    "rev-list",
                    "--count",
                    head,
                    "--not",
                    "--branches",
                    "--tags",
                    "--remotes",
                ],
            )
            .await
            .is_none_or(|n| n > 0)
        {
            skipped.push(format!(
                "{shown} had commits on a detached HEAD that no branch has."
            ));
        }
    }
    if gone == 0 || !skipped.is_empty() {
        return Ok((0, skipped));
    }
    git(common, &["worktree", "prune"]).await?;
    let after = list(common).await?;
    Ok((before.len().saturating_sub(after.len()), skipped))
}

fn on_missing_volume(path: &Path) -> bool {
    let Some(existing) = path.ancestors().find(|dir| dir.exists()) else {
        return true;
    };
    let mounts = [
        Path::new("/Volumes"),
        Path::new("/media"),
        Path::new("/mnt"),
        Path::new("/run/media"),
    ];
    mounts
        .iter()
        .any(|mount| existing == *mount || existing.parent() == Some(mount))
        && mounts.iter().any(|mount| path.starts_with(mount))
}

/// Pull requests by worktree folder and HEAD, with when they were looked up.
type PrCache = HashMap<(PathBuf, String), (Option<PullRequest>, Instant)>;

fn pr_cache() -> &'static Mutex<PrCache> {
    static CACHE: OnceLock<Mutex<PrCache>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The pull request for the worktree's branch, cached by HEAD for 10 minutes.
async fn pull_request(entry: &Listed) -> Option<PullRequest> {
    let key = (entry.path.clone(), entry.head.clone().unwrap_or_default());
    if let Some((found, at)) = pr_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        && at.elapsed()
            < if found.is_some() {
                PR_TTL
            } else {
                PR_ERROR_TTL
            }
    {
        return found.clone();
    }
    let found = crate::source_control::ChangeRequestResolver::new()
        .resolve_github(&entry.path)
        .await
        .ok()
        .and_then(|resolved| resolved.change_request)
        .map(|pr| PullRequest {
            number: pr.number,
            url: pr.url,
            state: pr.state,
        });
    pr_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(key, (found.clone(), Instant::now()));
    found
}

#[derive(Default)]
struct Sizes {
    known: HashMap<PathBuf, (u64, Instant)>,
    queue: VecDeque<PathBuf>,
    measuring: Option<PathBuf>,
}

fn sizes() -> &'static Mutex<Sizes> {
    static SIZES: OnceLock<Mutex<Sizes>> = OnceLock::new();
    SIZES.get_or_init(Default::default)
}

/// The last measured size, and whether a measurement is queued. Queues one
/// on a thread when the size is unknown or 30 minutes old.
fn size_of(path: &Path) -> (Option<u64>, bool) {
    let mut s = sizes().lock().unwrap_or_else(PoisonError::into_inner);
    let known = s.known.get(path).copied();
    let pending = s.measuring.as_deref() == Some(path) || s.queue.iter().any(|p| p == path);
    if pending || known.is_some_and(|(_, at)| at.elapsed() < SIZE_TTL) {
        return (known.map(|(bytes, _)| bytes), pending);
    }
    s.queue.push_back(path.to_path_buf());
    if s.measuring.is_none() {
        start_measuring(&mut s);
    }
    (known.map(|(bytes, _)| bytes), true)
}

fn start_measuring(s: &mut Sizes) {
    let Some(next) = s.queue.pop_front() else {
        return;
    };
    s.measuring = Some(next.clone());
    let spawned = std::thread::Builder::new()
        .name("worktree-size".into())
        .spawn(move || {
            let mut path = next;
            loop {
                let bytes = disk_bytes(&path);
                let mut s = sizes().lock().unwrap_or_else(PoisonError::into_inner);
                s.known.insert(path, (bytes, Instant::now()));
                match s.queue.pop_front() {
                    Some(next) => {
                        s.measuring = Some(next.clone());
                        path = next;
                    }
                    None => {
                        s.measuring = None;
                        return;
                    }
                }
            }
        });
    if spawned.is_err() {
        s.measuring = None;
    }
}

fn forget_size(path: &Path) {
    sizes()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .known
        .remove(path);
}

/// Bytes allocated under `path`, without following symlinks and counting
/// each hard-linked file once. APFS clones count in full.
pub(super) fn disk_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    let mut seen = HashSet::new();
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                stack.push(entry.path());
            }
            total = total.saturating_add(allocated(&meta, &mut seen));
        }
    }
    total
}

#[cfg(unix)]
fn allocated(meta: &std::fs::Metadata, seen: &mut HashSet<(u64, u64)>) -> u64 {
    use std::os::unix::fs::MetadataExt;
    if meta.nlink() > 1 && !meta.is_dir() && !seen.insert((meta.dev(), meta.ino())) {
        return 0;
    }
    meta.blocks().saturating_mul(512)
}

#[cfg(not(unix))]
fn allocated(meta: &std::fs::Metadata, _seen: &mut HashSet<(u64, u64)>) -> u64 {
    meta.len()
}

/// Free and total space of each distinct volume holding `paths`.
fn disks(paths: &[PathBuf]) -> Vec<Disk> {
    let mut out: Vec<(u64, Disk)> = Vec::new();
    for path in paths {
        let Some(existing) = path.ancestors().find(|dir| dir.exists()) else {
            continue;
        };
        let Some((device, available, total)) = volume(existing) else {
            continue;
        };
        if out.iter().all(|(seen, _)| *seen != device) {
            out.push((
                device,
                Disk {
                    path: existing.to_string_lossy().into_owned(),
                    available_bytes: available,
                    total_bytes: total,
                },
            ));
        }
    }
    out.into_iter().map(|(_, disk)| disk).collect()
}

#[cfg(unix)]
fn volume(path: &Path) -> Option<(u64, u64, u64)> {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::MetadataExt;
    let device = std::fs::metadata(path).ok()?.dev();
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `c` is a valid C string and `stat` is written by statvfs before it is read.
    let stat = unsafe {
        if libc::statvfs(c.as_ptr(), stat.as_mut_ptr()) != 0 {
            return None;
        }
        stat.assume_init()
    };
    let unit = stat.f_frsize as u64;
    Some((
        device,
        (stat.f_bavail as u64).saturating_mul(unit),
        (stat.f_blocks as u64).saturating_mul(unit),
    ))
}

#[cfg(not(unix))]
fn volume(_path: &Path) -> Option<(u64, u64, u64)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.email=t@example.com",
                "-c",
                "user.name=t",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// A clone of a bare `origin` with one pushed commit on main.
    fn repo() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        run(&root, &["init", "-q", "--bare", "origin.git"]);
        run(&root, &["clone", "-q", "origin.git", "repo"]);
        let repo = root.join("repo");
        std::fs::write(
            repo.join(".gitignore"),
            "target/\nbuild/\n.env\n.data/\n.wrangler/\n",
        )
        .unwrap();
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        run(&repo, &["add", "."]);
        run(&repo, &["commit", "-qm", "init"]);
        run(&repo, &["push", "-q", "origin", "HEAD:main"]);
        run(&repo, &["remote", "set-head", "origin", "main"]);
        (tmp, repo)
    }

    fn add(repo: &Path, name: &str) -> PathBuf {
        let path = repo.parent().unwrap().join("wt").join(name);
        run(
            repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                &format!("zeron/{name}"),
                &path.to_string_lossy(),
                "main",
            ],
        );
        path
    }

    async fn entry(repo: &Path, path: &Path) -> (PathBuf, Listed, GitState) {
        let common = common_dir(repo).await.unwrap();
        let listed = list(&common).await.unwrap();
        let entry = listed
            .into_iter()
            .find(|e| same_path(&e.path, path))
            .unwrap();
        let state = inspect(&common, &entry).await;
        (common, entry, state)
    }

    #[test]
    fn parses_porcelain_with_and_without_nul_separators() {
        let z = "worktree /r\0HEAD aaa\0branch refs/heads/main\0\0worktree /w\0HEAD bbb\0detached\0locked reason\0prunable gitdir file points to non-existent location\0\0";
        let parsed = parse_porcelain(z);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].branch.as_deref(), Some("main"));
        assert!(parsed[1].detached && parsed[1].locked && parsed[1].prunable);
        let lines = "worktree /r\nHEAD aaa\nbranch refs/heads/main\n\nworktree /w\nHEAD bbb\nbranch refs/heads/zeron/x\n".replace('\n', "\0");
        let parsed = parse_porcelain(&lines);
        assert_eq!(parsed[1].branch.as_deref(), Some("zeron/x"));
        assert_eq!(parsed[1].path, PathBuf::from("/w"));
    }

    #[tokio::test]
    async fn a_merged_clean_worktree_is_removed_with_its_branch() {
        let (_tmp, repo) = repo();
        let path = add(&repo, "done");
        std::fs::create_dir_all(path.join("target/debug")).unwrap();
        std::fs::write(path.join("target/debug/big"), vec![0u8; 4096]).unwrap();
        let (common, entry, state) = entry(&repo, &path).await;
        assert_eq!(state.ahead, Some(0));
        assert_eq!(state.default_ref.as_deref(), Some("origin/main"));
        assert!(
            state.blockers(&entry).is_empty(),
            "ignored build output doesn't block"
        );
        assert!(
            remove(&common, &entry, &state).await.unwrap(),
            "branch deleted"
        );
        assert!(!path.exists());
        assert!(!run(&repo, &["branch", "--list", "zeron/done"]).contains("zeron/done"));
    }

    #[tokio::test]
    async fn ignored_files_only_the_worktree_has_are_reported() {
        let (_tmp, repo) = repo();
        std::fs::write(repo.join(".env"), "A=1\n").unwrap();
        let path = add(&repo, "local-files");
        let write = |rel: &str, text: &str| {
            let file = path.join(rel);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        write(".env", "A=1\n");
        write("build/out.o", "o");
        write(".wrangler/deploy/config.json", "{}");
        let (_, _, state) = entry(&repo, &path).await;
        assert!(state.local_files.is_empty(), "{:?}", state.local_files);

        write(".env", "A=2\n");
        write("eval/.data/cases.json", "[1]");
        write(".wrangler/state/v3/db.sqlite", "rows");
        write("build/testflight/1/App.xcarchive/Info.plist", "plist");
        let (_, listed, state) = entry(&repo, &path).await;
        let mut found = state.local_files.clone();
        found.sort();
        assert_eq!(found.len(), 4, "{found:?}");
        assert_eq!(found[0], ".env");
        assert!(found[1].starts_with(".wrangler") && found[2].starts_with("build"));
        assert!(found[3].starts_with("eval"));
        assert!(
            state.blockers(&listed).is_empty(),
            "git itself would delete them"
        );
        let removable = |state: GitState| {
            let root = path.parent().unwrap();
            report(&repo, listed.clone(), state, None, root, &[], &[]).removable
        };
        let idle = Some(IDLE);
        assert!(!removable(GitState {
            idle,
            ..state.clone()
        }));
        assert!(removable(GitState {
            idle,
            local_files: vec![],
            ..state
        }));
    }

    #[test]
    fn idle_time_ignores_git_housekeeping() {
        let tmp = tempfile::tempdir().unwrap();
        let week = Duration::from_secs(7 * 24 * 60 * 60);
        let then = std::time::SystemTime::now() - week;
        let secs = then
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        std::fs::create_dir(tmp.path().join("logs")).unwrap();
        std::fs::write(tmp.path().join("HEAD"), "ref: refs/heads/x\n").unwrap();
        let head = std::fs::File::options()
            .write(true)
            .open(tmp.path().join("HEAD"))
            .unwrap();
        head.set_modified(then).unwrap();
        // Written just now, as `git gc` does, with an entry from last week.
        let line = |at: u64| format!("a b Ada L <a@example.com> {at} -0500\tcommit: did a thing\n");
        std::fs::write(tmp.path().join("logs/HEAD"), line(secs)).unwrap();
        std::fs::write(tmp.path().join("index"), "").unwrap();
        assert!(idle_for(tmp.path()).unwrap() >= week);
        let recent = secs + week.as_secs() - 60;
        std::fs::write(tmp.path().join("logs/HEAD"), line(secs) + &line(recent)).unwrap();
        assert!(idle_for(tmp.path()).unwrap() < IDLE);
    }

    #[tokio::test]
    async fn a_new_worktree_is_not_removable() {
        let (_tmp, repo) = repo();
        let path = add(&repo, "new");
        let (_, listed, state) = entry(&repo, &path).await;
        assert_eq!(state.ahead, Some(0), "no commits of its own yet");
        assert!(state.idle.unwrap() < IDLE);
        let root = path.parent().unwrap().to_path_buf();
        let report = report(&repo, listed, state, None, &root, &[], &[]);
        assert!(report.finished && !report.removable);
    }

    #[tokio::test]
    async fn uncommitted_and_untracked_work_blocks_removal() {
        let (_tmp, repo) = repo();
        let edited = add(&repo, "edited");
        std::fs::write(edited.join("a.txt"), "changed\n").unwrap();
        let untracked = add(&repo, "untracked");
        std::fs::write(untracked.join("new.txt"), "mine\n").unwrap();
        for path in [&edited, &untracked] {
            let (common, entry, state) = entry(&repo, path).await;
            assert_eq!(state.changes, 1);
            assert_eq!(state.blockers(&entry), ["1 uncommitted change."]);
            assert!(
                remove(&common, &entry, &state).await.is_err(),
                "git refuses without --force"
            );
            assert!(path.exists());
        }
    }

    #[tokio::test]
    async fn unpushed_commits_keep_their_branch() {
        let (_tmp, repo) = repo();
        let path = add(&repo, "local");
        std::fs::write(path.join("b.txt"), "b\n").unwrap();
        run(&path, &["add", "."]);
        run(&path, &["commit", "-qm", "local work"]);
        let head = run(&path, &["rev-parse", "HEAD"]);
        let (common, entry, state) = entry(&repo, &path).await;
        assert_eq!((state.ahead, state.local_only), (Some(1), Some(1)));
        assert!(
            state.blockers(&entry).is_empty(),
            "committed work is safe in its branch"
        );
        assert!(
            !remove(&common, &entry, &state).await.unwrap(),
            "branch kept"
        );
        assert_eq!(run(&repo, &["rev-parse", "zeron/local"]), head);
    }

    #[tokio::test]
    async fn detached_commits_and_operations_in_progress_block_removal() {
        let (_tmp, repo) = repo();
        let path = add(&repo, "detached");
        run(&path, &["checkout", "-q", "--detach"]);
        std::fs::write(path.join("c.txt"), "c\n").unwrap();
        run(&path, &["add", "."]);
        run(&path, &["commit", "-qm", "only here"]);
        let (_, entry, state) = entry(&repo, &path).await;
        assert_eq!(state.detached_only, 1);
        assert_eq!(state.blockers(&entry).len(), 1);

        let merging = add(&repo, "merging");
        let git_dir = PathBuf::from(run(&merging, &["rev-parse", "--absolute-git-dir"]));
        std::fs::create_dir_all(git_dir.join("rebase-merge")).unwrap();
        let (_, entry, state) = super::tests::entry(&repo, &merging).await;
        assert_eq!(state.operation, Some("rebase"));
        assert_eq!(state.blockers(&entry), ["A rebase is in progress."]);
    }

    #[tokio::test]
    async fn locked_worktrees_are_kept() {
        let (_tmp, repo) = repo();
        let path = add(&repo, "locked");
        run(&repo, &["worktree", "lock", &path.to_string_lossy()]);
        let (common, entry, state) = entry(&repo, &path).await;
        assert!(entry.locked);
        assert_eq!(state.blockers(&entry), ["Locked with git worktree lock."]);
        assert!(remove(&common, &entry, &state).await.is_err());
        assert!(path.exists());
    }

    #[tokio::test]
    async fn prune_drops_missing_folders_but_not_unique_detached_commits() {
        let (_tmp, repo) = repo();
        let gone = add(&repo, "gone");
        std::fs::remove_dir_all(&gone).unwrap();
        let common = common_dir(&repo).await.unwrap();
        let (entry, state) = {
            let listed = list(&common).await.unwrap();
            let entry = listed.into_iter().find(|e| e.path == gone).unwrap();
            let state = inspect(&common, &entry).await;
            (entry, state)
        };
        assert!(state.missing);
        assert_eq!(state.blockers(&entry).len(), 1);
        assert_eq!(prune(&common).await.unwrap(), (1, vec![]));
        assert_eq!(list(&common).await.unwrap().len(), 1);
        assert!(
            run(&repo, &["branch", "--list", "zeron/gone"]).contains("zeron/gone"),
            "prune keeps branches"
        );

        let detached = add(&repo, "lost");
        run(&detached, &["checkout", "-q", "--detach"]);
        std::fs::write(detached.join("d.txt"), "d\n").unwrap();
        run(&detached, &["add", "."]);
        run(&detached, &["commit", "-qm", "only here"]);
        std::fs::remove_dir_all(&detached).unwrap();
        let (pruned, skipped) = prune(&common).await.unwrap();
        assert_eq!(pruned, 0);
        assert_eq!(skipped.len(), 1);
        assert_eq!(
            list(&common).await.unwrap().len(),
            2,
            "the entry, and its HEAD, are kept"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn folders_on_unmounted_volumes_are_recognised() {
        assert!(on_missing_volume(Path::new(
            "/Volumes/zeron-test-not-mounted/wt/x"
        )));
        assert!(!on_missing_volume(Path::new(
            "/definitely-missing-zeron-test/wt/x"
        )));
    }

    #[test]
    fn sizes_count_hard_links_once() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a"), vec![1u8; 64 * 1024]).unwrap();
        let one = disk_bytes(tmp.path());
        std::fs::hard_link(tmp.path().join("a"), tmp.path().join("b")).unwrap();
        assert_eq!(disk_bytes(tmp.path()), one);
        assert!(one >= 64 * 1024);
    }
}
