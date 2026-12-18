//! MCP server over stdio (newline-delimited JSON-RPC 2.0) exposing workspace operations as typed tools.

use crate::config::Workspace;
use crate::exec::{self, Job, RunOpts, Show};
use crate::select::{self, Selection};
use crate::{branch, feature, forge, graph, grep, lock, out, workspace};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::Path;
use std::time::Duration;

const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";

/// Serves MCP requests from stdin until it closes. Each call reloads the workspace found from `start`.
pub fn serve(start: &Path, jobs: Option<usize>) -> Result<()> {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            // Notifications have no id and get no reply.
            Ok(msg) => msg.get("id").cloned().map(|id| respond(id, &msg, start, jobs)),
            Err(e) => Some(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": format!("parse error: {e}")}})),
        };
        if let Some(reply) = reply {
            writeln!(stdout, "{reply}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

fn respond(id: Value, msg: &Value, start: &Path, jobs: Option<usize>) -> Value {
    let method = msg.get("method").and_then(Value::as_str).unwrap_or_default();
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => {
            let version = params.get("protocolVersion").and_then(Value::as_str).unwrap_or(DEFAULT_PROTOCOL_VERSION);
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "regatta", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "regatta manages a workspace of many git repos. Every tool accepts the selection arguments (repos, tags, dirty, on_branch, affected_since, campaign) to pick repos; results are JSON with schema_version."
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match call(start, jobs, name, &args) {
                Ok(data) => json!({"content": [{"type": "text", "text": out::envelope(&data).to_string()}], "isError": false}),
                Err(e) => json!({"content": [{"type": "text", "text": format!("{e:#}")}], "isError": true}),
            }
        }
        _ => return json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("method not found: {method}")}}),
    };
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn tool(name: &str, description: &str, props: Value, required: &[&str]) -> Value {
    let mut properties = json!({
        "repos": {"type": "array", "items": {"type": "string"}, "description": "Repo names or globs; default all"},
        "tags": {"type": "string", "description": "Tag expression, e.g. `svc && !legacy`"},
        "dirty": {"type": "boolean", "description": "Only repos with uncommitted changes"},
        "on_branch": {"type": "string", "description": "Only repos on this branch"},
        "affected_since": {"type": "string", "description": "Only repos changed since this ref, plus their dependents"},
        "campaign": {"type": "string", "description": "Only the repos of this campaign"}
    });
    properties.as_object_mut().expect("object").extend(props.as_object().cloned().unwrap_or_default());
    json!({"name": name, "description": description, "inputSchema": {"type": "object", "properties": properties, "required": required}})
}

fn tools() -> Vec<Value> {
    let none = json!({});
    vec![
        tool("list_repos", "List repos with absolute paths, tags and dependencies.", none.clone(), &[]),
        tool("status", "Branch, upstream ahead/behind and local changes per repo.", none.clone(), &[]),
        tool(
            "exec",
            "Run a shell command in each repo (in its folder). Returns exit code, stdout and stderr per repo.",
            json!({"command": {"type": "string"}, "timeout_secs": {"type": "integer"}, "ordered": {"type": "boolean", "description": "Run in dependency order"}}),
            &["command"],
        ),
        tool(
            "run_task",
            "Run a named task from regatta.toml in dependency order.",
            json!({"task": {"type": "string"}, "timeout_secs": {"type": "integer"}}),
            &["task"],
        ),
        tool(
            "grep",
            "Search tracked files of every repo. Returns repo, file, line and text per match.",
            json!({"pattern": {"type": "string"}, "ignore_case": {"type": "boolean"}, "fixed": {"type": "boolean", "description": "Pattern is a literal string"}}),
            &["pattern"],
        ),
        tool("branch_new", "Create a branch in each repo and switch to it.", json!({"name": {"type": "string"}, "from": {"type": "string"}}), &["name"]),
        tool("commit", "Commit in every repo that has changes.", json!({"message": {"type": "string"}, "all": {"type": "boolean", "description": "Stage all changes first"}}), &["message"]),
        tool("push", "Push the current branch of each repo and set its upstream.", none.clone(), &[]),
        tool(
            "feature_new",
            "Create one git worktree per repo on a new branch under .features/<name>/ and return their paths; work there without touching the main checkouts.",
            json!({"name": {"type": "string"}, "from": {"type": "string"}}),
            &["name"],
        ),
        tool("graph", "Dependency levels: repos in a level depend only on earlier levels.", none.clone(), &[]),
        tool("lock", "Record each repo's HEAD commit in regatta.lock.", none.clone(), &[]),
        tool("lock_diff", "Compare each repo's HEAD with regatta.lock.", none.clone(), &[]),
        tool("pr_status", "PR/MR, review and CI state per repo (GitHub or GitLab) for the current (or given) branch.", json!({"branch": {"type": "string"}}), &[]),
    ]
}

