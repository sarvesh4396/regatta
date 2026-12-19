//! Workspace lifecycle: open one (with or without a config), discover repos (`init`), clone and update them
//! (`sync`), report `status`.

use crate::config::{Config, HookKind, Repo, UserConfig, Workspace, CONFIG_FILE};
use crate::exec::{self, OpResult};
use crate::git::{self, git};
use crate::out;
use crate::select::Selected;
use anyhow::{bail, Result};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Folders never searched for repos.
const SKIP_DIRS: [&str; 6] = [".git", "target", "node_modules", ".features", ".archive", ".regatta"];

/// How many folders deep to look for repos unless told otherwise.
pub const DEFAULT_SCAN_DEPTH: usize = 3;

/// The workspace around `start`: from the nearest `regatta.toml`, else the git repo `start` is in,
/// else every repo found under `start`. A `.code-workspace` file as `start` uses the repos in its folders.
/// Nothing is written to disk; `quiet` hides notes about skipped folders.
pub fn open(start: &Path, quiet: bool) -> Result<Workspace> {
    if is_code_workspace(start) {
        return from_code_workspace(start, quiet);
    }
    if let Some(root) = Workspace::find_root(start)? {
        return open_configured(&root);
    }
    let start = start.canonicalize()?;
    if let Some(repo_dir) = start.ancestors().find(|dir| dir.join(".git").exists()) {
        let root = repo_dir.parent().unwrap_or(repo_dir);
        let path = repo_dir.strip_prefix(root).unwrap_or(repo_dir).to_string_lossy().to_string();
        let name = if path.is_empty() { "root".to_string() } else { path.clone() };
        return without_config(root, vec![(name, Repo { path, ..Default::default() })]);
    }
    let repos = unlisted_repos(&start, &Config::default(), DEFAULT_SCAN_DEPTH, &[]);
    if repos.is_empty() {
        bail!("no {CONFIG_FILE}, and no git repos within {DEFAULT_SCAN_DEPTH} folders of {}", start.display());
    }
    without_config(&start, repos)
}

/// Loads the workspace at `root` on top of the user's defaults, adding repos found on disk when
/// `workspace.discover` is set.
pub fn open_configured(root: &Path) -> Result<Workspace> {
    let mut ws = Workspace::load(root)?;
    UserConfig::load()?.apply_to(&mut ws.config);
    if ws.config.workspace.discover {
        let found = unlisted_repos(root, &ws.config, DEFAULT_SCAN_DEPTH, &[]);
        ws.config.repos.extend(found);
    }
    Ok(ws)
}

/// True when `path` is a VS Code `.code-workspace` file.
pub fn is_code_workspace(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "code-workspace") && path.is_file()
}

/// The repos behind a `.code-workspace` file's folders: each folder that is a repo, the repos under a folder
/// that holds them, or the repo a folder lies inside. Folders with none of these are skipped.
fn from_code_workspace(file: &Path, quiet: bool) -> Result<Workspace> {
    let file = file.canonicalize()?;
    let root = file.parent().unwrap_or(Path::new("/"));
    let text = std::fs::read_to_string(&file)?;
    // ponytail: plain JSON only; VS Code also accepts comments and trailing commas. Strip them here if users hit it.
    let doc: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
        anyhow::anyhow!("cannot parse {}: {e} (comments and trailing commas aren't supported)", file.display())
    })?;
    let folders = doc.get("folders").and_then(|f| f.as_array()).cloned().unwrap_or_default();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let mut used_names: BTreeSet<String> = BTreeSet::new();
    let mut repos = Vec::new();
    for folder in &folders {
        let Some(path) = folder.get("path").and_then(|p| p.as_str()) else { continue };
        let Ok(dir) = root.join(path).canonicalize() else {
            if !quiet {
                eprintln!("note: {path} in {} does not exist", file.display());
            }
            continue;
        };
        let (dirs, given_name) = if dir.join(".git").exists() {
            (vec![dir.clone()], folder.get("name").and_then(|n| n.as_str()))
        } else {
            let below = discover(&dir, DEFAULT_SCAN_DEPTH, &[]);
            let dirs = if below.is_empty() {
                dir.ancestors().find(|d| d.join(".git").exists()).map(Path::to_path_buf).into_iter().collect()
            } else {
                below
            };
            (dirs, None)
        };
        if dirs.is_empty() && !quiet {
            eprintln!("note: {path} in {} has no git repo", file.display());
        }
        for dir in dirs {
            if !seen.insert(dir.clone()) {
                continue;
            }
            let rel = dir.strip_prefix(root).unwrap_or(&dir).to_string_lossy().replace('\\', "/");
            let base = given_name.map(str::to_string)
                .unwrap_or_else(|| dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| rel.clone()));
            let name = [base, rel.trim_start_matches('/').replace('/', "-")].into_iter()
                .find(|n| !used_names.contains(n)).unwrap_or_else(|| rel.clone());
            used_names.insert(name.clone());
            repos.push((name, Repo { path: rel, ..Default::default() }));
        }
    }
    if repos.is_empty() {
        bail!("no git repos in the folders of {}", file.display());
    }
    without_config(root, repos)
}

