//! One branch across many repos: create, switch, commit and push together.

use crate::config::{HookKind, Workspace};
use crate::exec::{self, OpResult};
use crate::forge::{Change, Forge};
use crate::git::{self, git};
use crate::mirror;
use crate::select::Selected;
use anyhow::{bail, Context, Result};

/// Creates `name` in each repo from `from` (default: current HEAD) and switches to it.
pub fn create(selected: &[Selected], name: &str, from: Option<&str>, jobs: usize) -> Vec<OpResult> {
    exec::op_each(jobs, selected, |s| {
        let mut args = vec!["switch", "--quiet", "-c", name];
        args.extend(from);
        git(&s.dir, &args)?;
        Ok(format!("created {name}"))
    })
}

pub fn switch(selected: &[Selected], name: &str, jobs: usize) -> Vec<OpResult> {
    exec::op_each(jobs, selected, |s| {
        git(&s.dir, &["switch", "--quiet", name])?;
        Ok(format!("on {name}"))
    })
}

/// Commits staged changes (all changes with `all`) in every repo that has some.
pub fn commit(selected: &[Selected], message: &str, all: bool, jobs: usize) -> Vec<OpResult> {
    exec::op_each(jobs, selected, |s| {
        if all {
            git(&s.dir, &["add", "--all"])?;
        }
        if git::git_ok(&s.dir, &["diff", "--cached", "--quiet"]) {
            return Ok("nothing to commit".into());
        }
        git(&s.dir, &["commit", "--quiet", "-m", message])?;
        Ok(format!("committed {}", git(&s.dir, &["rev-parse", "--short", "HEAD"])?))
    })
}

/// Runs the pre_push hook, then pushes the current branch and sets its upstream. Repos with `mirror_on_push`
/// then send the branch to their mirrors too.
pub fn push(ws: &Workspace, selected: &[Selected], dry_run: bool, jobs: usize) -> Vec<OpResult> {
    exec::op_each(jobs, selected, |s| {
        let pushed = push_one(ws, s, dry_run)?;
        if !s.repo.mirror_on_push || s.repo.mirrors.is_empty() {
            return Ok(pushed);
        }
        let branch = git::current_branch(&s.dir).context("detached HEAD")?;
        let mirrored = mirror::push_to_mirrors(s, &[format!("+HEAD:refs/heads/{branch}")], dry_run)
            .with_context(|| format!("{pushed}, but not to every mirror"))?;
        Ok(format!("{pushed}; {mirrored}"))
    })
}

/// Pushes the current branch to `origin` only.
pub fn push_one(ws: &Workspace, s: &Selected, dry_run: bool) -> Result<String> {
    let Some(branch) = git::current_branch(&s.dir) else { bail!("detached HEAD; nothing to push") };
    exec::run_hook(ws, s, HookKind::PrePush)?;
    git::run_remote_change(dry_run, "git", &s.dir, &["push", "--quiet", "-u", "origin", "HEAD"])?;
    Ok(if dry_run { format!("[dry-run] push {branch}") } else { format!("pushed {branch}") })
}

/// Starts feature branch `name` from the freshly fetched main branch of each repo.
pub fn hack(ws: &Workspace, selected: &[Selected], name: &str, jobs: usize) -> Vec<OpResult> {
    exec::op_each(jobs, selected, |s| hack_one(ws, s, name))
}

pub fn hack_one(ws: &Workspace, s: &Selected, name: &str) -> Result<String> {
    let main = ws.main_branch(&s.name, &s.dir);
    let _ = git(&s.dir, &["fetch", "--quiet", "origin", &main]);
    let start = git::remote_or_local(&s.dir, &main);
    git(&s.dir, &["switch", "--quiet", "--no-track", "-c", name, &start])?;
    Ok(format!("created {name} from {start}"))
}

/// Merges feature branch `name` (default: the current branch) into main and pushes main. The branch is then
/// deleted, or with `keep` left alone and returned to. On any failure the repo goes back to where it was checked out.
pub fn ship(ws: &Workspace, selected: &[Selected], name: Option<&str>, keep: bool, dry_run: bool, jobs: usize) -> Vec<OpResult> {
    exec::op_each(jobs, selected, |s| {
        let main = ws.main_branch(&s.name, &s.dir);
        let current = git::current_branch(&s.dir);
        let Some(feature) = name.map(str::to_string).or_else(|| current.clone()) else { bail!("detached HEAD") };
        let mut model = ws.branch_model(&s.name);
        model.main = Some(main.clone());
        if model.is_long_lived(&feature) {
            return Ok(format!("{feature} is a long-lived branch; skipped"));
        }
        if !git::ref_exists(&s.dir, &format!("refs/heads/{feature}")) {
            return Ok(format!("no branch {feature}; skipped"));
        }
        if !git::is_clean(&s.dir) {
            bail!("uncommitted changes");
        }
        if dry_run {
            let then = if keep { "keep" } else { "delete" };
            return Ok(format!("[dry-run] merge {feature} into {main}, push {main}, {then} {feature}"));
        }
        let start = match current {
            Some(branch) => vec!["switch".to_string(), "--quiet".into(), branch],
            None => vec!["switch".to_string(), "--quiet".into(), "--detach".into(), git(&s.dir, &["rev-parse", "HEAD"])?],
        };
        let return_to_start = || git(&s.dir, &start.iter().map(String::as_str).collect::<Vec<_>>());
        if let Err(e) = merge_into_main(ws, s, &feature, &main) {
            let _ = git(&s.dir, &["merge", "--abort"]);
            return_to_start()?;
            return Err(e);
        }
        if keep {
            return_to_start()?;
            return Ok(format!("shipped {feature} into {main}; kept {feature}"));
        }
        git(&s.dir, &["branch", "--quiet", "-d", &feature])?;
        let _ = git(&s.dir, &["push", "--quiet", "origin", "--delete", &feature]);
        Ok(format!("shipped {feature} into {main}"))
    })
}

