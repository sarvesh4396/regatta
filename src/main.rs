//! regatta: a fast, single-binary workspace for many git repos.

mod branch;
mod campaign;
mod config;
mod exec;
mod feature;
mod forge;
mod git;
mod graph;
mod grep;
mod import;
mod lock;
mod mcp;
mod mirror;
mod out;
mod select;
mod tui;
mod workspace;

use anyhow::{bail, Context, Result};
use clap::{CommandFactory, Parser, Subcommand};
use config::Workspace;
use exec::{OpResult, RunResult, Show};
use out::Output;
use select::{Selected, Selection};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

#[derive(Parser)]
#[command(name = "regatta", version, about = "A fast, single-binary workspace for many git repos, for humans and coding agents")]
struct Cli {
    /// Run as if regatta was started in DIR, or use the repos in a VS Code .code-workspace file
    #[arg(short = 'C', long, value_name = "DIR", global = true)]
    root: Option<PathBuf>,
    /// Repos processed at once [default: workspace.jobs, else 2 × CPUs]
    #[arg(short, long, global = true)]
    jobs: Option<usize>,
    /// Output format
    #[arg(short, long, value_enum, default_value_t, global = true)]
    output: Output,
    /// Shorthand for `--output json`
    #[arg(long, global = true)]
    json: bool,
    /// Describe pushes, PRs and other remote changes instead of making them
    #[arg(long, global = true)]
    dry_run: bool,
    /// Show each repo in turn, in full: changed files and commits (status), or all its output (exec, run)
    #[arg(short, long, global = true, conflicts_with = "quiet")]
    verbose: bool,
    /// Show only what needs attention: repos with changes or drift (status), failures (everything else)
    #[arg(short, long, global = true)]
    quiet: bool,
    #[command(flatten)]
    selection: Selection,
    #[command(subcommand)]
    command: Cmd,
}

