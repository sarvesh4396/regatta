//! Thin layer over the system `git` binary, plus a parser for `git status --porcelain=v2`.

use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::path::Path;
use std::process::{Command, Stdio};

/// Runs a program in `dir` and returns its trimmed stdout; fails with stderr on a non-zero exit.
pub fn run(program: &str, dir: &Path, args: &[&str]) -> Result<String> {
    run_with_env(program, dir, args, &[])
}

/// `run` with extra environment variables.
pub fn run_with_env(program: &str, dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> Result<String> {
    let out = Command::new(program)
        .args(args)
        .envs(envs.iter().copied())
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("cannot run `{program}` in {}", dir.display()))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let detail = if stderr.trim().is_empty() { stdout.trim() } else { stderr.trim() };
        bail!("{program} {}: {detail}", args.join(" "))
    }
}

pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    run("git", dir, args)
}

/// True when the git command exits successfully.
pub fn git_ok(dir: &Path, args: &[&str]) -> bool {
    git(dir, args).is_ok()
}

/// Runs a command that changes something outside this machine, or only describes it when `dry_run`.
pub fn run_remote_change(dry_run: bool, program: &str, dir: &Path, args: &[&str]) -> Result<String> {
    if dry_run {
        return Ok(format!("[dry-run] {program} {}", args.join(" ")));
    }
    run(program, dir, args)
}

pub fn current_branch(dir: &Path) -> Option<String> {
    git(dir, &["branch", "--show-current"]).ok().filter(|b| !b.is_empty())
}

pub fn ref_exists(dir: &Path, reference: &str) -> bool {
    git_ok(dir, &["rev-parse", "--verify", "--quiet", &format!("{reference}^{{commit}}")])
}

/// `origin/<branch>` when it exists, else the local branch name.
pub fn remote_or_local(dir: &Path, branch: &str) -> String {
    let remote = format!("origin/{branch}");
    if ref_exists(dir, &remote) { remote } else { branch.to_string() }
}

pub fn is_clean(dir: &Path) -> bool {
    git(dir, &["status", "--porcelain"]).is_ok_and(|s| s.is_empty())
}

/// Commits in `to` that `from` lacks.
pub fn count_missing(dir: &Path, from: &str, to: &str) -> Result<u32> {
    Ok(git(dir, &["rev-list", "--count", &format!("{from}..{to}")])?.parse()?)
}

/// Merges `theirs` into `ours` without touching the index or working tree; returns the new, unreferenced
/// merge commit. Fails, listing the files, on conflict.
pub fn merge_commit(dir: &Path, ours: &str, theirs: &str, message: &str) -> Result<String> {
    let tree = match git(dir, &["merge-tree", "--write-tree", "--name-only", "--no-messages", ours, theirs]) {
        Ok(tree) => tree,
        Err(_) if !supports_merge_tree(dir) => bail!("this needs git 2.38 or newer"),
        Err(e) => {
            // A conflict prints the tree's id, then one conflicted file per line.
            let text = e.to_string();
            let files: Vec<&str> = text.lines().skip(1).collect();
            if files.is_empty() { bail!(text) }
            bail!("conflicts in {}", files.join(", "))
        }
    };
    let mut args = vec!["commit-tree", tree.as_str(), "-p", ours, "-p", theirs, "-m", message];
    if git(dir, &["config", "--type=bool", "commit.gpgsign"]).is_ok_and(|v| v == "true") {
        args.push("-S");
    }
    git(dir, &args)
}

/// True for git 2.38 and later, the first with `merge-tree --write-tree`.
fn supports_merge_tree(dir: &Path) -> bool {
    let version = git(dir, &["version"]).unwrap_or_default();
    let mut parts = version.trim_start_matches("git version ").split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0)) >= (2, 38)
}

/// Seconds since the last commit on HEAD.
pub fn last_commit_age_secs(dir: &Path) -> Option<u64> {
    let committed: u64 = git(dir, &["log", "-1", "--format=%ct"]).ok()?.parse().ok()?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    Some(now.saturating_sub(committed))
}

#[derive(Serialize, Clone, Default, Debug, PartialEq)]
pub struct RepoStatus {
    pub repo: String,
    pub path: String,
    pub cloned: bool,
    pub branch: Option<String>,
    pub detached: bool,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub staged: u32,
    pub modified: u32,
    pub untracked: u32,
    pub conflicted: u32,
    pub stash: u32,
    pub dirty: bool,
    pub error: Option<String>,
}

/// Status of the repo checked out at `dir`: read in-process with gitoxide, or with `git status` for
/// what that doesn't cover (submodules, sparse checkouts, unusual upstreams) or when
/// `REGATTA_GIT_STATUS=cli` is set. Both give identical results.
pub fn status(repo: &str, dir: &Path) -> RepoStatus {
    let mut status = RepoStatus {
        repo: repo.to_string(),
        path: dir.display().to_string(),
        cloned: dir.exists(),
        ..Default::default()
    };
    if !status.cloned {
        return status;
    }
    if std::env::var_os("REGATTA_GIT_STATUS").is_none_or(|v| v != "cli") {
        let mut native = status.clone();
        if let Ok(true) = native_status(dir, &mut native) {
            return native;
        }
    }
    match git(dir, &["status", "--porcelain=v2", "--branch", "--show-stash"]) {
        Ok(out) => parse_porcelain(&out, &mut status),
        Err(e) => status.error = Some(e.to_string()),
    }
    status
}

