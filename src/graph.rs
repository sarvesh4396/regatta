//! Repo dependency graph from `depends_on`: run order and change impact.

use crate::config::{Repo, Workspace};
use crate::{exec, git};
use anyhow::{bail, Result};
use std::collections::{BTreeMap, BTreeSet};

/// Groups `names` into levels where each repo depends only on repos in earlier levels.
/// Dependencies outside `names` are ignored.
pub fn topo_levels(repos: &BTreeMap<String, Repo>, names: &[String]) -> Result<Vec<Vec<String>>> {
    let mut remaining: BTreeSet<&str> = names.iter().map(String::as_str).collect();
    let mut levels = Vec::new();
    while !remaining.is_empty() {
        let level: Vec<String> = remaining
            .iter()
            .filter(|name| {
                repos.get(**name).is_none_or(|r| r.depends_on.iter().all(|d| !remaining.contains(d.as_str())))
            })
            .map(|name| name.to_string())
            .collect();
        if level.is_empty() {
            let cycle: Vec<&str> = remaining.into_iter().collect();
            bail!("dependency cycle among: {}", cycle.join(", "));
        }
        for name in &level {
            remaining.remove(name.as_str());
        }
        levels.push(level);
    }
    Ok(levels)
}

/// `seeds` plus every repo that depends on one of them, directly or not.
pub fn with_dependents(repos: &BTreeMap<String, Repo>, seeds: BTreeSet<String>) -> BTreeSet<String> {
    let mut set = seeds;
    loop {
        let before = set.len();
        for (name, repo) in repos {
            if repo.depends_on.iter().any(|d| set.contains(d)) {
                set.insert(name.clone());
            }
        }
        if set.len() == before {
            return set;
        }
    }
}

/// Repos whose working tree differs from their merge base with `base`, plus their dependents.
/// A repo where `base` can't be resolved counts as changed.
pub fn affected_since(ws: &Workspace, base: &str, jobs: usize) -> BTreeSet<String> {
    let all: Vec<(String, std::path::PathBuf)> =
        ws.config.repos.iter().map(|(n, r)| (n.clone(), ws.repo_dir(r))).filter(|(_, d)| d.exists()).collect();
    let changed = exec::par_map(jobs, &all, |(_, dir)| match git::git(dir, &["merge-base", base, "HEAD"]) {
        Ok(merge_base) => !git::git_ok(dir, &["diff", "--quiet", &merge_base]),
        Err(_) => true,
    });
    let seeds = all.iter().zip(changed).filter(|(_, c)| *c).map(|((n, _), _)| n.clone()).collect();
    with_dependents(&ws.config.repos, seeds)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(edges: &[(&str, &[&str])]) -> BTreeMap<String, Repo> {
        edges
            .iter()
            .map(|(n, deps)| {
                let repo = Repo { path: n.to_string(), depends_on: deps.iter().map(|d| d.to_string()).collect(), ..Default::default() };
                (n.to_string(), repo)
            })
            .collect()
    }

    #[test]
    fn levels_follow_dependencies() {
        let repos = graph(&[("lib", &[]), ("api", &["lib"]), ("web", &["api", "lib"]), ("docs", &[])]);
        let names: Vec<String> = repos.keys().cloned().collect();
        let levels = topo_levels(&repos, &names).unwrap();
        assert_eq!(levels, vec![vec!["docs", "lib"], vec!["api"], vec!["web"]]);
        // A dependency outside the selection doesn't block.
        assert_eq!(topo_levels(&repos, &["web".into()]).unwrap(), vec![vec!["web"]]);
    }

    #[test]
    fn cycles_are_reported() {
        let repos = graph(&[("a", &["b"]), ("b", &["a"])]);
        let err = topo_levels(&repos, &["a".into(), "b".into()]).unwrap_err();
        assert!(err.to_string().contains("cycle"));
    }

    #[test]
    fn dependents_are_transitive() {
        let repos = graph(&[("lib", &[]), ("api", &["lib"]), ("web", &["api"]), ("docs", &[])]);
        let set = with_dependents(&repos, ["lib".to_string()].into());
        assert_eq!(set.into_iter().collect::<Vec<_>>(), vec!["api", "lib", "web"]);
    }
}
