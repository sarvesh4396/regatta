//! Forges through their CLIs, `gh` (GitHub) and `glab` (GitLab): linked PRs/MRs across repos,
//! a review/CI board, ordered merges and org/group listings.
// ponytail: forge CLIs own auth, SSO and self-hosted hosts; native REST clients only if a CLI becomes the bottleneck.

use crate::config::Workspace;
use crate::exec::{self, OpResult};
use crate::git::{self, run_remote_change};
use crate::select::Selected;
use crate::{branch, graph};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Forge {
    GitHub,
    GitLab,
}

/// What a PR/MR says and how it is opened.
pub struct Change<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub draft: bool,
}

impl Forge {
    pub fn parse(name: &str) -> Result<Forge> {
        match name {
            "github" => Ok(Forge::GitHub),
            "gitlab" => Ok(Forge::GitLab),
            other => bail!("unknown forge `{other}`; use github or gitlab"),
        }
    }

    /// The repo's `forge`, else the workspace's, else GitLab when the origin URL mentions gitlab, else GitHub.
    pub fn for_repo(ws: &Workspace, s: &Selected) -> Result<Forge> {
        if let Some(name) = s.repo.forge.as_deref().or(ws.config.workspace.forge.as_deref()) {
            return Forge::parse(name);
        }
        let url = git::git(&s.dir, &["remote", "get-url", "origin"]).ok().or_else(|| s.repo.url.clone()).unwrap_or_default();
        Ok(if url.contains("gitlab") { Forge::GitLab } else { Forge::GitHub })
    }

    pub fn name(self) -> &'static str {
        match self {
            Forge::GitHub => "github",
            Forge::GitLab => "gitlab",
        }
    }

    pub fn cli(self) -> &'static str {
        match self {
            Forge::GitHub => "gh",
            Forge::GitLab => "glab",
        }
    }

    /// Opens a PR (GitHub) or MR (GitLab) from `head` into `base`; returns its URL.
    pub fn create_change(self, dir: &Path, change: &Change, base: &str, head: &str, dry_run: bool) -> Result<String> {
        let Change { title, body, draft } = *change;
        let mut args = match self {
            Forge::GitHub => vec!["pr", "create", "--title", title, "--body", body, "--base", base, "--head", head],
            Forge::GitLab => vec!["mr", "create", "--title", title, "--description", body, "--target-branch", base, "--source-branch", head, "--yes"],
        };
        if draft {
            args.push("--draft");
        }
        let output = run_remote_change(dry_run, self.cli(), dir, &args)?;
        Ok(output.split_whitespace().rev().find(|t| t.starts_with("http")).map(str::to_string).unwrap_or(output))
    }

    fn set_body(self, dir: &Path, head: &str, body: &str, dry_run: bool) -> Result<String> {
        let args = match self {
            Forge::GitHub => ["pr", "edit", head, "--body", body],
            Forge::GitLab => ["mr", "update", head, "--description", body],
        };
        run_remote_change(dry_run, self.cli(), dir, &args)
    }

    fn merge(self, dir: &Path, head: &str, method: &str, dry_run: bool) -> Result<String> {
        let method_flag = format!("--{method}");
        let args: Vec<&str> = match self {
            Forge::GitHub => vec!["pr", "merge", head, &method_flag, "--delete-branch"],
            // Merge now rather than queueing auto-merge, so dependency order holds.
            Forge::GitLab => {
                let mut args = vec!["mr", "merge", head, "--yes", "--remove-source-branch", "--auto-merge=false"];
                if method != "merge" {
                    args.push(&method_flag);
                }
                args
            }
        };
        run_remote_change(dry_run, self.cli(), dir, &args)
    }

    fn view(self, dir: &Path, head: &str, row: &mut PrRow) -> Result<()> {
        match self {
            Forge::GitHub => {
                let json = git::run("gh", dir, &["pr", "view", head, "--json", "number,url,state,isDraft,reviewDecision,statusCheckRollup"])?;
                let pr: GhPr = serde_json::from_str(&json).context("unexpected `gh pr view` output")?;
                row.ci = Some(github_ci(&pr.status_check_rollup).into());
                row.number = Some(pr.number);
                row.url = Some(pr.url);
                row.state = Some(pr.state.to_lowercase());
                row.draft = pr.is_draft;
                row.review = pr.review_decision.filter(|r| !r.is_empty()).map(|r| r.to_lowercase());
            }
            Forge::GitLab => {
                let json = git::run("glab", dir, &["mr", "view", head, "--output", "json"])?;
                let mr: GlMr = serde_json::from_str(&json).context("unexpected `glab mr view` output")?;
                row.ci = Some(gitlab_ci(mr.head_pipeline.as_ref().map(|p| p.status.as_str())).into());
                row.number = Some(mr.iid);
                row.url = Some(mr.web_url);
                row.state = Some(mr.state);
                row.draft = mr.draft;
                row.review = mr.detailed_merge_status;
            }
        }
        Ok(())
    }
}

