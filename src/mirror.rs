//! Mirroring: keep a folder in step with a GitHub org or GitLab group, and push repos to backup or mirror URLs.

use crate::config::{Mirror, Repo, Workspace};
use crate::exec::{self, OpResult};
use crate::forge::{self, Forge};
use crate::git::{self, git, run_remote_change};
use crate::select::Selected;
use anyhow::{bail, Context, Result};
use regex::Regex;
use std::path::Path;

/// Runs every `[[mirror]]` (GitHub orgs and GitLab groups): clones new repos, fetches existing ones, handles repos gone upstream,
/// and with `push` refreshes the backup copies at `push_to`.
pub fn run(ws: &Workspace, push: bool, dry_run: bool, jobs: usize) -> Result<Vec<OpResult>> {
    let mut results = Vec::new();
    for mirror in &ws.config.mirrors {
        results.extend(run_one(ws, mirror, push, dry_run, jobs)?);
    }
    Ok(results)
}

/// Fetches `origin` of each repo that lists `mirrors`, then makes every mirror match its branches and tags.
pub fn push_repos(selected: &[Selected], dry_run: bool, jobs: usize) -> Vec<OpResult> {
    let mirrored: Vec<Selected> = selected.iter().filter(|s| !s.repo.mirrors.is_empty()).cloned().collect();
    exec::op_each(jobs, &mirrored, |s| {
        if !dry_run {
            git(&s.dir, &["fetch", "--quiet", "--prune", "origin"])?;
        }
        let pushed = push_to_mirrors(s, &origin_refspecs(&s.dir)?, dry_run)?;
        Ok(if dry_run { format!("[dry-run] {pushed}") } else { pushed })
    })
}

/// Pushes `refspecs` to every mirror of `s`. All of them are tried; the error covers each one that failed.
pub fn push_to_mirrors(s: &Selected, refspecs: &[String], dry_run: bool) -> Result<String> {
    let failures: Vec<String> =
        s.repo.mirrors.iter().filter_map(|url| push_refs(&s.dir, url, refspecs, dry_run).err()).map(|e| format!("{e:#}")).collect();
    if !failures.is_empty() {
        bail!("{}", failures.join("\n"));
    }
    Ok(format!("{} to {}", if dry_run { "push" } else { "pushed" }, s.repo.mirrors.join(", ")))
}

fn push_refs(dir: &Path, url: &str, refspecs: &[String], dry_run: bool) -> Result<String> {
    let mut args = vec!["push", "--quiet", url];
    args.extend(refspecs.iter().map(String::as_str));
    run_remote_change(dry_run, "git", dir, &args)
}

/// Refspecs that overwrite a target's branches and tags with those of `origin`.
fn origin_refspecs(dir: &Path) -> Result<Vec<String>> {
    // Each remote-tracking branch becomes a branch; a wildcard would also push the origin/HEAD symref.
    // ponytail: branches deleted upstream stay in the backup; prune via ls-remote if that matters.
    let branches = git(dir, &["for-each-ref", "--format=%(refname:lstrip=3)", "refs/remotes/origin"])?;
    let mut refspecs: Vec<String> =
        branches.lines().filter(|b| *b != "HEAD").map(|b| format!("+refs/remotes/origin/{b}:refs/heads/{b}")).collect();
    refspecs.push("+refs/tags/*:refs/tags/*".into());
    Ok(refspecs)
}