fn merge_into_main(ws: &Workspace, s: &Selected, feature: &str, main: &str) -> Result<()> {
    git(&s.dir, &["switch", "--quiet", main])?;
    if git::git_ok(&s.dir, &["rev-parse", "--abbrev-ref", "@{u}"]) {
        git(&s.dir, &["pull", "--quiet", "--ff-only"])?;
    }
    git(&s.dir, &["merge", "--quiet", "--no-ff", "--no-edit", feature])?;
    exec::run_hook(ws, s, HookKind::PrePush)?;
    git(&s.dir, &["push", "--quiet", "origin", main])?;
    Ok(())
}

/// Moves the branch before `target` in the promote order into `target`: a fast-forward push with `ff`,
/// otherwise a PR (GitHub) or MR (GitLab).
pub fn promote(ws: &Workspace, selected: &[Selected], target: &str, ff: bool, dry_run: bool, jobs: usize) -> Vec<OpResult> {
    exec::op_each(jobs, selected, |s| {
        let order = ws.branch_model(&s.name).promote;
        let Some(source) = order.iter().position(|b| b == target).and_then(|i| i.checked_sub(1)).map(|i| &order[i]) else {
            return Ok(format!("{target} has no earlier branch in the promote order; skipped"));
        };
        git(&s.dir, &["fetch", "--quiet", "origin"])?;
        if git::count_missing(&s.dir, &format!("origin/{target}"), &format!("origin/{source}"))? == 0 {
            return Ok(format!("{target} already has everything in {source}"));
        }
        if ff {
            let refspec = format!("refs/remotes/origin/{source}:refs/heads/{target}");
            git::run_remote_change(dry_run, "git", &s.dir, &["push", "--quiet", "origin", &refspec])?;
            Ok(if dry_run { format!("[dry-run] fast-forward {target} to {source}") } else { format!("fast-forwarded {target} to {source}") })
        } else {
            let title = format!("Promote {source} → {target}");
            let body = format!("Promotes `{source}` into `{target}`. Opened by regatta.");
            let change = Change { title: &title, body: &body, draft: false };
            Forge::for_repo(ws, s)?.create_change(&s.dir, &change, target, source, dry_run)
        }
    })
}

/// Creates on `origin` each long-lived branch the config names that isn't there, starting from origin's default
/// branch. Branches that exist are never moved, and nothing local changes. Asks `origin` itself what exists,
/// because local copies can be stale and single-branch clones lack the other branches.
pub fn setup(ws: &Workspace, selected: &[Selected], dry_run: bool, jobs: usize) -> Vec<OpResult> {
    exec::op_each(jobs, selected, |s| {
        let model = ws.branch_model(&s.name);
        if model.long_lived().next().is_none() {
            return Ok("no branches configured; skipped".into());
        }
        if !s.dir.join(".git").exists() {
            bail!("not cloned");
        }
        let refs = git(&s.dir, &["ls-remote", "--symref", "origin", "HEAD", "refs/heads/*"])?;
        let refs: Vec<(&str, &str)> = refs.lines().filter_map(|line| line.split_once('\t')).collect();
        let missing: Vec<&str> = model
            .long_lived()
            .filter(|b| !refs.iter().any(|(_, name)| name.strip_prefix("refs/heads/") == Some(*b)))
            .collect();
        if missing.is_empty() {
            return Ok("every configured branch exists".into());
        }
        let default_ref = refs.iter().find(|(_, name)| *name == "HEAD").and_then(|(target, _)| target.strip_prefix("ref: "));
        let Some((commit, default_ref)) = default_ref.and_then(|d| refs.iter().find(|(_, name)| *name == d)) else {
            bail!("origin's default branch has no commits to start from");
        };
        git(&s.dir, &["fetch", "--quiet", "origin", default_ref])?;
        let refspecs: Vec<String> = missing.iter().map(|b| format!("{commit}:refs/heads/{b}")).collect();
        let mut args = vec!["push", "--quiet", "--atomic", "origin"];
        args.extend(refspecs.iter().map(String::as_str));
        git::run_remote_change(dry_run, "git", &s.dir, &args)?;
        let start = default_ref.trim_start_matches("refs/heads/");
        Ok(format!("{} {} from {start}", if dry_run { "[dry-run] create" } else { "created" }, missing.join(", ")))
    })
}

