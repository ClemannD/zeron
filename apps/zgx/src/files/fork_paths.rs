//! Fork: local paths named anywhere in a chat.
//!
//! A reply names files in inline code (`` `src/lib.rs:12` ``), in plain
//! words, or as a link to `~/notes.md` or a `Makefile`. The chat links each
//! one that names a file on this Mac (screens/chat/fork_path_links.luau asks
//! `fork.path_kind` here), and a file outside the chat's folder opens
//! read-only in the viewer, as the engine reads it (`OutsideWorkspace`).
//!
//! Reveal in Finder and Open in default app (`Files::show`) take these
//! absolute paths too. Upstream's `inside` keeps refusing anything outside
//! the root; `host_path` answers first for an absolute one. Kept in its own
//! file to hold the upstream diff in files.rs to three lines.

use std::path::{Path, PathBuf};

use zgx_script::{ScriptHost, Value};

/// The most bytes a path probed may have (the engine's own limit is 4096).
const MAX_PATH: usize = 4096;

pub(super) fn install(host: &ScriptHost) {
    host.function("fork.path_kind", |arg| probe(&super::text(Some(&arg)), home().as_deref()));
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|home| !home.is_empty()).map(PathBuf::from)
}

/// `path` as a plain absolute path on this Mac (`~/` expanded against
/// `home`): one leading `/`, no `//`, no `.` or `..` parts, no `\`, `?` or
/// control characters, no trailing `/`. None for anything else.
fn expand(path: &str, home: Option<&Path>) -> Option<PathBuf> {
    let full = if let Some(rest) = path.strip_prefix("~/") {
        home?.join(rest)
    } else {
        PathBuf::from(path)
    };
    let s = full.to_str()?;
    let clean = s.len() <= MAX_PATH
        && s.len() > 1
        && s.starts_with('/')
        && !s.starts_with("//")
        && !s.ends_with('/')
        && !s.contains(['\\', '?'])
        && !s.chars().any(char::is_control)
        && !s.split('/').skip(1).any(|part| matches!(part, "" | "." | ".."));
    clean.then_some(full)
}

/// What's at `raw` on this Mac: `{ kind = "file" | "dir", path }`, `path`
/// the absolute path probed (`~/` expanded). Nil when nothing's there or
/// it isn't a plain absolute path.
fn probe(raw: &str, home: Option<&Path>) -> Value {
    let Some(path) = expand(raw, home) else {
        return Value::Nil;
    };
    let kind = match std::fs::metadata(&path) {
        Ok(meta) if meta.is_file() => "file",
        Ok(meta) if meta.is_dir() => "dir",
        _ => return Value::Nil,
    };
    Value::record([
        ("kind", Value::from(kind)),
        ("path", Value::from(path.to_string_lossy().as_ref())),
    ])
}

/// For Reveal and Open: an absolute (or `~/`) path, the file it names on
/// this Mac; None for a relative one, which stays the root's (`inside`).
pub(super) fn host_path(path: &str) -> Option<Result<PathBuf, String>> {
    if !path.starts_with('/') && !path.starts_with("~/") {
        return None;
    }
    let Some(full) = expand(path, home().as_deref()) else {
        return Some(Err("That path can't be used".into()));
    };
    Some(full.canonicalize().map_err(|_| "That file isn't there any more".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(v: &Value) -> Option<String> {
        match v.field("kind") {
            Some(Value::Str(s)) => Some(s.to_string()),
            Some(Value::Text(s)) => Some(s.to_string()),
            _ => None,
        }
    }

    #[test]
    fn files_and_folders_are_told_apart_and_missing_paths_are_nil() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes.md");
        std::fs::write(&file, "x").unwrap();
        let root = dir.path().to_str().unwrap();
        assert_eq!(kind(&probe(file.to_str().unwrap(), None)).as_deref(), Some("file"));
        assert_eq!(kind(&probe(root, None)).as_deref(), Some("dir"));
        assert!(matches!(probe(&format!("{root}/missing.md"), None), Value::Nil));
    }

    #[test]
    fn home_paths_expand_and_unclean_paths_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.md"), "x").unwrap();
        assert_eq!(kind(&probe("~/a.md", Some(dir.path()))).as_deref(), Some("file"));
        assert!(matches!(probe("~/a.md", None), Value::Nil));
        let root = dir.path().to_str().unwrap();
        for bad in ["a.md", "/", "//etc/hosts", &format!("{root}/./a.md"), &format!("{root}/../x"), &format!("{root}//a.md"), &format!("{root}/")] {
            assert!(expand(bad, None).is_none(), "{bad}");
        }
    }

    #[test]
    fn only_absolute_paths_are_taken_from_the_root() {
        assert!(host_path("src/lib.rs").is_none());
        assert!(host_path("/definitely/not/here.md").unwrap().is_err());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.md");
        std::fs::write(&file, "x").unwrap();
        assert_eq!(host_path(file.to_str().unwrap()).unwrap().unwrap(), file.canonicalize().unwrap());
    }
}