fn without_config(root: &Path, repos: Vec<(String, Repo)>) -> Result<Workspace> {
    let mut config = Config { repos: repos.into_iter().collect(), ..Default::default() };
    UserConfig::load()?.apply_to(&mut config);
    Ok(Workspace { root: root.to_path_buf(), config, has_config: false })
}

/// Repos on disk under `root` that `config` doesn't list, named after their folder (or their whole
/// relative path when that name is taken). Their URLs are left unset: reading one costs a process per repo.
fn unlisted_repos(root: &Path, config: &Config, depth: usize, excludes: &[glob::Pattern]) -> Vec<(String, Repo)> {
    let known_dirs: BTreeSet<PathBuf> = config.repos.values().map(|r| root.join(&r.path)).collect();
    let mut used_names: BTreeSet<String> = config.repos.keys().cloned().collect();
    let mut repos = Vec::new();
    let mut dirs = discover(root, depth, excludes);
    // Shallowest first: `lib` keeps its plain name and `group/lib` becomes `group-lib`.
    dirs.sort_by_key(|dir| dir.components().count());
    for dir in dirs {
        if known_dirs.contains(&dir) {
            continue;
        }
        let rel = dir.strip_prefix(root).unwrap_or(&dir).to_string_lossy().replace('\\', "/");
        let base = dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| rel.clone());
        let name = [base, rel.replace('/', "-")].into_iter().find(|n| !used_names.contains(n)).unwrap_or_else(|| rel.clone());
        used_names.insert(name.clone());
        repos.push((name, Repo { path: rel, ..Default::default() }));
    }
    repos
}

pub fn origin_url(dir: &Path) -> Option<String> {
    git(dir, &["remote", "get-url", "origin"]).ok()
}

/// A repo as `list` reports it.
#[derive(serde::Serialize)]
pub struct RepoInfo {
    pub name: String,
    pub path: PathBuf,
    pub url: Option<String>,
    pub tags: Vec<String>,
    pub depends_on: Vec<String>,
}

pub fn list(selected: &[Selected], jobs: usize) -> Vec<RepoInfo> {
    exec::par_map(jobs, selected, |s| RepoInfo {
        name: s.name.clone(),
        path: s.dir.clone(),
        url: s.repo.url.clone().or_else(|| origin_url(&s.dir)),
        tags: s.repo.tags.clone(),
        depends_on: s.repo.depends_on.clone(),
    })
}

/// Finds git repos under `root`, at most `depth` folders deep, without descending into repos.
pub fn discover(root: &Path, depth: usize, excludes: &[glob::Pattern]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0)];
    while let Some((dir, level)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            if !path.is_dir() || SKIP_DIRS.contains(&name.as_str()) || excludes.iter().any(|g| g.matches(&rel) || g.matches(&format!("{rel}/"))) {
                continue;
            }
            if path.join(".git").exists() {
                found.push(path);
            } else if level + 1 < depth {
                stack.push((path, level + 1));
            }
        }
    }
    found.sort();
    found
}

/// Writes discovered repos into `regatta.toml` (created or extended) and ignores them in a parent repo.
pub fn init(root: &Path, depth: usize, excludes: &[String]) -> Result<Vec<String>> {
    let patterns = excludes.iter().map(|e| glob::Pattern::new(e)).collect::<Result<Vec<_>, _>>()?;
    let existing = if crate::config::config_file(root)?.exists() { Workspace::load(root)?.config } else { Config::default() };
    let mut repos = unlisted_repos(root, &existing, depth, &patterns);
    for (_, repo) in &mut repos {
        repo.url = origin_url(&root.join(&repo.path));
    }
    let added = Workspace::add_entries(root, &repos, &[])?;
    if root.join(".git").exists() {
        let paths: Vec<&str> = repos.iter().filter(|(n, _)| added.contains(n)).map(|(_, r)| r.path.as_str()).collect();
        add_to_gitignore(root, &paths)?;
    }
    Ok(added)
}

