//! Parallel execution across repos: generic per-repo operations, shell commands, hooks and task cache.

use crate::config::{HookKind, Remote, Workspace};
use crate::select::Selected;
use crate::{git, graph, out};
use anyhow::{bail, Result};
use rayon::prelude::*;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const CACHE_FILE: &str = "cache.json";

/// Maps `f` over `items` on a pool of `jobs` threads, keeping input order.
pub fn par_map<T: Sync, R: Send>(jobs: usize, items: &[T], f: impl Fn(&T) -> R + Sync + Send) -> Vec<R> {
    rayon::ThreadPoolBuilder::new()
        .num_threads(jobs.max(1))
        .build()
        .expect("cannot start thread pool")
        .install(|| items.par_iter().map(f).collect())
}

/// Outcome of one per-repo operation (sync, branch, commit, ...).
#[derive(Serialize, Clone, Debug)]
pub struct OpResult {
    pub repo: String,
    pub ok: bool,
    pub message: String,
    /// Already printed by `print_live`.
    #[serde(skip)]
    pub is_shown: bool,
}

impl OpResult {
    pub fn new(repo: &str, result: Result<String>) -> Self {
        let (ok, message) = match result {
            Ok(message) => (true, message),
            Err(e) => (false, format!("{e:#}")),
        };
        OpResult { repo: repo.to_string(), ok, message, is_shown: false }
    }

    /// Prints the result right away when live output is on; names are padded to `width`.
    pub fn print_live(mut self, width: usize) -> Self {
        if out::is_live() {
            self.print_line(width);
            self.is_shown = true;
        }
        self
    }

    pub fn print_line(&self, width: usize) {
        let mark = if self.ok { out::paint("✓", "32") } else { out::paint("✗", "31") };
        let name = out::paint(&format!("{:width$}", self.repo), out::repo_color(&self.repo));
        let message = self.message.lines().collect::<Vec<_>>().join(&format!("\n{:1$}", "", width + 4));
        println!("{mark} {name}  {message}");
    }
}

/// Runs `f` for every selected repo in parallel, printing each result as it arrives when live output is on.
pub fn op_each(jobs: usize, selected: &[Selected], f: impl Fn(&Selected) -> Result<String> + Sync + Send) -> Vec<OpResult> {
    let width = name_width(selected);
    par_map(jobs, selected, |s| OpResult::new(&s.name, f(s)).print_live(width))
}

/// `op_each` for operations that may clone: a repo inside another repo's folder waits for the outer one,
/// because git only clones into an empty folder. Results keep the selection order.
pub fn op_each_outer_first(jobs: usize, selected: &[Selected], f: impl Fn(&Selected) -> Result<String> + Sync + Send) -> Vec<OpResult> {
    let width = name_width(selected);
    let depth_of = |s: &Selected| selected.iter().filter(|outer| s.dir != outer.dir && s.dir.starts_with(&outer.dir)).count();
    let mut levels: BTreeMap<usize, Vec<(usize, &Selected)>> = BTreeMap::new();
    for (i, s) in selected.iter().enumerate() {
        levels.entry(depth_of(s)).or_default().push((i, s));
    }
    let mut results: Vec<(usize, OpResult)> = Vec::new();
    for level in levels.values() {
        results.extend(par_map(jobs, level, |(i, s)| (*i, OpResult::new(&s.name, f(s)).print_live(width))));
    }
    results.sort_by_key(|(i, _)| *i);
    results.into_iter().map(|(_, result)| result).collect()
}

pub fn name_width(selected: &[Selected]) -> usize {
    selected.iter().map(|s| s.name.chars().count()).max().unwrap_or(0)
}

/// A shell invocation of `script`; `sh -c` (or `cmd /C` on Windows) unless `shell` names another program.
pub fn shell_command(shell: Option<&str>, script: &str) -> Command {
    let shell = shell.unwrap_or(if cfg!(windows) { "cmd" } else { "sh" });
    let program = shell.rsplit(['/', '\\']).next().unwrap_or(shell).trim_end_matches(".exe");
    let flag = match program {
        "cmd" => "/C",
        "pwsh" | "powershell" => "-Command",
        _ => "-c",
    };
    let mut command = Command::new(shell);
    command.arg(flag).arg(script);
    command
}

fn repo_env(ws: &Workspace, s: &Selected, command: &mut Command) {
    command
        .envs(&s.repo.env)
        .env("REGATTA_ROOT", &ws.root)
        .env("REGATTA_REPO", &s.name)
        .env("REGATTA_REPO_PATH", &s.dir);
}

