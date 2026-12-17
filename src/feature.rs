//! Feature worktrees: one `git worktree` per repo on the same branch, gathered in `.features/<name>/`
//! with its own `regatta.toml`, so an agent (or a second human) gets a self-contained workspace.

use crate::config::{Workspace, CONFIG_FILE};
use crate::exec::{self, OpResult};
use crate::git::{self, git};
use crate::select::Selected;
use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

fn features_dir(ws: &Workspace) -> PathBuf {
    ws.root.join(".features")
}

/// Where a repo's worktree for feature `name` lives.
fn worktree_dir(ws: &Workspace, name: &str, s: &Selected) -> PathBuf {
    let rel = if Path::new(&s.repo.path).is_absolute() { s.name.clone() } else { s.repo.path.clone() };
    features_dir(ws).join(name).join(rel)
}

/// Adds a worktree on branch `name` (created from `from`, default HEAD, unless it exists) for every repo,
/// and writes a `regatta.toml` for the feature folder.
pub fn create(ws: &Workspace, selected: &[Selected], name: &str, from: Option<&str>, jobs: usize) -> Result<Vec<OpResult>> {
    let root = features_dir(ws).join(name);
    if root.exists() {
        bail!("feature `{name}` already exists at {}", root.display());
    }
    std::fs::create_dir_all(&root)?;
    let results = exec::op_each(jobs, selected, |s| {
        let dir = worktree_dir(ws, name, s);
        let dest = dir.to_string_lossy();
        if git::ref_exists(&s.dir, &format!("refs/heads/{name}")) {
            git(&s.dir, &["worktree", "add", "--quiet", &dest, name])?;
        } else {
            let mut args = vec!["worktree", "add", "--quiet", "-b", name, &dest];
            args.extend(from);
            git(&s.dir, &args)?;
        }
        Ok(dir.display().to_string())
    });
    let mut config = ws.config.clone();
    config.mirrors.clear();
    config.repos.retain(|n, _| results.iter().any(|r| r.ok && &r.repo == n));
    let members: Vec<String> = config.repos.keys().cloned().collect();
    for (repo_name, repo) in config.repos.iter_mut() {
        repo.depends_on.retain(|d| members.contains(d));
        if Path::new(&repo.path).is_absolute() {
            repo.path = repo_name.clone();
        }
    }
    let header = format!("# Feature workspace `{name}`, created by `regatta feature new`. Remove with `regatta feature rm {name}`.\n");
    std::fs::write(root.join(CONFIG_FILE), header + &toml::to_string(&config)?)?;
    Ok(results)
}

pub fn list(ws: &Workspace) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(features_dir(ws)) else { return vec![] };
    let mut names: Vec<String> = entries.flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().to_string()).collect();
    names.sort();
    names
}

/// Removes the feature's worktrees (the branches stay) and its folder.
pub fn remove(ws: &Workspace, selected: &[Selected], name: &str, force: bool, jobs: usize) -> Result<Vec<OpResult>> {
    let root = features_dir(ws).join(name);
    if !root.exists() {
        bail!("no feature `{name}`");
    }
    let results = exec::op_each(jobs, selected, |s| {
        let dir = worktree_dir(ws, name, s);
        if !dir.exists() {
            return Ok("no worktree".into());
        }
        let dest = dir.to_string_lossy();
        let mut args = vec!["worktree", "remove", &*dest];
        if force {
            args.push("--force");
        }
        git(&s.dir, &args)?;
        Ok("worktree removed; branch kept".into())
    });
    if results.iter().all(|r| r.ok) {
        std::fs::remove_dir_all(&root)?;
    }
    Ok(results)
}