/// Appends `/path/` lines for `paths` (plus regatta's own folders) to `.gitignore`, skipping ones already there.
pub fn add_to_gitignore(root: &Path, paths: &[&str]) -> Result<()> {
    let file = root.join(".gitignore");
    let existing = std::fs::read_to_string(&file).unwrap_or_default();
    let present: Vec<&str> = existing.lines().map(str::trim).collect();
    let mut text = existing.clone();
    for path in [".regatta", ".features", ".archive"].iter().chain(paths) {
        let line = format!("/{}/", path.trim_matches('/'));
        if !present.contains(&line.as_str()) {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&line);
            text.push('\n');
        }
    }
    if text != existing {
        std::fs::write(file, text)?;
    }
    Ok(())
}

pub struct SyncOpts {
    /// Blobless partial clone.
    pub partial: bool,
    pub depth: Option<u32>,
    pub single_branch: bool,
    /// Bring feature branches up to date with the main branch (rebase or merge).
    pub update: bool,
}

/// Clones missing repos; fetches the rest, fast-forwards long-lived branches and optionally updates feature branches.
pub fn sync(ws: &Workspace, selected: &[Selected], opts: &SyncOpts, jobs: usize) -> Vec<OpResult> {
    exec::op_each_outer_first(jobs, selected, |s| {
        let message = if s.dir.join(".git").exists() { update(ws, s, opts)? } else { clone(ws, s, opts)? };
        exec::run_hook(ws, s, HookKind::PostSync)?;
        Ok(message)
    })
}

fn clone(ws: &Workspace, s: &Selected, opts: &SyncOpts) -> Result<String> {
    let Some(url) = &s.repo.url else { bail!("not cloned and no url configured") };
    ws.check_outer_repo_is_cloned(&s.dir)?;
    let parent = s.dir.parent().unwrap_or(&ws.root);
    std::fs::create_dir_all(parent)?;
    let main = ws.branch_model(&s.name).main;
    let dir = s.dir.to_string_lossy().to_string();
    let depth = opts.depth.map(|d| d.to_string());
    let mut args = vec!["clone", "--quiet"];
    if opts.partial {
        args.push("--filter=blob:none");
    }
    if let Some(depth) = &depth {
        args.extend(["--depth", depth]);
    }
    if opts.single_branch {
        args.push("--single-branch");
    }
    if let Some(main) = &main {
        args.extend(["--branch", main]);
    }
    args.extend(["--", url, &dir]);
    git(parent, &args)?;
    exec::run_hook(ws, s, HookKind::PostClone)?;
    Ok("cloned".into())
}

fn update(ws: &Workspace, s: &Selected, opts: &SyncOpts) -> Result<String> {
    if git(&s.dir, &["remote"])?.is_empty() {
        return Ok("no remote; nothing to fetch".into());
    }
    git(&s.dir, &["fetch", "--quiet", "--all", "--prune"])?;
    let mut notes = vec!["fetched".to_string()];
    let mut model = ws.branch_model(&s.name);
    let main = ws.main_branch(&s.name, &s.dir);
    model.main = Some(main.clone());
    let current = git::current_branch(&s.dir);
    for branch in model.long_lived().filter(|b| current.as_deref() != Some(*b)) {
        notes.extend(fast_forward_other(&s.dir, branch)?);
    }
    let Some(branch) = current else { return Ok(notes.join("; ")) };
    notes.extend(fast_forward_current(&s.dir, &branch)?);
    if opts.update && !model.is_long_lived(&branch) {
        notes.push(update_feature_branch(&s.dir, &main, model.sync_strategy.as_deref())?);
    }
    Ok(notes.join("; "))
}

/// Moves the checked-out branch up to its upstream when that loses nothing; says why when it can't.
fn fast_forward_current(dir: &Path, branch: &str) -> Result<Option<String>> {
    if !git::git_ok(dir, &["rev-parse", "--verify", "--quiet", "@{u}"]) || git::count_missing(dir, "HEAD", "@{u}")? == 0 {
        return Ok(None);
    }
    Ok(Some(if git::count_missing(dir, "@{u}", "HEAD")? > 0 {
        format!("{branch} has diverged from upstream")
    } else if !git::is_clean(dir) {
        format!("{branch} is behind; not updated because of uncommitted changes")
    } else {
        git(dir, &["merge", "--ff-only", "--quiet", "@{u}"])?;
        format!("fast-forwarded {branch}")
    }))
}