/// Pushes each repo's current branch and opens a PR/MR for it, then cross-links them all in their descriptions.
pub fn open_prs(
    ws: &Workspace,
    selected: &[Selected],
    change: &Change,
    base: Option<&str>,
    dry_run: bool,
    jobs: usize,
) -> Vec<OpResult> {
    let opened = exec::op_each(jobs, selected, |s| {
        let forge = Forge::for_repo(ws, s)?;
        let Some(head) = git::current_branch(&s.dir) else { bail!("detached HEAD") };
        let base = base.map(str::to_string).unwrap_or_else(|| ws.main_branch(&s.name, &s.dir));
        if head == base {
            bail!("on the base branch {base}; switch to a feature branch first");
        }
        branch::push_one(ws, s, dry_run)?;
        forge.create_change(&s.dir, change, &base, &head, dry_run)
    });
    let links: Vec<String> = opened.iter().filter(|r| r.ok).map(|r| format!("- {}: {}", r.repo, r.message)).collect();
    if links.len() < 2 {
        return opened;
    }
    let linked_body = format!("{}\n\n---\nLinked changes (regatta):\n{}", change.body, links.join("\n"));
    let ok_repos: Vec<Selected> = selected.iter().filter(|s| opened.iter().any(|r| r.ok && r.repo == s.name)).cloned().collect();
    let edits = exec::par_map(jobs, &ok_repos, |s| {
        let edit = || {
            let head = git::current_branch(&s.dir).context("detached HEAD")?;
            Forge::for_repo(ws, s)?.set_body(&s.dir, &head, &linked_body, dry_run)
        };
        OpResult::new(&s.name, edit())
    });
    opened
        .into_iter()
        .map(|r| match edits.iter().find(|e| e.repo == r.repo && !e.ok) {
            Some(failed) => OpResult { ok: false, is_shown: false, message: format!("{} (cross-linking failed: {})", r.message, failed.message), ..r },
            None => r,
        })
        .collect()
}