/// Fills `status` like `git status --porcelain=v2 --branch --show-stash` would, without starting a process.
/// Returns `Ok(false)` for repos it leaves to the git CLI.
fn native_status(dir: &Path, status: &mut RepoStatus) -> Result<bool> {
    use gix::status::index_worktree::iter::Summary;
    use std::collections::HashSet;

    // Racy-entry checks at nanosecond precision, as git does on platforms built with USE_NSEC; at whole
    // seconds every file committed in the index's second is re-hashed on each read.
    let repo = gix::open_opts(dir, gix::open::Options::default().config_overrides(["gitoxide.core.useNsec=true"]))?;
    let is_sparse = repo.config_snapshot().boolean("core.sparseCheckout") == Some(true);
    if repo.workdir() != Some(dir) || dir.join(".gitmodules").exists() || is_sparse {
        return Ok(false);
    }

    let head = repo.head()?;
    status.detached = head.is_detached();
    status.branch = head.referent_name().map(|name| name.shorten().to_string());
    if let Some(name) = head.referent_name() {
        let has_upstream_config = repo.config_snapshot().string(format!("branch.{}.merge", name.shorten()).as_str()).is_some();
        match repo.branch_remote_tracking_ref_name(name, gix::remote::Direction::Fetch) {
            // An upstream gix can't map to a remote-tracking ref (e.g. a local branch) is left to git.
            None if has_upstream_config => return Ok(false),
            None => {}
            Some(Err(_)) => return Ok(false),
            Some(Ok(tracking)) => {
                status.upstream = Some(tracking.as_ref().shorten().to_string());
                if let (Some(head_id), Ok(mut upstream)) = (head.id(), repo.find_reference(tracking.as_ref())) {
                    let upstream_id = upstream.peel_to_id()?.detach();
                    let head_id = head_id.detach();
                    status.ahead = repo.rev_walk([head_id]).with_hidden([upstream_id]).all()?.count() as u32;
                    status.behind = repo.rev_walk([upstream_id]).with_hidden([head_id]).all()?.count() as u32;
                }
            }
        }
    }
    if let Ok(stash) = repo.find_reference("refs/stash") {
        status.stash = stash.log_iter().all()?.map_or(0, |entries| entries.count()) as u32;
    }

    // One count per path, as git prints one line per path with an index (X) and a worktree (Y) column.
    let mut staged: HashSet<gix::bstr::BString> = HashSet::new();
    let mut modified: HashSet<gix::bstr::BString> = HashSet::new();
    let mut conflicted: HashSet<gix::bstr::BString> = HashSet::new();
    for item in repo.status(gix::progress::Discard)?.into_iter(None)? {
        match item? {
            gix::status::Item::TreeIndex(change) => {
                staged.insert(change.location().to_owned());
            }
            gix::status::Item::IndexWorktree(item) => match item.summary() {
                Some(Summary::Conflict) => {
                    conflicted.insert(item.rela_path().to_owned());
                }
                Some(Summary::Added) => status.untracked += 1,
                Some(_) => {
                    modified.insert(item.rela_path().to_owned());
                }
                None => {}
            },
        }
    }
    status.staged = staged.difference(&conflicted).count() as u32;
    status.modified = modified.difference(&conflicted).count() as u32;
    status.conflicted = conflicted.len() as u32;
    status.dirty = status.staged + status.modified + status.untracked + status.conflicted > 0;
    Ok(true)
}