fn call(start: &Path, jobs: Option<usize>, name: &str, args: &Value) -> Result<Value> {
    // These read or save workspace state, which needs a config to belong to.
    let needs_config = matches!(name, "run_task" | "feature_new" | "lock" | "lock_diff");
    let ws = if needs_config { workspace::open_configured(&Workspace::require_root(start)?)? } else { workspace::open(start, true)? };
    let jobs = ws.jobs(jobs);
    let selection: Selection = serde_json::from_value(args.clone()).context("invalid selection arguments")?;
    let selected = select::select(&ws, &selection, jobs)?;
    let text = |key: &str| args.get(key).and_then(Value::as_str);
    let required = |key: &str| text(key).with_context(|| format!("missing string argument `{key}`"));
    let flag = |key: &str| args.get(key).and_then(Value::as_bool).unwrap_or(false);
    let run_opts = |ordered: bool| RunOpts {
        jobs,
        fail_fast: false,
        timeout: args.get("timeout_secs").and_then(Value::as_u64).map(Duration::from_secs),
        show: Show::Nothing,
        ordered,
        remote: None,
    };
    Ok(match name {
        "list_repos" => json!(workspace::list(&selected, jobs)),
        "status" => json!(workspace::status(&selected, jobs)),
        "exec" => {
            let job = Job { cmd: required("command")?.to_string(), shell: None, env: Default::default(), cache_as: None };
            json!(exec::run(&ws, &selected, &job, &run_opts(flag("ordered")))?)
        }
        "run_task" => {
            let task_name = required("task")?;
            let task = ws.config.tasks.get(task_name).with_context(|| format!("no task `{task_name}`"))?;
            let job = Job { cmd: task.cmd.clone(), shell: task.shell.clone(), env: task.env.clone(), cache_as: task.cache.then(|| task_name.to_string()) };
            json!(exec::run(&ws, &selected, &job, &run_opts(true))?)
        }
        "grep" => {
            let opts = grep::GrepOpts { ignore_case: flag("ignore_case"), fixed: flag("fixed") };
            json!(grep::grep(&selected, required("pattern")?, &opts, jobs)?)
        }
        "branch_new" => json!(branch::create(&selected, required("name")?, text("from"), jobs)),
        "commit" => json!(branch::commit(&selected, required("message")?, flag("all"), jobs)),
        "push" => json!(branch::push(&ws, &selected, false, jobs)),
        "feature_new" => json!(feature::create(&ws, &selected, required("name")?, text("from"), jobs)?),
        "graph" => json!(graph::topo_levels(&ws.config.repos, &selected.iter().map(|s| s.name.clone()).collect::<Vec<_>>())?),
        "lock" => json!(lock::write(&ws, &selected, jobs)?),
        "lock_diff" => json!(lock::diff(&ws, &selected, jobs)?),
        "pr_status" => json!(forge::board(&ws, &selected, text("branch"), jobs)),
        _ => anyhow::bail!("unknown tool `{name}`"),
    })
}