impl Cmd {
    /// True for commands that read tasks or mirrors from the config, or save state next to it.
    fn needs_config(&self) -> bool {
        matches!(self, Cmd::Run { .. } | Cmd::Lock { .. } | Cmd::Mirror { .. } | Cmd::Campaign { .. } | Cmd::Feature { .. })
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Find git repos under the current folder and write regatta.toml
    Init {
        /// How many folders deep to look
        #[arg(long, default_value_t = workspace::DEFAULT_SCAN_DEPTH)]
        depth: usize,
        /// Glob of relative paths to skip (repeatable)
        #[arg(long, value_name = "GLOB")]
        exclude: Vec<String>,
    },
    /// Add repos (and tasks) from mani.yaml, .meta, .mrconfig, gita's repos.csv, .gitopolis.toml or a folder of clones
    Import {
        /// A file or folder, or `gita`, `mr` or `ghq` for their default locations
        source: String,
    },
    /// Clone missing repos, fetch the rest and fast-forward their current and long-lived branches
    #[command(visible_alias = "pull")]
    Sync {
        /// Blobless partial clones
        #[arg(long)]
        partial: bool,
        /// Shallow clones with this many commits
        #[arg(long)]
        depth: Option<u32>,
        /// Clone only the main branch
        #[arg(long)]
        single_branch: bool,
        /// Also rebase (or merge) feature branches onto their main branch
        #[arg(long)]
        update: bool,
    },
    /// Branch, upstream drift and local changes of every repo
    Status,
    /// List repos with their paths, tags and dependencies
    List,
    /// Run a shell command in every selected repo
    Exec {
        #[command(flatten)]
        run: RunArgs,
        /// Run in dependency order
        #[arg(long)]
        ordered: bool,
        /// Shell program to use [default: sh, or cmd on Windows]
        #[arg(long)]
        shell: Option<String>,
        /// The command
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
    /// Run a named task from regatta.toml (in dependency order); lists tasks when none is given
    Run {
        /// Task name from `[task.NAME]`
        task: Option<String>,
        #[command(flatten)]
        run: RunArgs,
        /// Run every repo at once, ignoring depends_on
        #[arg(long)]
        no_order: bool,
        /// Ignore the task cache
        #[arg(long)]
        no_cache: bool,
    },
    /// Create, or switch to, one branch across the selected repos
    Branch {
        #[command(subcommand)]
        action: BranchCmd,
    },
    /// Commit staged changes in every repo that has some
    Commit {
        /// Commit message
        #[arg(short, long)]
        message: String,
        /// Stage all changes first
        #[arg(short, long)]
        all: bool,
    },
    /// Push the current branch of every repo (runs pre_push hooks)
    Push,
    /// Record each repo's commit in regatta.lock, or restore/compare against it
    Lock {
        #[command(subcommand)]
        action: Option<LockCmd>,
    },
    /// Create the configured long-lived branches that are missing on origin, from its default branch
    Setup,
    /// Start a feature branch from the up-to-date main branch in every repo
    Hack {
        /// Feature branch name
        name: String,
    },
    /// Merge a feature branch (default: current) into main, push, and delete it
    Ship {
        /// Feature branch [default: each repo's current branch]
        name: Option<String>,
        /// Keep the feature branch and stay on it
        #[arg(long)]
        keep: bool,
    },
    /// Push each repo's branch and open cross-linked PRs/MRs (same as `pr open`)
    Propose(PrOpenArgs),
    /// Move the previous branch in the promote order into TARGET (PR/MR, or fast-forward with --ff)
    Promote {
        /// Branch to promote into, e.g. staging
        target: String,
        /// Fast-forward TARGET on the remote instead of opening a PR
        #[arg(long)]
        ff: bool,
    },
    /// List commits on later long-lived branches that never reached earlier ones (e.g. unmerged hotfixes)
    Drift {
        /// Fetch before comparing
        #[arg(long)]
        fetch: bool,
        /// Merge those commits back into the earlier branches and push, following the promote order
        #[arg(long)]
        fix: bool,
    },
    /// Linked pull/merge requests across repos (GitHub via gh, GitLab via glab)
    Pr {
        #[command(subcommand)]
        action: PrCmd,
    },
    /// Keep folders in step with GitHub orgs and GitLab groups (`[[mirror]]`), and push repos to their mirrors
    Mirror {
        /// Also push each `[[mirror]]` to its `push_to`, and each repo to its own `mirrors`, overwriting them
        #[arg(long)]
        push: bool,
    },
    /// Fleet-wide changes: a saved repo set plus a branch; then use `--campaign NAME` with any command
    Campaign {
        #[command(subcommand)]
        action: CampaignCmd,
    },
    /// Show the dependency order (levels run one after another)
    Graph,
    /// Live dashboard: status of every repo; open a shell or editor, or run a command, in one
    Tui,
    /// Search tracked files across repos (git grep)
    Grep {
        /// Extended regex (or a literal string with -F)
        pattern: String,
        /// Match case-insensitively
        #[arg(short, long)]
        ignore_case: bool,
        /// Literal string, not a regex
        #[arg(short = 'F', long)]
        fixed: bool,
    },
    /// One worktree per repo on a shared branch, under .features/NAME (a workspace of its own)
    Feature {
        #[command(subcommand)]
        action: FeatureCmd,
    },
    /// Serve the workspace to coding agents over MCP (stdio)
    Serve {
        /// Speak the Model Context Protocol on stdin/stdout
        #[arg(long, required = true)]
        mcp: bool,
    },
    /// Runs `regatta-NAME` from PATH, like git and cargo plugins
    #[command(external_subcommand)]
    External(Vec<String>),
    /// Print the folder of the repo best matching QUERY (for `cd`)
    Path {
        /// Repo name, prefix, substring or in-order letters
        query: String,
    },
    /// Print shell completions
    Completions {
        /// bash, zsh, fish, powershell or elvish
        shell: clap_complete::Shell,
    },
    /// Print the man page
    Man,
    /// Print shell setup: an `rcd` function that cds into a repo, and the `rgt` alias
    ShellInit {
        /// bash, zsh, fish or powershell
        shell: clap_complete::Shell,
    },
}

#[derive(Subcommand)]
enum BranchCmd {
    /// Create NAME in every repo and switch to it
    New {
        /// Branch name
        name: String,
        /// Start point [default: current HEAD]
        #[arg(long)]
        from: Option<String>,
    },
    /// Switch every repo to NAME
    Switch {
        /// Branch name
        name: String,
    },
}

#[derive(clap::Args)]
struct PrOpenArgs {
    /// Title of every PR/MR
    #[arg(long)]
    title: String,
    /// Description; links to the sibling PRs/MRs are appended
    #[arg(long, default_value = "")]
    body: String,
    /// Base branch [default: each repo's main branch]
    #[arg(long)]
    base: Option<String>,
    /// Open as drafts
    #[arg(long)]
    draft: bool,
}

#[derive(Subcommand)]
enum PrCmd {
    /// Push each repo's branch and open cross-linked PRs/MRs
    Open(PrOpenArgs),
    /// Board of PR/MR, review and CI state per repo
    Status {
        /// Branch whose PRs to show [default: each repo's current branch]
        #[arg(long)]
        branch: Option<String>,
    },
    /// Merge the PRs/MRs in dependency order, stopping at the first failure
    Merge {
        /// Branch whose PRs/MRs to merge [default: each repo's current branch]
        #[arg(long)]
        branch: Option<String>,
        /// How the forge merges
        #[arg(long, value_enum, default_value_t = MergeMethod::Squash)]
        method: MergeMethod,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum MergeMethod {
    Merge,
    Squash,
    Rebase,
}

#[derive(Subcommand)]
enum CampaignCmd {
    /// Save the selected repos (optionally those matching --grep) as a campaign and start its branch
    New {
        /// Campaign name
        name: String,
        /// Keep only repos whose tracked files match this regex
        #[arg(long, value_name = "REGEX")]
        grep: Option<String>,
        /// Branch name [default: the campaign name]
        #[arg(long)]
        branch: Option<String>,
    },
    /// List campaigns
    List,
}

#[derive(Subcommand)]
enum FeatureCmd {
    /// Create worktrees on branch NAME for the selected repos
    New {
        /// Feature name; also the branch name
        name: String,
        /// Start point for a new branch [default: each repo's HEAD]
        #[arg(long)]
        from: Option<String>,
    },
    /// List features
    List,
    /// Remove a feature's worktrees (branches are kept)
    Rm {
        /// Feature name
        name: String,
        /// Remove even with uncommitted changes
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum LockCmd {
    /// Check out the locked commits (cloning missing repos)
    Restore,
    /// Compare HEAD with the locked commits
    Diff,
}

#[derive(clap::Args, Default)]
struct RunArgs {
    /// Stop starting new repos after the first failure
    #[arg(long)]
    fail_fast: bool,
    /// Kill a repo's command after this many seconds
    #[arg(long, value_name = "SECS")]
    timeout: Option<u64>,
    /// Run over ssh in a `[remote.NAME]` checkout instead of locally
    #[arg(long, value_name = "NAME")]
    remote: Option<String>,
}

fn main() -> ExitCode {
    // Piped into `head` and the reader went away: stop quietly, like other Unix tools (exit 141 = SIGPIPE).
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if info.payload().downcast_ref::<String>().is_some_and(|m| m.contains("Broken pipe")) {
            std::process::exit(141);
        }
        default_hook(info);
    }));
    let mut cli = Cli::parse();
    if cli.json {
        cli.output = Output::Json;
    }
    if cli.output == Output::Auto && !cli.quiet && out::stdout_is_terminal() && !matches!(cli.command, Cmd::Serve { .. }) {
        out::enable_live();
    }
    let output = cli.output;
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            if output.is_json() {
                out::print_json_error(&e);
            }
            eprintln!("{} {e:#}", out::paint("error:", "31;1"));
            ExitCode::from(2)
        }
    }
}

fn start_dir(cli: &Cli) -> Result<PathBuf> {
    match &cli.root {
        Some(dir) => Ok(dir.clone()),
        None => Ok(std::env::current_dir()?),
    }
}

fn load(cli: &Cli) -> Result<(Workspace, usize)> {
    let start = start_dir(cli)?;
    let ws = if cli.command.needs_config() {
        if workspace::is_code_workspace(&start) {
            bail!("this command needs a regatta.toml; a .code-workspace file only lists repos (run `regatta init`)");
        }
        workspace::open_configured(&Workspace::require_root(&start)?)?
    } else {
        workspace::open(&start, cli.quiet)?
    };
    if !ws.has_config && !cli.quiet {
        let mut repos = ws.config.repos.values();
        match (repos.next(), repos.next()) {
            (Some(only), None) => eprintln!("no regatta.toml; using the repo at {}", ws.repo_dir(only).display()),
            _ => eprintln!("no regatta.toml; using {} repos found in {}", ws.config.repos.len(), ws.root.display()),
        }
    }
    let jobs = ws.jobs(cli.jobs);
    Ok((ws, jobs))
}

fn load_selected(cli: &Cli) -> Result<(Workspace, usize, Vec<Selected>)> {
    let (ws, jobs) = load(cli)?;
    let selected = select::select(&ws, &cli.selection, jobs)?;
    Ok((ws, jobs, selected))
}

fn run(cli: Cli) -> Result<ExitCode> {
    let output = cli.output;
    match &cli.command {
        Cmd::Init { depth, exclude } => {
            let root = start_dir(&cli)?.canonicalize()?;
            let added = workspace::init(&root, *depth, exclude)?;
            let file = config::config_file(&root)?;
            if output.is_json() {
                out::print_json(output, &[serde_json::json!({"config": file, "added": added})]);
                return Ok(ExitCode::SUCCESS);
            }
            println!("added {} repo(s) to {}", added.len(), file.display());
            for name in added {
                println!("  {name}");
            }
        }
        Cmd::Import { source } => {
            let root = match Workspace::discover(&start_dir(&cli)?) {
                Ok(ws) => ws.root,
                Err(_) => start_dir(&cli)?.canonicalize()?,
            };
            let imported = import::import(source, &root)?;
            let added = Workspace::add_entries(&root, &imported.repos, &imported.tasks)?;
            let file = config::config_file(&root)?;
            if output.is_json() {
                let row = serde_json::json!({
                    "config": file,
                    "kind": imported.kind,
                    "added": added,
                    "repos_found": imported.repos.len(),
                    "tasks_found": imported.tasks.len(),
                });
                out::print_json(output, &[row]);
                return Ok(ExitCode::SUCCESS);
            }
            println!(
                "imported {} of {} repo(s) and {} task(s) from {} into {}",
                added.len(),
                imported.repos.len(),
                imported.tasks.len(),
                imported.kind,
                file.display()
            );
        }
        Cmd::Sync { partial, depth, single_branch, update } => {
            let (ws, jobs, selected) = load_selected(&cli)?;
            let opts = workspace::SyncOpts { partial: *partial, depth: *depth, single_branch: *single_branch, update: *update };
            return Ok(report_ops(&workspace::sync(&ws, &selected, &opts, jobs), output, cli.quiet));
        }
        Cmd::Status => {
            let (_, jobs, selected) = load_selected(&cli)?;
            let statuses = workspace::status(&selected, jobs);
            if output.is_json() {
                out::print_json(output, &statuses);
            } else if cli.verbose {
                let blocks = exec::par_map(jobs, &statuses, workspace::status_block);
                print!("{}", blocks.concat());
                print_status_summary(&statuses);
            } else {
                let shown: Vec<&git::RepoStatus> = statuses.iter().filter(|st| !cli.quiet || workspace::needs_attention(st)).collect();
                if !shown.is_empty() {
                    let rows: Vec<Vec<String>> = shown.into_iter().map(workspace::status_row).collect();
                    print!("{}", out::table(&workspace::STATUS_HEADERS, &rows));
                }
                print_status_summary(&statuses);
            }
        }
        Cmd::List => {
            let (_, jobs, selected) = load_selected(&cli)?;
            if output.is_json() {
                out::print_json(output, &workspace::list(&selected, jobs));
            } else {
                let rows: Vec<Vec<String>> = selected
                    .iter()
                    .map(|s| vec![s.name.clone(), s.repo.path.clone(), s.repo.tags.join(","), s.repo.depends_on.join(",")])
                    .collect();
                print!("{}", out::table(&["REPO", "PATH", "TAGS", "DEPENDS ON"], &rows));
            }
        }
        Cmd::Exec { run, ordered, shell, command } => {
            let (ws, jobs, selected) = load_selected(&cli)?;
            let job = exec::Job { cmd: command.join(" "), shell: shell.clone(), env: Default::default(), cache_as: None };
            return run_job(&ws, &selected, &job, run, *ordered, jobs, &cli);
        }
        Cmd::Run { task, run, no_order, no_cache } => {
            let (ws, jobs, selected) = load_selected(&cli)?;
            let Some(task_name) = task else {
                if output.is_json() {
                    let rows: Vec<serde_json::Value> = ws
                        .config
                        .tasks
                        .iter()
                        .map(|(n, t)| serde_json::json!({"name": n, "description": t.description, "cmd": t.cmd}))
                        .collect();
                    out::print_json(output, &rows);
                    return Ok(ExitCode::SUCCESS);
                }
                let rows: Vec<Vec<String>> = ws
                    .config
                    .tasks
                    .iter()
                    .map(|(n, t)| vec![n.clone(), t.description.clone().unwrap_or_else(|| t.cmd.clone())])
                    .collect();
                print!("{}", out::table(&["TASK", "DESCRIPTION"], &rows));
                return Ok(ExitCode::SUCCESS);
            };
            let task = ws.config.tasks.get(task_name).with_context(|| {
                let known: Vec<&str> = ws.config.tasks.keys().map(String::as_str).collect();
                format!("no task `{task_name}`; known tasks: {}", known.join(", "))
            })?;
            let job = exec::Job {
                cmd: task.cmd.clone(),
                shell: task.shell.clone(),
                env: task.env.clone(),
                cache_as: (task.cache && !no_cache).then(|| task_name.clone()),
            };
            return run_job(&ws, &selected, &job, run, !no_order, jobs, &cli);
        }
        Cmd::Branch { action } => {
            let (_, jobs, selected) = load_selected(&cli)?;
            let results = match action {
                BranchCmd::New { name, from } => branch::create(&selected, name, from.as_deref(), jobs),
                BranchCmd::Switch { name } => branch::switch(&selected, name, jobs),
            };
            return Ok(report_ops(&results, output, cli.quiet));
        }
        Cmd::Commit { message, all } => {
            let (_, jobs, selected) = load_selected(&cli)?;
            return Ok(report_ops(&branch::commit(&selected, message, *all, jobs), output, cli.quiet));
        }
        Cmd::Push => {
            let (ws, jobs, selected) = load_selected(&cli)?;
            return Ok(report_ops(&branch::push(&ws, &selected, cli.dry_run, jobs), output, cli.quiet));
        }
        Cmd::Lock { action } => {
            let (ws, jobs, selected) = load_selected(&cli)?;
            match action {
                None => return Ok(report_ops(&lock::write(&ws, &selected, jobs)?, output, cli.quiet)),
                Some(LockCmd::Restore) => return Ok(report_ops(&lock::restore(&ws, &selected, jobs)?, output, cli.quiet)),
                Some(LockCmd::Diff) => {
                    let drift = lock::diff(&ws, &selected, jobs)?;
                    if output.is_json() {
                        out::print_json(output, &drift);
                    } else {
                        let rows: Vec<Vec<String>> = drift
                            .iter()
                            .map(|d| vec![d.repo.clone(), short_sha(&d.locked), short_sha(&d.current), d.state.clone()])
                            .collect();
                        print!("{}", out::table(&["REPO", "LOCKED", "HEAD", "STATE"], &rows));
                    }
                    return Ok(exit_code(drift.iter().all(|d| d.state == "matches")));
                }
            }
        }
        Cmd::Setup => {
            let (ws, jobs, selected) = load_selected(&cli)?;
            return Ok(report_ops(&branch::setup(&ws, &selected, cli.dry_run, jobs), output, cli.quiet));
        }
        Cmd::Hack { name } => {
            let (ws, jobs, selected) = load_selected(&cli)?;
            return Ok(report_ops(&branch::hack(&ws, &selected, name, jobs), output, cli.quiet));
        }
        Cmd::Ship { name, keep } => {
            let (ws, jobs, selected) = load_selected(&cli)?;
            return Ok(report_ops(&branch::ship(&ws, &selected, name.as_deref(), *keep, cli.dry_run, jobs), output, cli.quiet));
        }
        Cmd::Propose(args) | Cmd::Pr { action: PrCmd::Open(args) } => {
            let (ws, jobs, selected) = load_selected(&cli)?;
            let change = forge::Change { title: &args.title, body: &args.body, draft: args.draft };
            let results = forge::open_prs(&ws, &selected, &change, args.base.as_deref(), cli.dry_run, jobs);
            return Ok(report_ops(&results, output, cli.quiet));
        }
        Cmd::Pr { action: PrCmd::Status { branch } } => {
            let (ws, jobs, selected) = load_selected(&cli)?;
            let rows = forge::board(&ws, &selected, branch.as_deref(), jobs);
            if output.is_json() {
                out::print_json(output, &rows);
            } else {
                let table_rows: Vec<Vec<String>> = rows
                    .iter()
                    .map(|r| {
                        let opt = |v: &Option<String>| v.clone().unwrap_or_else(|| "-".into());
                        let state = if r.draft { "DRAFT".to_string() } else { opt(&r.state) };
                        let sigil = if r.forge == "gitlab" { "!" } else { "#" };
                        let pr = r.number.map(|n| format!("{sigil}{n}")).unwrap_or_else(|| "-".into());
                        let last = r.error.clone().or_else(|| r.url.clone()).unwrap_or_default();
                        vec![r.repo.clone(), r.branch.clone(), pr, state, opt(&r.review), opt(&r.ci), last]
                    })
                    .collect();
                print!("{}", out::table(&["REPO", "BRANCH", "PR", "STATE", "REVIEW", "CI", "URL"], &table_rows));
            }
            return Ok(exit_code(rows.iter().all(|r| r.error.is_none())));
        }
        Cmd::Pr { action: PrCmd::Merge { branch, method } } => {
            let (ws, _, selected) = load_selected(&cli)?;
            let method = match method {
                MergeMethod::Merge => "merge",
                MergeMethod::Squash => "squash",
                MergeMethod::Rebase => "rebase",
            };
            return Ok(report_ops(&forge::merge_prs(&ws, &selected, branch.as_deref(), method, cli.dry_run)?, output, cli.quiet));
        }
        Cmd::Promote { target, ff } => {
            let (ws, jobs, selected) = load_selected(&cli)?;
            return Ok(report_ops(&branch::promote(&ws, &selected, target, *ff, cli.dry_run, jobs), output, cli.quiet));
        }
        Cmd::Drift { fetch, fix } => {
            let (ws, jobs, selected) = load_selected(&cli)?;
            if *fix {
                return Ok(report_ops(&branch::fix_drift(&ws, &selected, cli.dry_run, jobs), output, cli.quiet));
            }
            let rows = branch::drift(&ws, &selected, *fetch, jobs);
            if output.is_json() {
                out::print_json(output, &rows);
            } else if rows.is_empty() {
                println!("no drift: every later branch is contained in the branch before it");
            } else {
                let table_rows: Vec<Vec<String>> =
                    rows.iter().map(|r| vec![r.repo.clone(), r.branch.clone(), r.missing_from.clone(), r.commits.to_string()]).collect();
                print!("{}", out::table(&["REPO", "BRANCH", "NOT IN", "COMMITS"], &table_rows));
            }
            return Ok(exit_code(rows.is_empty()));
        }
        Cmd::Mirror { push } => {
            let (ws, jobs, selected) = load_selected(&cli)?;
            // Picking repos means just those repos' mirrors, not whole orgs.
            let is_whole_workspace = cli.selection == Selection::default();
            let has_orgs = is_whole_workspace && !ws.config.mirrors.is_empty();
            let has_repo_mirrors = selected.iter().any(|s| !s.repo.mirrors.is_empty());
            match (has_orgs, has_repo_mirrors, *push) {
                (false, true, false) => bail!("repo `mirrors` are only pushed to; add --push"),
                (false, false, _) if is_whole_workspace => bail!("no [[mirror]] and no repo `mirrors` in regatta.toml"),
                (false, false, _) => bail!("none of the selected repos has `mirrors` in regatta.toml"),
                _ => {}
            }
            let mut results = if has_orgs { mirror::run(&ws, *push, cli.dry_run, jobs)? } else { Vec::new() };
            if *push {
                results.extend(mirror::push_repos(&selected, cli.dry_run, jobs));
            }
            return Ok(report_ops(&results, output, cli.quiet));
        }
        Cmd::Campaign { action } => {
            let (ws, jobs, selected) = load_selected(&cli)?;
            match action {
                CampaignCmd::New { name, grep, branch } => {
                    let results = campaign::create(&ws, &selected, name, grep.as_deref(), branch.as_deref(), jobs)?;
                    return Ok(report_ops(&results, output, cli.quiet));
                }
                CampaignCmd::List => {
                    let campaigns = campaign::list(&ws)?;
                    if output.is_json() {
                        let rows: Vec<serde_json::Value> =
                            campaigns.iter().map(|(n, c)| serde_json::json!({"name": n, "branch": c.branch, "repos": c.repos})).collect();
                        out::print_json(output, &rows);
                    } else {
                        let rows: Vec<Vec<String>> =
                            campaigns.iter().map(|(n, c)| vec![n.clone(), c.branch.clone(), c.repos.join(", ")]).collect();
                        print!("{}", out::table(&["CAMPAIGN", "BRANCH", "REPOS"], &rows));
                    }
                }
            }
        }
        Cmd::Tui => {
            let (ws, jobs, selected) = load_selected(&cli)?;
            tui::run(&ws, &selected, jobs)?;
        }
        Cmd::Grep { pattern, ignore_case, fixed } => {
            let (_, jobs, selected) = load_selected(&cli)?;
            let matches = grep::grep(&selected, pattern, &grep::GrepOpts { ignore_case: *ignore_case, fixed: *fixed }, jobs)?;
            if output.is_json() {
                out::print_json(output, &matches);
            } else {
                for m in &matches {
                    println!("{}:{}:{}: {}", out::paint(&m.repo, out::repo_color(&m.repo)), m.file, m.line, m.text);
                }
            }
            return Ok(exit_code(!matches.is_empty()));
        }
        Cmd::Feature { action } => {
            let (ws, jobs, selected) = load_selected(&cli)?;
            match action {
                FeatureCmd::New { name, from } => return Ok(report_ops(&feature::create(&ws, &selected, name, from.as_deref(), jobs)?, output, cli.quiet)),
                FeatureCmd::Rm { name, force } => return Ok(report_ops(&feature::remove(&ws, &selected, name, *force, jobs)?, output, cli.quiet)),
                FeatureCmd::List => {
                    let names = feature::list(&ws);
                    if output.is_json() {
                        out::print_json(output, &names);
                    } else {
                        names.iter().for_each(|n| println!("{n}"));
                    }
                }
            }
        }
        Cmd::Serve { .. } => mcp::serve(&start_dir(&cli)?, cli.jobs)?,
        Cmd::External(args) => {
            let name = &args[0];
            let mut command = std::process::Command::new(format!("regatta-{name}"));
            command.args(&args[1..]);
            if let Ok(ws) = Workspace::discover(&start_dir(&cli)?) {
                command.env("REGATTA_ROOT", &ws.root);
            }
            match command.status() {
                Ok(status) => return Ok(ExitCode::from(status.code().unwrap_or(1).clamp(0, 255) as u8)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("cannot run `regatta-{name}`")),
            }
            // No plugin: a git alias of that name runs in each selected repo, like `exec -- git NAME ...`.
            let alias = git::run("git", &start_dir(&cli)?, &["config", "--get", &format!("alias.{name}")]).unwrap_or_default();
            if alias.is_empty() {
                bail!("unknown command `{name}` (no `regatta-{name}` on PATH and no git alias `{name}`)");
            }
            let (ws, jobs, selected) = load_selected(&cli)?;
            eprintln!("git alias {name} = {alias}, in {} repo(s)", selected.len());
            if cli.dry_run {
                return Ok(ExitCode::SUCCESS);
            }
            // ponytail: POSIX quoting only; on Windows (cmd) arguments with spaces or quotes may split.
            let words: Vec<String> = args.iter().map(|a| if a.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c)) { a.clone() } else { exec::shell_quote(a) }).collect();
            let job = exec::Job { cmd: format!("git {}", words.join(" ")), shell: None, env: Default::default(), cache_as: None };
            return run_job(&ws, &selected, &job, &RunArgs::default(), false, jobs, &cli);
        }
        Cmd::Graph => {
            let (ws, _, selected) = load_selected(&cli)?;
            let names: Vec<String> = selected.iter().map(|s| s.name.clone()).collect();
            let levels = graph::topo_levels(&ws.config.repos, &names)?;
            if output.is_json() {
                out::print_json(output, &levels);
            } else {
                for (i, level) in levels.iter().enumerate() {
                    println!("{}  {}", i + 1, level.join(" "));
                }
            }
        }
        Cmd::Path { query } => {
            let (ws, _) = load(&cli)?;
            let Some(name) = workspace::fuzzy_find(ws.config.repos.keys(), query) else {
                bail!("no repo matches `{query}`");
            };
            let dir = ws.repo_dir(&ws.config.repos[name]);
            if output.is_json() {
                out::print_json(output, &[serde_json::json!({"repo": name, "path": dir})]);
            } else {
                println!("{}", dir.display());
            }
        }
        Cmd::Completions { shell } => {
            clap_complete::generate(*shell, &mut Cli::command(), "regatta", &mut std::io::stdout());
        }
        Cmd::Man => clap_mangen::Man::new(Cli::command()).render(&mut std::io::stdout())?,
        Cmd::ShellInit { shell } => print!("{}", shell_init(*shell)?),
    }
    Ok(ExitCode::SUCCESS)
}