fn run_one(ws: &Workspace, mirror: &Mirror, push: bool, dry_run: bool, jobs: usize) -> Result<Vec<OpResult>> {
    let Some((forge_name, org)) = mirror.source.split_once(':') else {
        bail!("mirror source `{}` must look like github:<org> or gitlab:<group>", mirror.source);
    };
    let forge = Forge::parse(forge_name)?;
    let https = match mirror.protocol.as_deref() {
        None | Some("ssh") => false,
        Some("https") => true,
        Some(other) => bail!("mirror protocol `{other}` is not supported; use ssh or https"),
    };
    let includes = compile(&mirror.include)?;
    let excludes = compile(&mirror.exclude)?;
    let upstream: Vec<forge::OrgRepo> = forge::org_repos(forge, org, mirror.host.as_deref(), &ws.root)?
        .into_iter()
        .filter(|r| (includes.is_empty() || includes.iter().any(|re| re.is_match(&r.name))) && !excludes.iter().any(|re| re.is_match(&r.name)))
        .collect();
    // A login without access lists nothing, just like an emptied org. Going on would archive or delete every local copy.
    if upstream.is_empty() {
        bail!("{} lists no repos, so its folder was left alone; check the login (`{} auth status`) and include/exclude", mirror.source, forge.cli());
    }
    let base = mirror.path.clone().unwrap_or_else(|| org.replace('/', "-"));
    let base_dir = ws.root.join(&base);
    if !dry_run {
        std::fs::create_dir_all(&base_dir)?;
    }
    let folder = |name: &str| if mirror.bare { format!("{name}.git") } else { name.to_string() };

    let width = upstream.iter().map(|r| r.name.chars().count()).max().unwrap_or(0);
    let mut results = exec::par_map(jobs, &upstream, |r| {
        let dir = base_dir.join(folder(&r.name));
        OpResult::new(&r.name, sync_repo(r, &dir, mirror, https, push, dry_run)).print_live(width)
    });

    // Working checkouts join the workspace so every other command sees them.
    if !mirror.bare && !dry_run {
        let new_repos: Vec<(String, Repo)> = upstream
            .iter()
            .filter(|r| !ws.config.repos.contains_key(&r.name))
            .map(|r| {
                let repo = Repo { path: format!("{base}/{}", r.name), url: Some(r.url(https).to_string()), tags: vec![format!("mirror:{org}")], ..Default::default() };
                (r.name.clone(), repo)
            })
            .collect();
        Workspace::add_entries(&ws.root, &new_repos, &[])?;
    }

    let on_deleted = mirror.on_deleted.as_deref().unwrap_or("archive");
    let mut gone_names = Vec::new();
    let entries = match std::fs::read_dir(&base_dir) {
        Err(_) if dry_run => Vec::new(), // the folder isn't created yet
        entries => entries?.flatten().collect(),
    };
    for entry in entries {
        let file_name = entry.file_name().to_string_lossy().to_string();
        let name = file_name.strip_suffix(".git").filter(|_| mirror.bare).unwrap_or(&file_name).to_string();
        if !entry.path().is_dir() || upstream.iter().any(|r| r.name == name) {
            continue;
        }
        let result = match on_deleted {
            "keep" => Ok("gone upstream; kept".to_string()),
            action if dry_run => Ok(format!("[dry-run] gone upstream; {}", if action == "delete" { "delete" } else { "archive" })),
            "delete" => std::fs::remove_dir_all(entry.path()).map(|_| "gone upstream; deleted".to_string()).map_err(Into::into),
            _ => archive(ws, &base, &file_name),
        };
        if on_deleted != "keep" && !dry_run {
            gone_names.push(name.clone());
        }
        results.push(OpResult::new(&name, result));
    }
    let gone_in_config: Vec<String> = gone_names
        .into_iter()
        .filter(|n| ws.config.repos.get(n).is_some_and(|r| r.path == format!("{base}/{n}")))
        .collect();
    if !gone_in_config.is_empty() {
        ws.remove_repos(&gone_in_config)?;
    }
    Ok(results)
}

fn sync_repo(r: &forge::OrgRepo, dir: &Path, mirror: &Mirror, https: bool, push: bool, dry_run: bool) -> Result<String> {
    let parent = dir.parent().context("mirror folder has no parent")?;
    let push_target = mirror.push_to.as_ref().filter(|_| push).map(|to| format!("{}/{}.git", to.trim_end_matches('/'), r.name));
    if dry_run {
        let action = if dir.exists() { "update" } else { "clone" };
        let then = push_target.map(|target| format!("; push to {target}")).unwrap_or_default();
        return Ok(format!("[dry-run] {action}{then}"));
    }
    let mut notes = Vec::new();
    if dir.exists() {
        if mirror.bare {
            git(dir, &["remote", "update", "--prune"])?;
        } else {
            git(dir, &["fetch", "--quiet", "--all", "--prune"])?;
        }
        notes.push("updated".to_string());
    } else {
        let mut args = vec!["clone", "--quiet"];
        if mirror.bare {
            args.push("--mirror");
        }
        let dest = dir.to_string_lossy();
        args.extend(["--", r.url(https), &dest]);
        git(parent, &args)?;
        notes.push("cloned".to_string());
    }
    if let (false, Some((ssh, https_url))) = (mirror.bare, &r.upstream) {
        if !git::git_ok(dir, &["remote", "get-url", "upstream"]) {
            git(dir, &["remote", "add", "upstream", if https { https_url } else { ssh }])?;
            notes.push("upstream remote set".to_string());
        }
    }
    if let Some(target) = push_target {
        if mirror.bare {
            // Branches and tags only: forges refuse pushes to their hidden refs (refs/pull/*, refs/merge-requests/*).
            git(dir, &["push", "--quiet", "--prune", &target, "+refs/heads/*:refs/heads/*", "+refs/tags/*:refs/tags/*"])?;
        } else {
            push_refs(dir, &target, &origin_refspecs(dir)?, false)?;
        }
        notes.push(format!("pushed to {target}"));
    }
    Ok(notes.join("; "))
}

/// Moves `base/folder` to `.archive/base/folder`, adding a timestamp if that already exists.
fn archive(ws: &Workspace, base: &str, folder: &str) -> Result<String> {
    let archive_dir = ws.root.join(".archive").join(base);
    std::fs::create_dir_all(&archive_dir)?;
    let mut dest = archive_dir.join(folder);
    if dest.exists() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
        dest = archive_dir.join(format!("{folder}-{stamp}"));
    }
    std::fs::rename(ws.root.join(base).join(folder), &dest)?;
    Ok(format!("gone upstream; archived to {}", dest.strip_prefix(&ws.root).unwrap_or(&dest).display()))
}

fn compile(patterns: &[String]) -> Result<Vec<Regex>> {
    patterns.iter().map(|p| Regex::new(p).with_context(|| format!("invalid regex `{p}`"))).collect()
}