/// Moves local branch `branch`, which isn't checked out, up to `origin/<branch>` when that loses nothing.
fn fast_forward_other(dir: &Path, branch: &str) -> Result<Option<String>> {
    let (local, remote) = (format!("refs/heads/{branch}"), format!("refs/remotes/origin/{branch}"));
    if !git::ref_exists(dir, &local) || !git::ref_exists(dir, &remote) || git::count_missing(dir, &local, &remote)? == 0 {
        return Ok(None);
    }
    // Refuses anything but a fast-forward, and branches checked out in another worktree.
    let is_updated = git::git_ok(dir, &["fetch", "--quiet", ".", &format!("{remote}:{local}")]);
    Ok(Some(if is_updated { format!("fast-forwarded {branch}") } else { format!("{branch} could not be fast-forwarded") }))
}

/// Rebases (default) or merges the current branch onto the main branch; aborts cleanly on conflict.
pub fn update_feature_branch(dir: &Path, main: &str, strategy: Option<&str>) -> Result<String> {
    let base = git::remote_or_local(dir, main);
    if !git::is_clean(dir) {
        bail!("uncommitted changes; not updating from {base}");
    }
    if strategy == Some("merge") {
        if let Err(e) = git(dir, &["merge", "--no-edit", "--quiet", &base]) {
            let _ = git(dir, &["merge", "--abort"]);
            bail!("merge from {base} conflicted and was aborted: {e}");
        }
        Ok(format!("merged {base}"))
    } else {
        if let Err(e) = git(dir, &["rebase", "--quiet", &base]) {
            let _ = git(dir, &["rebase", "--abort"]);
            bail!("rebase onto {base} conflicted and was aborted: {e}");
        }
        Ok(format!("rebased onto {base}"))
    }
}

pub fn status(selected: &[Selected], jobs: usize) -> Vec<git::RepoStatus> {
    exec::par_map(jobs, selected, |s| git::status(&s.name, &s.dir))
}

/// True when a repo has local changes, differs from its upstream, isn't cloned or can't be read.
pub fn needs_attention(st: &git::RepoStatus) -> bool {
    !st.cloned || st.error.is_some() || st.dirty || st.ahead > 0 || st.behind > 0
}

/// Commits listed per direction in a status block before the rest are only counted.
const MAX_LISTED_COMMITS: u32 = 10;

/// A repo's status in full: its state, changed files, stashes, and unpushed and incoming commits.
pub fn status_block(st: &git::RepoStatus) -> String {
    let [_, branch, upstream, changes] = status_row(st).try_into().expect("one cell per status column");
    let mut text = out::heading(&st.repo, &format!("{branch}, {upstream}, {changes}"));
    if !st.cloned || st.error.is_some() {
        return text;
    }
    let dir = Path::new(&st.path);
    let color = if out::color_enabled() { "always" } else { "never" };
    let color_status = format!("color.status={color}");
    let mut section = |title: &str, args: &[&str], hidden: u32| {
        let Ok(body) = git(dir, args) else { return };
        if !title.is_empty() {
            text.push_str(&format!("  {title}\n"));
        }
        text.push_str(&out::indent(&body));
        if hidden > 0 {
            text.push_str(&format!("  ... and {hidden} more\n"));
        }
    };
    if st.dirty {
        section("", &["-c", &color_status, "status", "--short"], 0);
    }
    if st.stash > 0 {
        section("stashed:", &["stash", "list"], 0);
    }
    let (limit, color_log) = (format!("-{MAX_LISTED_COMMITS}"), format!("--color={color}"));
    for (title, range, count) in [("unpushed:", "@{u}..", st.ahead), ("incoming:", "..@{u}", st.behind)] {
        if count > 0 {
            section(title, &["log", "--oneline", "--no-decorate", &limit, &color_log, range], count.saturating_sub(MAX_LISTED_COMMITS));
        }
    }
    text
}

pub const STATUS_HEADERS: [&str; 4] = ["REPO", "BRANCH", "UPSTREAM", "CHANGES"];

/// One human-readable status row matching `STATUS_HEADERS`.
pub fn status_row(st: &git::RepoStatus) -> Vec<String> {
    if !st.cloned {
        return vec![st.repo.clone(), "-".into(), "-".into(), "not cloned".into()];
    }
    if let Some(e) = &st.error {
        return vec![st.repo.clone(), "-".into(), "-".into(), format!("error: {e}")];
    }
    let branch = st.branch.clone().unwrap_or_else(|| "(detached)".into());
    let upstream = match (&st.upstream, st.ahead, st.behind) {
        (None, _, _) => "no upstream".to_string(),
        (Some(_), 0, 0) => "up to date".to_string(),
        (Some(_), a, b) => [(a, "↑"), (b, "↓")].iter().filter(|(n, _)| *n > 0).map(|(n, s)| format!("{s}{n}")).collect::<Vec<_>>().join(" "),
    };
    let mut changes = changes_summary(st);
    if st.stash > 0 {
        changes.push_str(&format!("  stash {}", st.stash));
    }
    vec![st.repo.clone(), branch, upstream, changes]
}