fn run_job(
    ws: &Workspace,
    selected: &[Selected],
    job: &exec::Job,
    args: &RunArgs,
    ordered: bool,
    jobs: usize,
    cli: &Cli,
) -> Result<ExitCode> {
    let remote = match &args.remote {
        Some(name) => Some(ws.config.remotes.get(name).with_context(|| format!("no [remote.{name}] in regatta.toml"))?.clone()),
        None => None,
    };
    let opts = exec::RunOpts {
        jobs,
        fail_fast: args.fail_fast,
        timeout: args.timeout.map(Duration::from_secs),
        show: match cli.output {
            Output::Auto | Output::Stream if cli.verbose => Show::Blocks,
            Output::Auto | Output::Stream if cli.quiet => Show::FailedBlocks,
            Output::Auto | Output::Stream => Show::Lines,
            _ => Show::Nothing,
        },
        ordered,
        remote,
    };
    let started = std::time::Instant::now();
    let results = exec::run(ws, selected, job, &opts)?;
    report_runs(&results, cli.output, started.elapsed());
    Ok(exit_code(results.iter().all(|r| r.ok)))
}

fn short_sha(sha: &Option<String>) -> String {
    sha.as_deref().map(|s| s[..12.min(s.len())].to_string()).unwrap_or_else(|| "-".into())
}