#[derive(Serialize, Debug, Default)]
pub struct PrRow {
    pub repo: String,
    pub forge: String,
    pub branch: String,
    /// PR number (GitHub) or MR iid (GitLab).
    pub number: Option<u64>,
    pub url: Option<String>,
    /// open/opened, merged, closed.
    pub state: Option<String>,
    pub draft: bool,
    /// GitHub review decision, or GitLab detailed merge status.
    pub review: Option<String>,
    /// failing, pending, passing or none.
    pub ci: Option<String>,
    pub error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhPr {
    number: u64,
    url: String,
    state: String,
    is_draft: bool,
    review_decision: Option<String>,
    #[serde(default)]
    status_check_rollup: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct GlMr {
    iid: u64,
    web_url: String,
    state: String,
    #[serde(default)]
    draft: bool,
    detailed_merge_status: Option<String>,
    head_pipeline: Option<GlPipeline>,
}

#[derive(Deserialize)]
struct GlPipeline {
    status: String,
}

/// One row per repo: the PR/MR for its current branch (or `branch`), with review and CI state.
pub fn board(ws: &Workspace, selected: &[Selected], branch: Option<&str>, jobs: usize) -> Vec<PrRow> {
    exec::par_map(jobs, selected, |s| {
        let head = branch.map(str::to_string).or_else(|| git::current_branch(&s.dir)).unwrap_or_default();
        let mut row = PrRow { repo: s.name.clone(), branch: head.clone(), ..Default::default() };
        let result = Forge::for_repo(ws, s).and_then(|forge| {
            row.forge = forge.name().to_string();
            forge.view(&s.dir, &head, &mut row)
        });
        if let Err(e) = result {
            row.error = Some(format!("{e:#}"));
        }
        row
    })
}

/// Folds GitHub check runs and status contexts into `failing`, `pending`, `passing` or `none`.
fn github_ci(checks: &[serde_json::Value]) -> &'static str {
    let states: Vec<String> = checks
        .iter()
        .map(|c| {
            let field = |k: &str| c.get(k).and_then(|v| v.as_str()).unwrap_or("").to_uppercase();
            if field("__typename") == "STATUSCONTEXT" || c.get("state").is_some() { field("state") } else { field("conclusion") }
        })
        .collect();
    if states.is_empty() {
        "none"
    } else if states.iter().any(|s| matches!(s.as_str(), "FAILURE" | "ERROR" | "CANCELLED" | "TIMED_OUT" | "ACTION_REQUIRED")) {
        "failing"
    } else if states.iter().any(|s| matches!(s.as_str(), "" | "PENDING" | "EXPECTED" | "QUEUED" | "IN_PROGRESS")) {
        "pending"
    } else {
        "passing"
    }
}

/// Maps a GitLab pipeline status onto the same four states.
fn gitlab_ci(status: Option<&str>) -> &'static str {
    match status {
        None => "none",
        Some("success") => "passing",
        Some("failed" | "canceled" | "canceling") => "failing",
        Some("skipped" | "manual") => "none",
        Some(_) => "pending",
    }
}

/// Merges each repo's PR/MR one at a time in dependency order, stopping at the first failure.
pub fn merge_prs(ws: &Workspace, selected: &[Selected], branch: Option<&str>, method: &str, dry_run: bool) -> Result<Vec<OpResult>> {
    let names: Vec<String> = selected.iter().map(|s| s.name.clone()).collect();
    let order: Vec<String> = graph::topo_levels(&ws.config.repos, &names)?.into_iter().flatten().collect();
    let mut results = Vec::new();
    let mut stopped = false;
    let width = exec::name_width(selected);
    for name in order {
        let s = selected.iter().find(|s| s.name == name).expect("selected");
        if stopped {
            results.push(OpResult { repo: name, ok: false, message: "skipped: an earlier merge failed".into(), is_shown: false });
            continue;
        }
        let head = branch.map(str::to_string).or_else(|| git::current_branch(&s.dir)).unwrap_or_default();
        let result = Forge::for_repo(ws, s)
            .and_then(|forge| forge.merge(&s.dir, &head, method, dry_run))
            .map(|out| if dry_run { out } else { format!("merged {head}") });
        stopped = result.is_err();
        results.push(OpResult::new(&name, result).print_live(width));
    }
    Ok(results)
}

/// A repo of an org (GitHub) or group (GitLab).
#[derive(Debug, Clone)]
pub struct OrgRepo {
    pub name: String,
    pub ssh_url: String,
    pub https_url: String,
    /// Clone URLs (ssh, https) of the repo this one was forked from.
    pub upstream: Option<(String, String)>,
}

impl OrgRepo {
    pub fn url(&self, https: bool) -> &str {
        if https { &self.https_url } else { &self.ssh_url }
    }
}