pub fn parse_porcelain(out: &str, status: &mut RepoStatus) {
    for line in out.lines() {
        if let Some(head) = line.strip_prefix("# branch.head ") {
            status.detached = head == "(detached)";
            status.branch = (!status.detached).then(|| head.to_string());
        } else if let Some(upstream) = line.strip_prefix("# branch.upstream ") {
            status.upstream = Some(upstream.to_string());
        } else if let Some(ab) = line.strip_prefix("# branch.ab ") {
            let mut counts = ab.split_whitespace();
            status.ahead = counts.next().and_then(|a| a.trim_start_matches('+').parse().ok()).unwrap_or(0);
            status.behind = counts.next().and_then(|b| b.trim_start_matches('-').parse().ok()).unwrap_or(0);
        } else if let Some(stash) = line.strip_prefix("# stash ") {
            status.stash = stash.parse().unwrap_or(0);
        } else if line.starts_with("1 ") || line.starts_with("2 ") {
            let xy = line.as_bytes();
            status.staged += u32::from(xy.get(2) != Some(&b'.'));
            status.modified += u32::from(xy.get(3) != Some(&b'.'));
        } else if line.starts_with("u ") {
            status.conflicted += 1;
        } else if line.starts_with("? ") {
            status.untracked += 1;
        }
    }
    status.dirty = status.staged + status.modified + status.untracked + status.conflicted > 0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_v2() {
        let out = "# branch.oid 1234\n# branch.head feat\n# branch.upstream origin/feat\n# branch.ab +2 -1\n# stash 3\n\
                   1 M. N... 100644 100644 100644 a b src/a.rs\n1 .M N... 100644 100644 100644 a b src/b.rs\n\
                   2 R. N... 100644 100644 100644 a b R100 new\told\nu UU N... 1 2 3 4 a b c x\n? notes.txt\n";
        let mut st = RepoStatus::default();
        parse_porcelain(out, &mut st);
        assert_eq!(st.branch.as_deref(), Some("feat"));
        assert_eq!(st.upstream.as_deref(), Some("origin/feat"));
        assert_eq!((st.ahead, st.behind, st.stash), (2, 1, 3));
        assert_eq!((st.staged, st.modified, st.conflicted, st.untracked), (2, 1, 1, 1));
        assert!(st.dirty);
    }

    #[test]
    fn parses_detached_clean_head() {
        let mut st = RepoStatus::default();
        parse_porcelain("# branch.oid 1234\n# branch.head (detached)\n", &mut st);
        assert!(st.detached && st.branch.is_none() && !st.dirty);
    }

    /// Builds a repo in each state with a shell script and requires the in-process reader to match `git status`.
    #[cfg(unix)]
    #[test]
    fn native_status_matches_git_cli() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let prelude = "set -e; g() { git -c core.hooksPath=/dev/null -c user.name=T -c user.email=t@example.com -c init.defaultBranch=main \"$@\"; };";
        let sh = |dir: &Path, script: &str| {
            let out = Command::new("sh").arg("-c").arg(format!("{prelude} {script}")).current_dir(dir).output().unwrap();
            assert!(out.status.success(), "{script}: {}", String::from_utf8_lossy(&out.stderr));
        };
        let long = "line one\\nline two\\nline three\\nline four\\nline five\\n";
        sh(&root, &format!(
            "g init -q --bare origin.git; g clone -q origin.git seed 2>/dev/null; cd seed; mkdir src; \
             for f in a c d1 d2 r1 src/main.rs; do printf '{long}' > $f; done; g add .; g commit -qm one; \
             echo more >> a; g commit -qam two; g push -q origin HEAD:main"
        ));
        let scenarios: &[(&str, &str)] = &[
            ("clean", ""),
            ("ahead_behind", "g commit -q --allow-empty -m l1; g commit -q --allow-empty -m l2; \
                cd ..; g clone -q origin.git other-$$; cd other-$$; g commit -q --allow-empty -m r1; g push -q origin main; cd ../ahead_behind; g fetch -q"),
            ("worktree_mix", "echo n > new; mkdir -p d/e empty; touch d/e/f d/g src/new.rs; echo x >> a; echo y > b; g add b; \
                echo z >> c; g add c; echo w >> c; g rm -q d1; rm d2; g mv r1 r2; printf 'ignored.log\\n' > .gitignore; touch ignored.log"),
            ("stash", "echo s1 >> a; g stash -q; echo s2 >> c; g stash -q"),
            ("detached", "g switch -q --detach HEAD~1"),
            ("conflict", "g switch -qc side HEAD~1; echo side > a; g commit -qam side; g switch -q main; echo main > a; g commit -qam main; g merge -q side || true"),
            ("no_upstream", "g switch -qc local-only"),
            ("gone_upstream", "g switch -qc feat; g push -q -u origin feat 2>/dev/null; g update-ref -d refs/remotes/origin/feat"),
            ("intent_to_add", "echo i > ita; g add -N ita"),
            ("typechange", "rm a; ln -s c a"),
            ("exec_bit", "chmod +x c"),
            ("racy_same_size", "printf aaaa > racy; g add racy; printf bbbb > racy"),
            ("local_upstream", "g switch -qc topic; g branch -q -u main; g commit -q --allow-empty -m t"),
            ("unborn", "cd ..; rm -rf unborn; g init -q unborn; cd unborn; echo s > staged; g add staged; echo u > untracked"),
        ];
        for (name, script) in scenarios {
            let dir = root.join(name);
            sh(&root, &format!("g clone -q origin.git {name} 2>/dev/null; cd {name}; {script}"));
            let mut cli = RepoStatus::default();
            parse_porcelain(&git(&dir, &["status", "--porcelain=v2", "--branch", "--show-stash"]).unwrap(), &mut cli);
            let mut native = RepoStatus::default();
            match native_status(&dir, &mut native) {
                Ok(true) => assert_eq!(native, cli, "scenario `{name}`"),
                Ok(false) => assert_eq!(*name, "local_upstream", "only branches tracking a local branch go to the CLI"),
                Err(e) => panic!("scenario `{name}`: {e}"),
            }
        }
    }
}