/// Human summary of local changes: `+staged ~modified ?untracked !conflicted`.
pub fn changes_summary(st: &git::RepoStatus) -> String {
    let parts: Vec<String> = [("+", st.staged), ("~", st.modified), ("?", st.untracked), ("!", st.conflicted)]
        .iter()
        .filter(|(_, n)| *n > 0)
        .map(|(sign, n)| format!("{sign}{n}"))
        .collect();
    if parts.is_empty() { "clean".into() } else { parts.join(" ") }
}

/// Best match for `query` among repo names: exact, prefix, substring, then in-order letters.
pub fn fuzzy_find<'a>(names: impl Iterator<Item = &'a String> + Clone, query: &str) -> Option<&'a String> {
    let q = query.to_lowercase();
    let lower = |n: &&String| n.to_lowercase();
    let is_subsequence = |name: &str| {
        let mut chars = name.chars();
        q.chars().all(|c| chars.any(|n| n == c))
    };
    names.clone().find(|n| lower(n) == q)
        .or_else(|| names.clone().filter(|n| lower(n).starts_with(&q)).min_by_key(|n| n.len()))
        .or_else(|| names.clone().filter(|n| lower(n).contains(&q)).min_by_key(|n| n.len()))
        .or_else(|| names.filter(|n| is_subsequence(&lower(n))).min_by_key(|n| n.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exclude_ending_in_globstar_skips_the_folder_itself() {
        let dir = tempfile::tempdir().unwrap();
        for repo in [".hidden", "shown"] {
            std::fs::create_dir_all(dir.path().join(repo).join(".git")).unwrap();
        }
        let found = discover(dir.path(), 3, &[glob::Pattern::new(".*/**").unwrap()]);
        assert_eq!(found, vec![dir.path().join("shown")]);
    }

    #[test]
    fn fuzzy_prefers_exact_then_prefix_then_substring() {
        let names: Vec<String> = ["api", "api-gateway", "web-api", "payments"].iter().map(|s| s.to_string()).collect();
        assert_eq!(fuzzy_find(names.iter(), "api").unwrap(), "api");
        assert_eq!(fuzzy_find(names.iter(), "api-g").unwrap(), "api-gateway");
        assert_eq!(fuzzy_find(names.iter(), "web").unwrap(), "web-api");
        assert_eq!(fuzzy_find(names.iter(), "pmts").unwrap(), "payments");
        assert!(fuzzy_find(names.iter(), "zzz").is_none());
    }

    #[test]
    fn gitignore_lines_are_added_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".gitignore"), "/target\n/api/").unwrap();
        add_to_gitignore(dir.path(), &["api", "lib"]).unwrap();
        add_to_gitignore(dir.path(), &["lib"]).unwrap();
        let text = std::fs::read_to_string(dir.path().join(".gitignore")).unwrap();
        assert_eq!(text, "/target\n/api/\n/.regatta/\n/.features/\n/.archive/\n/lib/\n");
    }

    #[test]
    fn code_workspace_folders_become_repos() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        for repo in ["a", "group/b", "group/c", "mono"] {
            std::fs::create_dir_all(root.join(repo).join(".git")).unwrap();
        }
        std::fs::create_dir_all(root.join("mono/pkg")).unwrap();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        let file = root.join("x.code-workspace");
        let mono_pkg = root.join("mono/pkg").to_string_lossy().replace('\\', "/");
        let doc = serde_json::json!({"folders": [
            {"path": "a", "name": "Alpha"}, {"path": "group"}, {"path": mono_pkg}, {"path": "docs"}, {"path": "mono"}
        ]});
        std::fs::write(&file, doc.to_string()).unwrap();
        let ws = open(&file, true).unwrap();
        assert_eq!(ws.root, root);
        let repos: Vec<(&str, &str)> = ws.config.repos.iter().map(|(n, r)| (n.as_str(), r.path.as_str())).collect();
        assert_eq!(repos, [("Alpha", "a"), ("b", "group/b"), ("c", "group/c"), ("mono", "mono")]);
    }
}