/// Runs the repo's (or workspace's) hook of `kind`, if one is configured.
pub fn run_hook(ws: &Workspace, s: &Selected, kind: HookKind) -> Result<()> {
    let Some(script) = ws.hook(&s.name, kind) else { return Ok(()) };
    let mut command = shell_command(None, script);
    command.current_dir(&s.dir).stdin(Stdio::null());
    repo_env(ws, s, &mut command);
    let output = command.output()?;
    if !output.status.success() {
        bail!("{kind:?} hook failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

/// What to run in each repo.
pub struct Job {
    pub cmd: String,
    pub shell: Option<String>,
    pub env: BTreeMap<String, String>,
    /// Task name, when results should be cached per tree.
    pub cache_as: Option<String>,
}

/// What `run` prints while commands run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Show {
    Nothing,
    /// Output lines as they arrive, prefixed with the repo's name.
    Lines,
    /// One block per repo, as each repo finishes.
    Blocks,
    /// Like `Blocks`, for failed repos only.
    FailedBlocks,
}

pub struct RunOpts {
    pub jobs: usize,
    pub fail_fast: bool,
    pub timeout: Option<Duration>,
    pub show: Show,
    /// Run in dependency order; repos whose dependencies failed are skipped.
    pub ordered: bool,
    pub remote: Option<Remote>,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct RunResult {
    pub repo: String,
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub skipped: Option<String>,
    pub timed_out: bool,
    pub duration_ms: u128,
    pub stdout: String,
    pub stderr: String,
}

impl RunResult {
    fn skipped(repo: &str, ok: bool, reason: &str) -> Self {
        RunResult { repo: repo.into(), ok, skipped: Some(reason.into()), ..Default::default() }
    }

    /// How the command ended, in a few words.
    pub fn outcome(&self) -> String {
        match (&self.skipped, self.timed_out, self.exit_code) {
            (Some(reason), _, _) => format!("skipped: {reason}"),
            (None, true, _) => "timed out".into(),
            (None, false, Some(0)) => "ok".into(),
            (None, false, Some(code)) => format!("exit {code}"),
            (None, false, None) if !self.stderr.is_empty() => format!("failed: {}", self.stderr.trim()),
            (None, false, None) => "killed".into(),
        }
    }

    fn print_block(&self) {
        // ponytail: stdout then stderr, not interleaved as written; merge the two pipes if that matters.
        let body = out::indent(&self.stdout) + &out::indent(&self.stderr);
        print!("{}{body}", out::heading(&self.repo, &self.outcome()));
    }
}

/// Runs `job` in every selected repo and returns one result per repo, in selection order.
pub fn run(ws: &Workspace, selected: &[Selected], job: &Job, opts: &RunOpts) -> Result<Vec<RunResult>> {
    let names: Vec<String> = selected.iter().map(|s| s.name.clone()).collect();
    let levels = if opts.ordered { graph::topo_levels(&ws.config.repos, &names)? } else { vec![names] };
    let width = name_width(selected);
    let abort = AtomicBool::new(false);
    let cache = job.cache_as.as_ref().map(|_| load_cache(ws)).unwrap_or_default();
    let mut new_cache_keys = Vec::new();
    let mut failed: BTreeSet<String> = BTreeSet::new();
    let mut results: HashMap<String, RunResult> = HashMap::new();

    for level in levels {
        let items: Vec<&Selected> = selected.iter().filter(|s| level.contains(&s.name)).collect();
        let run_item = |s: &Selected| {
            if abort.load(Ordering::Relaxed) {
                return (RunResult::skipped(&s.name, false, "aborted after an earlier failure"), None);
            }
            if s.repo.depends_on.iter().any(|d| failed.contains(d)) {
                return (RunResult::skipped(&s.name, false, "a dependency failed"), None);
            }
            let cache_key = job.cache_as.as_ref().and_then(|task| {
                let tree_key = cache_key(&s.dir, &job.cmd)?;
                Some((format!("{task}\t{}", s.name), tree_key))
            });
            if let Some((slot, key)) = &cache_key {
                if cache.get(slot) == Some(key) {
                    return (RunResult::skipped(&s.name, true, "cached: tree unchanged since last success"), None);
                }
            }
            let result = run_one(ws, s, job, opts, width);
            if !result.ok && opts.fail_fast {
                abort.store(true, Ordering::Relaxed);
            }
            let key = cache_key.filter(|_| result.ok);
            (result, key)
        };
        let level_results = par_map(opts.jobs, &items, |s| {
            let (result, key) = run_item(s);
            if opts.show == Show::Blocks || (opts.show == Show::FailedBlocks && !result.ok) {
                result.print_block();
            }
            (result, key)
        });
        for (result, key) in level_results {
            if !result.ok {
                failed.insert(result.repo.clone());
            }
            new_cache_keys.extend(key);
            results.insert(result.repo.clone(), result);
        }
    }
    if !new_cache_keys.is_empty() {
        let mut cache = cache;
        cache.extend(new_cache_keys);
        save_cache(ws, &cache)?;
    }
    Ok(selected.iter().filter_map(|s| results.remove(&s.name)).collect())
}

fn run_one(ws: &Workspace, s: &Selected, job: &Job, opts: &RunOpts, width: usize) -> RunResult {
    let start = Instant::now();
    let mut command = match &opts.remote {
        Some(remote) => {
            let remote_dir = format!("{}/{}", remote.root.trim_end_matches('/'), s.repo.path);
            let cd_target = match remote_dir.strip_prefix("~/") {
                Some(rest) => format!("~/{}", shell_quote(rest)),
                None => shell_quote(&remote_dir),
            };
            let mut c = Command::new("ssh");
            c.arg(&remote.host).arg(format!("cd {cd_target} && {}", job.cmd)).current_dir(&ws.root);
            c
        }
        None => {
            if !s.dir.exists() {
                return RunResult::skipped(&s.name, false, "not cloned; run `regatta sync`");
            }
            let mut c = shell_command(job.shell.as_deref(), &job.cmd);
            c.current_dir(&s.dir);
            c
        }
    };
    repo_env(ws, s, &mut command);
    command.envs(&job.env).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    if opts.timeout.is_some() {
        // Own process group, so a timeout can kill the whole command tree.
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => return RunResult { repo: s.name.clone(), stderr: e.to_string(), ..Default::default() },
    };
    let prefix = (opts.show == Show::Lines).then(|| format!("{} |", out::paint(&format!("{:width$}", s.name), out::repo_color(&s.name))));
    let stdout_reader = child.stdout.take().map(|r| spawn_pump(r, prefix.clone(), false));
    let stderr_reader = child.stderr.take().map(|r| spawn_pump(r, prefix, true));
    let deadline = opts.timeout.map(|t| start + t);
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if deadline.is_some_and(|d| Instant::now() >= d) => {
                timed_out = true;
                kill_tree(&mut child);
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => break None,
        }
    };
    let stdout = stdout_reader.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr = stderr_reader.and_then(|h| h.join().ok()).unwrap_or_default();
    let exit_code = status.and_then(|s| s.code());
    RunResult {
        repo: s.name.clone(),
        ok: !timed_out && exit_code == Some(0),
        exit_code,
        skipped: None,
        timed_out,
        duration_ms: start.elapsed().as_millis(),
        stdout,
        stderr,
    }
}

fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    let _ = Command::new("kill").args(["-KILL", &format!("-{}", child.id())]).status();
    let _ = child.kill();
}

fn spawn_pump(reader: impl Read + Send + 'static, prefix: Option<String>, is_stderr: bool) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut collected = String::new();
        let mut buf = Vec::new();
        while reader.read_until(b'\n', &mut buf).unwrap_or(0) > 0 {
            let line = String::from_utf8_lossy(&buf);
            if let Some(prefix) = &prefix {
                let text = line.trim_end_matches(['\n', '\r']);
                if is_stderr { eprintln!("{prefix} {text}") } else { println!("{prefix} {text}") }
            }
            collected.push_str(&line);
            buf.clear();
        }
        collected
    })
}

/// Quotes `text` for a POSIX shell.
pub fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

// ponytail: the cache key is HEAD's tree + the command; dirty trees and env changes are never cached.
fn cache_key(dir: &Path, cmd: &str) -> Option<String> {
    if !git::is_clean(dir) {
        return None;
    }
    let tree = git::git(dir, &["rev-parse", "HEAD^{tree}"]).ok()?;
    Some(format!("{tree} {cmd}"))
}

fn load_cache(ws: &Workspace) -> HashMap<String, String> {
    std::fs::read_to_string(ws.state_dir().join(CACHE_FILE))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_cache(ws: &Workspace, cache: &HashMap<String, String>) -> Result<()> {
    std::fs::create_dir_all(ws.state_dir())?;
    std::fs::write(ws.state_dir().join(CACHE_FILE), serde_json::to_string_pretty(cache)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn quotes_for_posix_shell() {
        assert_eq!(super::shell_quote("it's"), r"'it'\''s'");
    }
}
