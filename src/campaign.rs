//! Campaigns: a named, saved set of repos and a branch for one fleet-wide change.

use crate::config::Workspace;
use crate::exec::{self, OpResult};
use crate::git;
use crate::select::Selected;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Campaign {
    pub branch: String,
    pub repos: Vec<String>,
}

fn file(ws: &Workspace, name: &str) -> PathBuf {
    ws.state_dir().join("campaigns").join(format!("{name}.toml"))
}

pub fn load(ws: &Workspace, name: &str) -> Result<Campaign> {
    let path = file(ws, name);
    let text = std::fs::read_to_string(&path).with_context(|| format!("no campaign `{name}` ({})", path.display()))?;
    Ok(toml::from_str(&text)?)
}

/// Saves a campaign of the selected repos (narrowed to those whose tracked files match `grep`)
/// and starts its branch in each from the main branch.
pub fn create(ws: &Workspace, selected: &[Selected], name: &str, grep: Option<&str>, branch: Option<&str>, jobs: usize) -> Result<Vec<OpResult>> {
    let path = file(ws, name);
    if path.exists() {
        bail!("campaign `{name}` already exists ({})", path.display());
    }
    let matches = exec::par_map(jobs, selected, |s| grep.is_none_or(|p| git::git_ok(&s.dir, &["grep", "--quiet", "-E", p])));
    let members: Vec<Selected> = selected.iter().zip(matches).filter(|(_, m)| *m).map(|(s, _)| s.clone()).collect();
    if members.is_empty() {
        bail!("no selected repo matches; campaign not created");
    }
    let branch = branch.unwrap_or(name).to_string();
    let campaign = Campaign { branch: branch.clone(), repos: members.iter().map(|s| s.name.clone()).collect() };
    std::fs::create_dir_all(path.parent().expect("campaign folder"))?;
    std::fs::write(&path, toml::to_string(&campaign)?)?;
    Ok(exec::op_each(jobs, &members, |s| crate::branch::hack_one(ws, s, &branch)))
}

pub fn list(ws: &Workspace) -> Result<Vec<(String, Campaign)>> {
    let Ok(entries) = std::fs::read_dir(ws.state_dir().join("campaigns")) else { return Ok(vec![]) };
    let mut campaigns = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name().to_string_lossy().to_string();
        if let Some(name) = file_name.strip_suffix(".toml") {
            campaigns.push((name.to_string(), load(ws, name)?));
        }
    }
    campaigns.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(campaigns)
}
