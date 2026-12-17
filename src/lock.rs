//! `regatta.lock`: exact commits per repo, to share and restore a known-good workspace state.

use crate::config::Workspace;
use crate::exec::{self, OpResult};
use crate::git::{self, git};
use crate::select::Selected;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const LOCK_FILE: &str = "regatta.lock";

#[derive(Serialize, Deserialize, Default, Debug, PartialEq)]
pub struct LockFile {
    #[serde(default)]
    pub repos: BTreeMap<String, Locked>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Locked {
    pub commit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

pub fn read(ws: &Workspace) -> Result<LockFile> {
    let path = ws.root.join(LOCK_FILE);
    let text = std::fs::read_to_string(&path).with_context(|| format!("cannot read {}; run `regatta lock`", path.display()))?;
    Ok(toml::from_str(&text)?)
}

/// Records HEAD of every selected repo, keeping entries for repos not selected.
pub fn write(ws: &Workspace, selected: &[Selected], jobs: usize) -> Result<Vec<OpResult>> {
    let mut lock = read(ws).unwrap_or_default();
    let heads = exec::par_map(jobs, selected, |s| -> Result<Locked> {
        Ok(Locked { commit: git(&s.dir, &["rev-parse", "HEAD"])?, branch: git::current_branch(&s.dir) })
    });
    let mut results = Vec::new();
    for (s, head) in selected.iter().zip(heads) {
        let result = head.map(|locked| {
            let message = format!("locked {}", &locked.commit[..12.min(locked.commit.len())]);
            lock.repos.insert(s.name.clone(), locked);
            message
        });
        results.push(OpResult::new(&s.name, result));
    }
    let text = format!("# Written by `regatta lock`; restore with `regatta lock restore`.\n{}", toml::to_string(&lock)?);
    std::fs::write(ws.root.join(LOCK_FILE), text)?;
    Ok(results)
}

/// Checks out each repo's locked commit (its locked branch when that still points there), cloning if needed.
pub fn restore(ws: &Workspace, selected: &[Selected], jobs: usize) -> Result<Vec<OpResult>> {
    let lock = read(ws)?;
    Ok(exec::op_each_outer_first(jobs, selected, |s| {
        let Some(locked) = lock.repos.get(&s.name) else { return Ok("not in lock file; left alone".into()) };
        if !s.dir.join(".git").exists() {
            let Some(url) = &s.repo.url else { bail!("not cloned and no url configured") };
            ws.check_outer_repo_is_cloned(&s.dir)?;
            git(&ws.root, &["clone", "--quiet", "--", url, &s.dir.to_string_lossy()])?;
        } else if !git::is_clean(&s.dir) {
            bail!("uncommitted changes; not restoring");
        }
        if !git::ref_exists(&s.dir, &locked.commit) {
            git(&s.dir, &["fetch", "--quiet", "--all"])?;
        }
        let short = &locked.commit[..12.min(locked.commit.len())];
        match &locked.branch {
            Some(branch) if git(&s.dir, &["rev-parse", branch]).ok().as_deref() == Some(locked.commit.as_str()) => {
                git(&s.dir, &["switch", "--quiet", branch])?;
                Ok(format!("on {branch} at {short}"))
            }
            _ => {
                git(&s.dir, &["switch", "--quiet", "--detach", &locked.commit])?;
                Ok(format!("detached at {short}"))
            }
        }
    }))
}

#[derive(Serialize, Debug)]
pub struct Drift {
    pub repo: String,
    pub locked: Option<String>,
    pub current: Option<String>,
    /// Commits on HEAD that the locked commit lacks.
    pub ahead: u32,
    /// Commits in the locked commit that HEAD lacks.
    pub behind: u32,
    pub state: String,
}

/// Compares HEAD of each repo with the lock file.
pub fn diff(ws: &Workspace, selected: &[Selected], jobs: usize) -> Result<Vec<Drift>> {
    let lock = read(ws)?;
    Ok(exec::par_map(jobs, selected, |s| {
        let locked = lock.repos.get(&s.name).map(|l| l.commit.clone());
        let current = git(&s.dir, &["rev-parse", "HEAD"]).ok();
        let mut drift = Drift { repo: s.name.clone(), locked: locked.clone(), current: current.clone(), ahead: 0, behind: 0, state: String::new() };
        drift.state = match (&locked, &current) {
            (None, _) => "not locked".into(),
            (_, None) => "not cloned".into(),
            (Some(l), Some(c)) if l == c => "matches".into(),
            (Some(l), Some(_)) => match git(&s.dir, &["rev-list", "--left-right", "--count", &format!("{l}...HEAD")]) {
                Ok(counts) => {
                    let mut it = counts.split_whitespace().map(|n| n.parse().unwrap_or(0));
                    drift.behind = it.next().unwrap_or(0);
                    drift.ahead = it.next().unwrap_or(0);
                    format!("drifted: {} ahead, {} behind", drift.ahead, drift.behind)
                }
                Err(_) => "drifted: locked commit not present".into(),
            },
        };
        drift
    }))
}