fn exit_code(all_ok: bool) -> ExitCode {
    if all_ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn report_runs(results: &[RunResult], output: Output, elapsed: Duration) {
    match output {
        Output::Json | Output::Jsonl => out::print_json(output, results),
        Output::Table => {
            let rows: Vec<Vec<String>> = results
                .iter()
                .map(|r| vec![r.repo.clone(), r.outcome(), format!("{}{}", r.stdout, r.stderr).trim_end().to_string()])
                .collect();
            print!("{}", out::table(&["REPO", "RESULT", "OUTPUT"], &rows));
        }
        Output::Auto | Output::Stream => {}
    }
    if output.is_json() {
        return;
    }
    let failed: Vec<&RunResult> = results.iter().filter(|r| !r.ok).collect();
    let skipped = results.iter().filter(|r| r.ok && r.skipped.is_some()).count();
    for r in &failed {
        eprintln!("{} {}: {}", out::paint("✗", "31"), r.repo, r.outcome());
    }
    eprintln!(
        "{} ok, {} failed{} in {:.1}s",
        results.len() - failed.len() - skipped,
        failed.len(),
        if skipped > 0 { format!(", {skipped} cached") } else { String::new() },
        elapsed.as_secs_f64()
    );
}

/// Prints the outcome of a per-repo operation: JSON, the rest of the live lines, or a table (of failures only when `quiet`).
fn report_ops(results: &[OpResult], output: Output, quiet: bool) -> ExitCode {
    let failed = results.iter().filter(|r| !r.ok).count();
    if output.is_json() {
        out::print_json(output, results);
        return exit_code(failed == 0);
    }
    if out::is_live() {
        let width = results.iter().map(|r| r.repo.chars().count()).max().unwrap_or(0);
        results.iter().filter(|r| !r.is_shown).for_each(|r| r.print_line(width));
    } else {
        let rows: Vec<Vec<String>> = results
            .iter()
            .filter(|r| !quiet || !r.ok)
            .map(|r| vec![r.repo.clone(), if r.ok { "ok".into() } else { "FAILED".into() }, r.message.clone()])
            .collect();
        if !rows.is_empty() {
            print!("{}", out::table(&["REPO", "RESULT", "MESSAGE"], &rows));
        }
    }
    if failed > 0 {
        let names: Vec<&str> = results.iter().filter(|r| !r.ok).map(|r| r.repo.as_str()).collect();
        eprintln!("{failed} of {} repo(s) failed: {}", results.len(), names.join(", "));
    } else if quiet || out::is_live() {
        eprintln!("{} ok", results.len());
    }
    exit_code(results.iter().all(|r| r.ok))
}

fn print_status_summary(statuses: &[git::RepoStatus]) {
    let dirty = statuses.iter().filter(|s| s.dirty).count();
    let ahead = statuses.iter().filter(|s| s.ahead > 0).count();
    let behind = statuses.iter().filter(|s| s.behind > 0).count();
    let noun = if statuses.len() == 1 { "repo" } else { "repos" };
    eprintln!("{} {noun}: {dirty} dirty, {ahead} ahead, {behind} behind", statuses.len());
}

fn shell_init(shell: clap_complete::Shell) -> Result<&'static str> {
    use clap_complete::Shell;
    Ok(match shell {
        Shell::Bash | Shell::Zsh => "rcd() { local d; d=\"$(regatta path \"$@\")\" && cd \"$d\"; }\nalias rgt=regatta\n",
        Shell::Fish => "function rcd\n    set -l d (regatta path $argv); and cd $d\nend\nalias rgt regatta\n",
        Shell::PowerShell => "function rcd { Set-Location (regatta path @args) }\nSet-Alias rgt regatta\n",
        _ => bail!("shell-init supports bash, zsh, fish and powershell"),
    })
}