#[derive(serde::Serialize, Debug)]
pub struct DriftRow {
    pub repo: String,
    /// The later branch, holding commits ...
    pub branch: String,
    /// ... that this earlier branch lacks.
    pub missing_from: String,
    pub commits: u32,
}

/// For each adjacent pair in the promote order, commits on the later branch that never reached the
/// earlier one (e.g. a hotfix on production not merged back to develop).
pub fn drift(ws: &Workspace, selected: &[Selected], fetch: bool, jobs: usize) -> Vec<DriftRow> {
    exec::par_map(jobs, selected, |s| {
        if fetch {
            let _ = git(&s.dir, &["fetch", "--quiet", "origin"]);
        }
        let model = ws.branch_model(&s.name);
        let order = if model.promote.is_empty() { model.perennial } else { model.promote };
        order
            .windows(2)
            .filter_map(|pair| {
                let (earlier, later) = (git::remote_or_local(&s.dir, &pair[0]), git::remote_or_local(&s.dir, &pair[1]));
                let commits = git::count_missing(&s.dir, &earlier, &later).ok()?;
                (commits > 0).then(|| DriftRow { repo: s.name.clone(), branch: pair[1].clone(), missing_from: pair[0].clone(), commits })
            })
            .collect::<Vec<_>>()
    })
    .into_iter()
    .flatten()
    .collect()
}

/// Brings commits that exist only on later branches of the promote order back into the earlier ones, so each
/// branch contains the one after it again. Works on the remote branches: nothing is checked out, so local
/// changes don't matter. Unpushed commits on these branches are included. Every merge is made before anything
/// is pushed, so a conflict leaves the remote untouched. Repos without a promote order are left alone.
pub fn fix_drift(ws: &Workspace, selected: &[Selected], dry_run: bool, jobs: usize) -> Vec<OpResult> {
    exec::op_each(jobs, selected, |s| {
        let order = ws.branch_model(&s.name).promote;
        if order.len() < 2 {
            return Ok("no promote order configured; skipped".into());
        }
        git(&s.dir, &["fetch", "--quiet", "origin"])?;
        let mut notes = Vec::new();
        // (branch, its commit on the remote, the commit it should move to)
        let mut tips: Vec<(String, String, String)> = Vec::new();
        for branch in order {
            let (local, remote) = (format!("refs/heads/{branch}"), format!("refs/remotes/origin/{branch}"));
            if !git::ref_exists(&s.dir, &remote) {
                bail!("no branch {branch} on origin; set this repo's own `branches.promote`");
            }
            let pushed = git(&s.dir, &["rev-parse", &remote])?;
            let mut tip = pushed.clone();
            if git::ref_exists(&s.dir, &local) && git::count_missing(&s.dir, &remote, &local)? > 0 {
                if git::count_missing(&s.dir, &local, &remote)? > 0 {
                    bail!("local {branch} has diverged from origin/{branch}");
                }
                tip = git(&s.dir, &["rev-parse", &local])?;
                notes.push(format!("push local commits on {branch}"));
            }
            tips.push((branch, pushed, tip));
        }
        // Last pair first, so a fix on the final branch travels all the way to the first.
        for i in (0..tips.len() - 1).rev() {
            let (later, later_tip) = (tips[i + 1].0.clone(), tips[i + 1].2.clone());
            let (earlier, _, earlier_tip) = &mut tips[i];
            let commits = git::count_missing(&s.dir, earlier_tip, &later_tip)?;
            if commits == 0 {
                continue;
            }
            *earlier_tip = if git::count_missing(&s.dir, &later_tip, earlier_tip)? == 0 {
                later_tip
            } else {
                git::merge_commit(&s.dir, earlier_tip, &later_tip, &format!("Merge branch '{later}' into {earlier}"))
                    .with_context(|| format!("cannot merge {later} into {earlier}"))?
            };
            notes.push(format!("{later} → {earlier} ({commits} commit(s))"));
        }
        let refspecs: Vec<String> =
            tips.iter().filter(|(_, pushed, tip)| pushed != tip).map(|(branch, _, tip)| format!("{tip}:refs/heads/{branch}")).collect();
        if refspecs.is_empty() {
            return Ok("no drift".into());
        }
        let mut args = vec!["push", "--quiet", "--atomic", "origin"];
        args.extend(refspecs.iter().map(String::as_str));
        git::run_remote_change(dry_run, "git", &s.dir, &args)?;
        Ok(format!("{}{}", if dry_run { "[dry-run] " } else { "" }, notes.join("; ")))
    })
}