/// Lists the repos of a GitHub org or GitLab group (subgroups included). `host` selects a self-hosted instance.
pub fn org_repos(forge: Forge, org: &str, host: Option<&str>, dir: &Path) -> Result<Vec<OrgRepo>> {
    match forge {
        Forge::GitHub => {
            let envs: Vec<(&str, &str)> = host.map(|h| ("GH_HOST", h)).into_iter().collect();
            let json = git::run_with_env("gh", dir, &["repo", "list", org, "--limit", "5000", "--json", "name,sshUrl,url,isFork,parent"], &envs)?;
            let repos: Vec<GhRepo> = serde_json::from_str(&json).context("unexpected `gh repo list` output")?;
            let web = format!("https://{}", host.unwrap_or("github.com"));
            let ssh_host = host.unwrap_or("github.com");
            Ok(repos
                .into_iter()
                .map(|r| OrgRepo {
                    upstream: r.parent.filter(|_| r.is_fork).map(|p| {
                        (format!("git@{ssh_host}:{}/{}.git", p.owner.login, p.name), format!("{web}/{}/{}.git", p.owner.login, p.name))
                    }),
                    https_url: format!("{}.git", r.url),
                    ssh_url: r.ssh_url,
                    name: r.name,
                })
                .collect())
        }
        Forge::GitLab => {
            let envs: Vec<(&str, &str)> = host.map(|h| ("GITLAB_HOST", h)).into_iter().collect();
            let endpoint = format!("groups/{}/projects?per_page=100&include_subgroups=true", org.replace('/', "%2F"));
            let ndjson = git::run_with_env("glab", dir, &["api", &endpoint, "--paginate", "--output", "ndjson"], &envs)?;
            let projects = ndjson
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|line| serde_json::from_str::<GlProject>(line).context("unexpected `glab api` output"))
                .collect::<Result<Vec<_>>>()?;
            // Deleted projects linger, renamed, until GitLab purges them; they are gone for mirroring purposes.
            Ok(projects
                .into_iter()
                .filter(|p| p.marked_for_deletion_on.is_none() && p.marked_for_deletion_at.is_none())
                .map(|p| OrgRepo {
                    name: p.path,
                    ssh_url: p.ssh_url_to_repo,
                    https_url: p.http_url_to_repo,
                    upstream: p.forked_from_project.map(|f| (f.ssh_url_to_repo, f.http_url_to_repo)),
                })
                .collect())
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhRepo {
    name: String,
    ssh_url: String,
    url: String,
    #[serde(default)]
    is_fork: bool,
    parent: Option<GhParent>,
}

#[derive(Deserialize)]
struct GhParent {
    name: String,
    owner: GhOwner,
}

#[derive(Deserialize)]
struct GhOwner {
    login: String,
}

#[derive(Deserialize)]
struct GlProject {
    path: String,
    ssh_url_to_repo: String,
    http_url_to_repo: String,
    forked_from_project: Option<GlUpstream>,
    marked_for_deletion_on: Option<String>,
    marked_for_deletion_at: Option<String>,
}

#[derive(Deserialize)]
struct GlUpstream {
    ssh_url_to_repo: String,
    http_url_to_repo: String,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn github_ci_rollup() {
        assert_eq!(super::github_ci(&[]), "none");
        let pass = json!({"__typename": "CheckRun", "status": "COMPLETED", "conclusion": "SUCCESS"});
        let pending = json!({"__typename": "CheckRun", "status": "IN_PROGRESS", "conclusion": ""});
        let failed = json!({"__typename": "StatusContext", "state": "FAILURE"});
        assert_eq!(super::github_ci(std::slice::from_ref(&pass)), "passing");
        assert_eq!(super::github_ci(&[pass.clone(), pending]), "pending");
        assert_eq!(super::github_ci(&[pass, failed]), "failing");
    }

    #[test]
    fn gitlab_ci_states() {
        assert_eq!(super::gitlab_ci(None), "none");
        assert_eq!(super::gitlab_ci(Some("success")), "passing");
        assert_eq!(super::gitlab_ci(Some("running")), "pending");
        assert_eq!(super::gitlab_ci(Some("failed")), "failing");
    }
}
