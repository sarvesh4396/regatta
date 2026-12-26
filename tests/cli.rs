//! End-to-end tests: a workspace of local repos cloned from local bare remotes, so nothing touches the network.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
}

const REPOS: [(&str, &str, &str); 3] = [("lib", "core", ""), ("api", "svc", "lib"), ("web", "svc,front", "api")];

impl Fixture {
    /// Bare remotes for lib ← api ← web, each with one commit on `main`, and a workspace config pointing at them.
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::write(root.join("gitconfig"), "[user]\n\tname = Test\n\temail = test@example.com\n[init]\n\tdefaultBranch = main\n").unwrap();
        let fx = Fixture { ws: root.join("ws"), root, _tmp: tmp };
        std::fs::create_dir_all(&fx.ws).unwrap();
        let mut config = String::from("[hooks]\npost_clone = \"touch ../$REGATTA_REPO.cloned\"\npre_push = \"echo $REGATTA_REPO >> ../pushed.log\"\n\n[task.order]\ncmd = \"echo $REGATTA_REPO >> ../order.log\"\n\n");
        for (name, tags, dep) in REPOS {
            let remote = fx.root.join(format!("remotes/{name}.git"));
            fx.git(&fx.root, &["init", "--quiet", "--bare", "-b", "main", remote.to_str().unwrap()]);
            let seed = fx.root.join(format!("seed/{name}"));
            fx.git(&fx.root, &["clone", "--quiet", remote.to_str().unwrap(), seed.to_str().unwrap()]);
            std::fs::write(seed.join("README.md"), format!("# {name}\nneedle in {name}\n")).unwrap();
            fx.git(&seed, &["add", "."]);
            fx.git(&seed, &["commit", "--quiet", "-m", "init"]);
            fx.git(&seed, &["push", "--quiet", "origin", "main"]);
            let tags: Vec<String> = tags.split(',').map(|t| format!("\"{t}\"")).collect();
            let deps = if dep.is_empty() { String::new() } else { format!("depends_on = [\"{dep}\"]\n") };
            config.push_str(&format!(
                "[repo.{name}]\npath = \"{name}\"\nurl = \"{}\"\ntags = [{}]\n{deps}\n",
                remote.to_str().unwrap().replace('\\', "/"),
                tags.join(", ")
            ));
        }
        std::fs::write(fx.ws.join("regatta.toml"), config).unwrap();
        fx
    }

    fn env(&self, cmd: &mut Command) {
        // A fake `gh` in bin/ (when a test writes one) shadows the real one.
        let path = format!("{}:{}", self.root.join("bin").display(), std::env::var("PATH").unwrap_or_default());
        cmd.env("PATH", path).env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("NO_COLOR", "1");
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let mut cmd = Command::new("git");
        cmd.args(args).current_dir(dir);
        self.env(&mut cmd);
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn regatta_in(&self, dir: &Path, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_regatta"));
        cmd.args(args).current_dir(dir);
        self.env(&mut cmd);
        cmd.output().unwrap()
    }

    /// Runs regatta in the workspace and asserts success.
    fn ok(&self, args: &[&str]) -> String {
        let out = self.regatta_in(&self.ws, args);
        assert!(out.status.success(), "regatta {args:?} failed:\n{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    /// Runs regatta with `--json` and returns the envelope's `data`.
    fn json(&self, args: &[&str]) -> Vec<Value> {
        let args = [&["--json"], args].concat();
        let text = self.ok(&args);
        let doc: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("bad json from {args:?}: {e}\n{text}"));
        assert_eq!(doc["schema_version"], 1);
        doc["data"].as_array().unwrap().clone()
    }

    fn names(rows: &[Value], key: &str) -> Vec<String> {
        rows.iter().map(|r| r[key].as_str().unwrap().to_string()).collect()
    }
}

#[test]
fn stage1_sync_status_filters_exec_run() {
    let fx = Fixture::new();
    let synced = fx.json(&["sync"]);
    assert!(synced.iter().all(|r| r["ok"] == true && r["message"] == "cloned"), "{synced:?}");

    let status = fx.json(&["status"]);
    assert_eq!(Fixture::names(&status, "repo"), ["api", "lib", "web"]);
    assert!(status.iter().all(|s| s["branch"] == "main" && s["dirty"] == false));

    // Tag expressions and path globs.
    assert_eq!(Fixture::names(&fx.json(&["list", "-t", "svc && !front"]), "name"), ["api"]);
    assert_eq!(Fixture::names(&fx.json(&["list", "-t", "core,front"]), "name"), ["lib", "web"]);
    assert_eq!(Fixture::names(&fx.json(&["list", "--path", "w*"]), "name"), ["web"]);

    // exec + state filters.
    let ran = fx.json(&["exec", "-r", "api", "--", "touch", "new.txt"]);
    assert_eq!(ran[0]["ok"], true);
    assert_eq!(Fixture::names(&fx.json(&["status", "--dirty"]), "repo"), ["api"]);
    assert_eq!(Fixture::names(&fx.json(&["list", "--stale", "1d"]), "name"), Vec::<String>::new());

    // Failures give a non-zero exit and keep going by default.
    let out = fx.regatta_in(&fx.ws, &["exec", "--json", "--", "test", "-f", "new.txt"]);
    assert!(!out.status.success());
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let oks: Vec<bool> = doc["data"].as_array().unwrap().iter().map(|r| r["ok"].as_bool().unwrap()).collect();
    assert_eq!(oks, [true, false, false]);

    // Timeouts kill the command.
    let out = fx.regatta_in(&fx.ws, &["exec", "-r", "lib", "--timeout", "1", "--json", "--", "sleep", "30"]);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["data"][0]["timed_out"], true);

    // Tasks run in dependency order even with many jobs.
    fx.ok(&["run", "order", "-j", "8", "-o", "table"]);
    let order = std::fs::read_to_string(fx.ws.join("order.log")).unwrap();
    assert_eq!(order.lines().collect::<Vec<_>>(), ["lib", "api", "web"]);

    // `path` fuzzy-finds a repo folder.
    assert!(fx.ok(&["path", "ap"]).trim().ends_with("api"));
}

#[test]
fn stage1_init_and_import() {
    let fx = Fixture::new();
    fx.ok(&["sync"]);
    // init in a fresh folder discovers the clones.
    let fresh = fx.root.join("fresh");
    std::fs::create_dir_all(&fresh).unwrap();
    for name in ["lib", "api"] {
        fx.git(&fresh, &["clone", "--quiet", fx.root.join(format!("remotes/{name}.git")).to_str().unwrap(), &format!("nested/{name}")]);
    }
    let out = fx.regatta_in(&fresh, &["init"]);
    assert!(out.status.success());
    let config = std::fs::read_to_string(fresh.join("regatta.toml")).unwrap();
    assert!(config.contains("[repo.api]") && config.contains("path = \"nested/lib\""), "{config}");

    // import a mani.yaml with a task.
    let mani = fx.root.join("mani");
    std::fs::create_dir_all(&mani).unwrap();
    std::fs::write(mani.join("mani.yaml"), "projects:\n  one:\n    url: x\n    tags: [a]\ntasks:\n  hello: echo hello\n").unwrap();
    let out = fx.regatta_in(&mani, &["import", "mani.yaml"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let config = std::fs::read_to_string(mani.join("regatta.toml")).unwrap();
    assert!(config.contains("[repo.one]") && config.contains("[task.hello]"), "{config}");
}

#[test]
fn stage2_branches_lock_graph_affected_hooks() {
    let fx = Fixture::new();
    fx.ok(&["sync"]);
    assert!(fx.ws.join("api.cloned").exists(), "post_clone hook ran");

    // Graph levels.
    let levels = fx.json(&["graph"]);
    assert_eq!(levels, [serde_json::json!(["lib"]), serde_json::json!(["api"]), serde_json::json!(["web"])]);

    // Lock the starting point.
    fx.ok(&["lock"]);
    assert!(fx.json(&["lock", "diff"]).iter().all(|d| d["state"] == "matches"));

    // One branch across two repos, commit, push.
    fx.ok(&["-r", "lib", "-r", "api", "branch", "new", "feat-x"]);
    assert_eq!(Fixture::names(&fx.json(&["status", "--on-branch", "feat-x"]), "repo"), ["api", "lib"]);
    std::fs::write(fx.ws.join("lib/lib.rs"), "pub fn x() {}\n").unwrap();
    let commits = fx.json(&["--on-branch", "feat-x", "commit", "-a", "-m", "add x"]);
    assert_eq!(commits[0]["message"], "nothing to commit");
    assert!(commits[1]["message"].as_str().unwrap().starts_with("committed"));
    fx.ok(&["--on-branch", "feat-x", "push"]);
    assert_eq!(fx.git(&fx.root.join("remotes/lib.git"), &["branch", "--list", "feat-x"]), "feat-x");
    let pushed = std::fs::read_to_string(fx.ws.join("pushed.log")).unwrap();
    assert_eq!(pushed.lines().count(), 2, "pre_push hook ran per repo");

    // Only lib changed since main, so lib and its dependents are affected.
    assert_eq!(Fixture::names(&fx.json(&["list", "--affected-since", "main"]), "name"), ["api", "lib", "web"]);
    assert_eq!(Fixture::names(&fx.json(&["-r", "web", "list", "--affected-since", "main"]), "name"), ["web"]);
    fx.ok(&["-r", "lib", "branch", "switch", "main"]);
    assert_eq!(Fixture::names(&fx.json(&["list", "--affected-since", "main"]), "name"), Vec::<String>::new());

    // Lock diff sees the new commit; restore puts every repo back.
    fx.ok(&["-r", "lib", "branch", "switch", "feat-x"]);
    let out = fx.regatta_in(&fx.ws, &["--json", "lock", "diff"]);
    assert!(!out.status.success(), "drift exits non-zero");
    let drift: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(drift["data"][1]["state"], "drifted: 1 ahead, 0 behind");
    fx.ok(&["lock", "restore"]);
    assert!(fx.json(&["lock", "diff"]).iter().all(|d| d["state"] == "matches"));
    assert_eq!(fx.git(&fx.ws.join("lib"), &["branch", "--show-current"]), "main");
}

#[test]
fn stage2_branch_model_and_campaigns() {
    let fx = Fixture::new();
    fx.ok(&["sync"]);
    // develop → staging → production on every remote.
    for name in ["lib", "api", "web"] {
        let dir = fx.ws.join(name);
        for b in ["develop", "staging", "production"] {
            fx.git(&dir, &["push", "--quiet", "origin", &format!("main:refs/heads/{b}")]);
        }
        fx.git(&dir, &["fetch", "--quiet"]);
    }
    let mut config = std::fs::read_to_string(fx.ws.join("regatta.toml")).unwrap();
    config = format!("[branches]\nmain = \"develop\"\nperennial = [\"develop\", \"staging\", \"production\"]\npromote = [\"develop\", \"staging\", \"production\"]\n\n{config}");
    std::fs::write(fx.ws.join("regatta.toml"), config).unwrap();

    // hack starts from origin/develop; ship merges back and deletes the branch.
    fx.ok(&["-r", "api", "hack", "feat-y"]);
    std::fs::write(fx.ws.join("api/y.txt"), "y\n").unwrap();
    fx.ok(&["-r", "api", "commit", "-a", "-m", "add y"]);
    // A new commit on develop elsewhere; sync --update rebases the feature branch onto it.
    let other = fx.root.join("other-api");
    fx.git(&fx.root, &["clone", "--quiet", "-b", "develop", fx.root.join("remotes/api.git").to_str().unwrap(), other.to_str().unwrap()]);
    std::fs::write(other.join("z.txt"), "z\n").unwrap();
    fx.git(&other, &["add", "."]);
    fx.git(&other, &["commit", "--quiet", "-m", "add z"]);
    fx.git(&other, &["push", "--quiet", "origin", "develop"]);
    let synced = fx.json(&["-r", "api", "sync", "--update"]);
    assert!(synced[0]["message"].as_str().unwrap().contains("rebased onto origin/develop"), "{synced:?}");
    assert!(fx.ws.join("api/z.txt").exists());
    let shipped = fx.json(&["-r", "api", "ship"]);
    assert_eq!(shipped[0]["message"], "shipped feat-y into develop");
    assert_eq!(fx.git(&fx.root.join("remotes/api.git"), &["log", "-1", "--format=%s", "develop"]), "Merge branch 'feat-y' into develop");

    // promote --ff moves develop into staging on the remote.
    let promoted = fx.json(&["-r", "api", "promote", "staging", "--ff"]);
    assert_eq!(promoted[0]["message"], "fast-forwarded staging to develop");
    let remote = fx.root.join("remotes/api.git");
    assert_eq!(fx.git(&remote, &["rev-parse", "staging"]), fx.git(&remote, &["rev-parse", "develop"]));

    // A hotfix on production that never reached staging shows up as drift.
    let lib = fx.ws.join("lib");
    fx.git(&lib, &["switch", "--quiet", "-c", "hotfix", "origin/production"]);
    std::fs::write(lib.join("fix.txt"), "fix\n").unwrap();
    fx.git(&lib, &["add", "."]);
    fx.git(&lib, &["commit", "--quiet", "-m", "hotfix"]);
    fx.git(&lib, &["push", "--quiet", "origin", "hotfix:production"]);
    let out = fx.regatta_in(&fx.ws, &["--json", "drift", "--fetch"]);
    assert!(!out.status.success());
    let drift: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(drift["data"], serde_json::json!([{"repo": "lib", "branch": "production", "missing_from": "staging", "commits": 1}]));

    // Campaign: only repos whose files match, then --campaign selects them.
    let made = fx.json(&["campaign", "new", "bump", "--grep", "needle in (lib|web)"]);
    assert_eq!(Fixture::names(&made, "repo"), ["lib", "web"]);
    assert_eq!(Fixture::names(&fx.json(&["--campaign", "bump", "status"]), "repo"), ["lib", "web"]);
    assert!(fx.json(&["--campaign", "bump", "status"]).iter().all(|s| s["branch"] == "bump"));

    // propose --dry-run pushes nothing and describes the gh calls, cross-linking both PRs.
    let proposed = fx.json(&["--campaign", "bump", "--dry-run", "propose", "--title", "Bump"]);
    assert!(proposed.iter().all(|r| r["ok"] == true && r["message"].as_str().unwrap().starts_with("[dry-run] gh pr create")), "{proposed:?}");
    assert_eq!(fx.git(&fx.root.join("remotes/lib.git"), &["branch", "--list", "bump"]), "");
}

#[cfg(unix)]
#[test]
fn stage2_pr_board_and_mirror_with_fake_gh() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new();
    fx.ok(&["sync"]);
    let remotes = fx.root.join("remotes");
    let bin = fx.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = format!(
        r#"#!/bin/sh
case "$1 $2" in
  "repo list") echo '[{{"name":"lib","sshUrl":"{0}/lib.git","url":"https://gh/acme/lib","isFork":false,"parent":null}},{{"name":"api","sshUrl":"{0}/api.git","url":"https://gh/acme/api","isFork":true,"parent":{{"name":"api","owner":{{"login":"up"}}}}}}]' ;;
  "pr view") echo '{{"number":7,"url":"https://gh/pr/7","state":"OPEN","isDraft":false,"reviewDecision":"APPROVED","statusCheckRollup":[{{"__typename":"CheckRun","conclusion":"SUCCESS"}}]}}' ;;
  *) echo "unexpected gh $*" >&2; exit 1 ;;
esac
"#,
        remotes.display()
    );
    std::fs::write(bin.join("gh"), script).unwrap();
    std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755)).unwrap();

    let board = fx.json(&["-r", "api", "pr", "status"]);
    assert_eq!(board[0]["number"], 7);
    assert_eq!(board[0]["ci"], "passing");
    assert_eq!(board[0]["review"], "approved");
    assert_eq!(board[0]["forge"], "github");

    // Mirror: clone both, then a stray folder that's gone upstream is archived.
    let config = std::fs::read_to_string(fx.ws.join("regatta.toml")).unwrap();
    std::fs::write(fx.ws.join("regatta.toml"), format!("{config}\n[[mirror]]\nsource = \"github:acme\"\npath = \"mirror\"\nbare = true\npush_to = \"{}\"\n", fx.root.join("backup").display())).unwrap();
    std::fs::create_dir_all(fx.ws.join("mirror/old.git")).unwrap();
    std::fs::create_dir_all(fx.root.join("backup")).unwrap();
    for name in ["lib", "api"] {
        fx.git(&fx.root, &["init", "--quiet", "--bare", fx.root.join(format!("backup/{name}.git")).to_str().unwrap()]);
    }
    let mirrored = fx.json(&["mirror", "--push"]);
    let messages: Vec<&str> = mirrored.iter().map(|r| r["message"].as_str().unwrap()).collect();
    assert!(messages[0].starts_with("cloned; pushed to") && messages[1].starts_with("cloned; pushed to"), "{messages:?}");
    assert!(messages[2].starts_with("gone upstream; archived"), "{messages:?}");
    assert!(fx.ws.join("mirror/lib.git/HEAD").exists());
    assert!(fx.ws.join(".archive/mirror/old.git").exists());
    let backup_head = fx.git(&fx.root.join("backup/lib.git"), &["rev-parse", "main"]);
    assert_eq!(backup_head, fx.git(&fx.root.join("remotes/lib.git"), &["rev-parse", "main"]));
}

fn write_script(fx: &Fixture, name: &str, body: &str) {
    let bin = fx.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join(name), body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn stage3_grep_features_cache() {
    let fx = Fixture::new();
    fx.ok(&["sync"]);

    let matches = fx.json(&["grep", "needle in (api|web)"]);
    assert_eq!(matches.len(), 2);
    assert_eq!((matches[0]["repo"].as_str(), matches[0]["file"].as_str(), matches[0]["line"].as_u64()), (Some("api"), Some("README.md"), Some(2)));
    assert!(!fx.regatta_in(&fx.ws, &["grep", "no-such-text"]).status.success());

    // Feature worktrees form their own workspace.
    let made = fx.json(&["-t", "svc", "feature", "new", "agent-1"]);
    assert_eq!(Fixture::names(&made, "repo"), ["api", "web"]);
    let feature_dir = fx.ws.join(".features/agent-1");
    let out = fx.regatta_in(&feature_dir.join("api"), &["--json", "status"]);
    let status: Value = serde_json::from_slice(&out.stdout).unwrap();
    let repos: Vec<(&str, &str)> = status["data"].as_array().unwrap().iter().map(|s| (s["repo"].as_str().unwrap(), s["branch"].as_str().unwrap())).collect();
    assert_eq!(repos, [("api", "agent-1"), ("web", "agent-1")]);
    assert_eq!(fx.git(&fx.ws.join("api"), &["branch", "--show-current"]), "main", "main checkout untouched");
    assert_eq!(fx.json(&["feature", "list"]), [serde_json::json!("agent-1")]);
    fx.ok(&["feature", "rm", "agent-1"]);
    assert!(!feature_dir.exists());
    assert_eq!(fx.git(&fx.ws.join("api"), &["branch", "--list", "agent-1"]), "agent-1", "branch kept");

    // Cached tasks skip repos whose tree hasn't changed.
    let config = std::fs::read_to_string(fx.ws.join("regatta.toml")).unwrap();
    std::fs::write(fx.ws.join("regatta.toml"), format!("[task.count]\ncmd = \"echo x >> ../$REGATTA_REPO.count\"\ncache = true\n\n{config}")).unwrap();
    fx.ok(&["run", "count"]);
    let second = fx.json(&["run", "count"]);
    assert!(second.iter().all(|r| r["skipped"].as_str().unwrap_or_default().starts_with("cached")), "{second:?}");
    std::fs::write(fx.ws.join("lib/new.rs"), "\n").unwrap();
    fx.git(&fx.ws.join("lib"), &["add", "."]);
    fx.git(&fx.ws.join("lib"), &["commit", "--quiet", "-m", "change"]);
    let third = fx.json(&["run", "count"]);
    let ran: Vec<&str> = third.iter().filter(|r| r["skipped"].is_null()).map(|r| r["repo"].as_str().unwrap()).collect();
    assert_eq!(ran, ["lib"]);
    assert_eq!(std::fs::read_to_string(fx.ws.join("lib.count")).unwrap().lines().count(), 2);
    assert_eq!(std::fs::read_to_string(fx.ws.join("api.count")).unwrap().lines().count(), 1);
}

#[test]
fn stage3_mcp_server() {
    use std::io::Write;
    let fx = Fixture::new();
    fx.ok(&["sync"]);
    let requests = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"status","arguments":{"tags":"svc"}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"exec","arguments":{"command":"echo hi","repos":["lib"]}}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"nope","arguments":{}}}"#,
        r#"{"jsonrpc":"2.0","id":6,"method":"bogus"}"#,
    ];
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_regatta"));
    cmd.args(["serve", "--mcp"]).current_dir(&fx.ws).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped());
    fx.env(&mut cmd);
    let mut child = cmd.spawn().unwrap();
    child.stdin.take().unwrap().write_all((requests.join("\n") + "\n").as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    let replies: Vec<Value> = String::from_utf8_lossy(&out.stdout).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(replies.len(), 6, "no reply to the notification");
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "regatta");
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
    let tool_names: Vec<&str> = replies[1]["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(tool_names.contains(&"feature_new") && tool_names.contains(&"grep"));
    let payload = |reply: &Value| -> Value { serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap() };
    let status = payload(&replies[2]);
    assert_eq!(Fixture::names(status["data"].as_array().unwrap(), "repo"), ["api", "web"]);
    let exec = payload(&replies[3]);
    assert_eq!(exec["data"][0]["stdout"], "hi\n");
    assert_eq!(replies[4]["result"]["isError"], true);
    assert_eq!(replies[5]["error"]["code"], -32601);
}

#[cfg(unix)]
#[test]
fn stage3_plugins_and_remote_targets() {
    let fx = Fixture::new();
    fx.ok(&["sync"]);
    write_script(&fx, "regatta-hello", "#!/bin/sh\necho \"hello $1 from $REGATTA_ROOT\"\n");
    assert_eq!(fx.ok(&["hello", "world"]).trim(), format!("hello world from {}", fx.ws.display()));
    assert!(!fx.regatta_in(&fx.ws, &["no-such-plugin"]).status.success());

    // A fake ssh runs the remote command locally, so the remote root can be the workspace itself.
    write_script(&fx, "ssh", "#!/bin/sh\nshift\nexec sh -c \"$1\"\n");
    let config = std::fs::read_to_string(fx.ws.join("regatta.toml")).unwrap();
    std::fs::write(fx.ws.join("regatta.toml"), format!("{config}\n[remote.box]\nhost = \"box\"\nroot = \"{}\"\n", fx.ws.display())).unwrap();
    let ran = fx.json(&["-r", "web", "exec", "--remote", "box", "--", "basename", "$(pwd)"]);
    assert_eq!(ran[0]["stdout"], "web\n");
}

#[cfg(unix)]
#[test]
fn stage2_gitlab_with_fake_glab() {
    let fx = Fixture::new();
    fx.ok(&["sync"]);
    let remotes = fx.root.join("remotes");
    // Shapes taken from a real GitLab CE: `glab api --paginate --output ndjson` and `glab mr view --output json`.
    write_script(
        &fx,
        "glab",
        &format!(
            r#"#!/bin/sh
case "$1 $2" in
  "api groups/acme/projects?per_page=100&include_subgroups=true")
    [ "$GITLAB_HOST" = "gl.example" ] || {{ echo "GITLAB_HOST not set" >&2; exit 1; }}
    echo '{{"path":"lib","ssh_url_to_repo":"{0}/lib.git","http_url_to_repo":"{0}/lib.git","forked_from_project":null}}'
    echo '{{"path":"api-deletion_scheduled-4","ssh_url_to_repo":"x","http_url_to_repo":"x","marked_for_deletion_on":"2026-12-14"}}' ;;
  "mr view") echo '{{"iid":3,"web_url":"https://gl/mr/3","state":"opened","draft":true,"detailed_merge_status":"not_approved","head_pipeline":{{"status":"running"}}}}' ;;
  *) echo "unexpected glab $*" >&2; exit 1 ;;
esac
"#,
            remotes.display()
        ),
    );
    let config = std::fs::read_to_string(fx.ws.join("regatta.toml")).unwrap();
    let mirror = "[[mirror]]\nsource = \"gitlab:acme\"\nhost = \"gl.example\"\nprotocol = \"https\"\npath = \"gl\"\n";
    std::fs::write(fx.ws.join("regatta.toml"), format!("[workspace]\nforge = \"gitlab\"\n\n{config}\n{mirror}")).unwrap();

    let mirrored = fx.json(&["mirror"]);
    assert_eq!(Fixture::names(&mirrored, "repo"), ["lib"], "projects pending deletion are skipped");
    assert!(fx.ws.join("gl/lib/README.md").exists());

    let board = fx.json(&["-r", "api", "pr", "status"]);
    assert_eq!((board[0]["forge"].as_str(), board[0]["number"].as_u64()), (Some("gitlab"), Some(3)));
    assert_eq!((board[0]["ci"].as_str(), board[0]["review"].as_str(), board[0]["draft"].as_bool()), (Some("pending"), Some("not_approved"), Some(true)));

    fx.ok(&["-r", "api", "branch", "new", "feat"]);
    let proposed = fx.json(&["-r", "api", "--dry-run", "propose", "--title", "T"]);
    assert!(proposed[0]["message"].as_str().unwrap().starts_with("[dry-run] glab mr create"), "{proposed:?}");
}

/// Everything in `dir` except repos, to prove that a command left nothing behind.
fn loose_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| !e.path().join(".git").exists())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    names
}

#[test]
fn works_without_a_config() {
    let fx = Fixture::new();
    let plain = fx.root.join("plain");
    std::fs::create_dir_all(plain.join("group")).unwrap();
    for (name, dest) in [("lib", "lib"), ("api", "group/api"), ("web", "group/lib")] {
        fx.git(&plain, &["clone", "--quiet", fx.root.join(format!("remotes/{name}.git")).to_str().unwrap(), dest]);
    }
    let json = |dir: &Path, args: &[&str]| -> Vec<Value> {
        let out = fx.regatta_in(dir, &[&["--json"], args].concat());
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{args:?}: {e} {}", String::from_utf8_lossy(&out.stderr)));
        doc["data"].as_array().unwrap().clone()
    };

    // A folder of clones: every repo, with a path-based name where two folders share one.
    assert_eq!(Fixture::names(&json(&plain, &["status"]), "repo"), ["api", "group-lib", "lib"]);
    assert!(json(&plain, &["list"]).iter().all(|r| r["url"].as_str().unwrap().contains("/remotes/")));
    let note = String::from_utf8(fx.regatta_in(&plain, &["status"]).stderr).unwrap();
    assert!(note.contains("no regatta.toml; using 3 repos found in"), "{note}");
    assert!(json(&plain, &["pull"]).iter().all(|r| r["message"] == "fetched"));

    // Inside one repo, even in a subfolder: just that repo.
    std::fs::create_dir_all(plain.join("lib/src")).unwrap();
    assert_eq!(Fixture::names(&json(&plain.join("lib/src"), &["status"]), "repo"), ["lib"]);

    // Commands that need a config say how to get one, and nothing was written along the way.
    let out = fx.regatta_in(&plain, &["lock"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("regatta init"));
    assert_eq!(loose_files(&plain), ["group"]);
    assert!(loose_files(&plain.join("group")).is_empty());

    let empty = fx.root.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let out = fx.regatta_in(&empty, &["status"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("no git repos"));

    // MCP keeps stdout pure JSON there too.
    use std::io::Write;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_regatta"));
    cmd.args(["serve", "--mcp"]).current_dir(&plain).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped());
    fx.env(&mut cmd);
    let mut child = cmd.spawn().unwrap();
    let request = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"status","arguments":{}}}"#;
    child.stdin.take().unwrap().write_all(format!("{request}\n").as_bytes()).unwrap();
    let reply: Value = serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap();
    assert_eq!(reply["result"]["isError"], false);
}

#[test]
fn discover_setting_and_strict_keys() {
    let fx = Fixture::new();
    fx.ok(&["sync"]);
    fx.git(&fx.ws, &["clone", "--quiet", fx.root.join("remotes/lib.git").to_str().unwrap(), "extra"]);
    assert_eq!(Fixture::names(&fx.json(&["status"]), "repo"), ["api", "lib", "web"]);
    let config = std::fs::read_to_string(fx.ws.join("regatta.toml")).unwrap();
    std::fs::write(fx.ws.join("regatta.toml"), format!("[workspace]\ndiscover = true\n\n{config}")).unwrap();
    assert_eq!(Fixture::names(&fx.json(&["status"]), "repo"), ["api", "extra", "lib", "web"]);

    std::fs::write(fx.ws.join("regatta.toml"), format!("[workspace]\ndiscovr = true\n\n{config}")).unwrap();
    let out = fx.regatta_in(&fx.ws, &["status"]);
    let error = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(!out.status.success() && error.contains("discovr") && error.contains("line 2"), "{error}");
}

#[test]
fn verbose_and_quiet() {
    let fx = Fixture::new();
    fx.ok(&["sync"]);
    std::fs::write(fx.ws.join("api/new.txt"), "x\n").unwrap();
    fx.git(&fx.ws.join("web"), &["commit", "--quiet", "--allow-empty", "-m", "local work"]);

    let verbose = fx.ok(&["status", "-v"]);
    assert!(verbose.contains("── api ── main, up to date, ?1\n  ?? new.txt\n"), "{verbose}");
    assert!(verbose.contains("── web ── main, ↑1, clean\n  unpushed:\n") && verbose.contains(" local work\n"), "{verbose}");
    assert!(verbose.contains("── lib ── main, up to date, clean\n"), "{verbose}");

    let quiet = fx.ok(&["-q", "status"]);
    assert!(quiet.contains("api") && quiet.contains("web") && !quiet.contains("lib"), "{quiet}");
    assert!(!fx.regatta_in(&fx.ws, &["-v", "-q", "status"]).status.success());

    // One unbroken block per repo, however the commands overlap.
    let blocks = fx.ok(&["exec", "-v", "-j", "3", "--", "echo one; sleep 0.1; echo two"]);
    for name in ["api", "lib", "web"] {
        assert!(blocks.contains(&format!("── {name} ── ok\n  one\n  two\n")), "{blocks}");
    }
    let failures = fx.regatta_in(&fx.ws, &["exec", "-q", "--", "echo ran; test $REGATTA_REPO != lib"]);
    assert_eq!(String::from_utf8(failures.stdout).unwrap(), "── lib ── exit 1\n  ran\n");
    assert_eq!(fx.ok(&["-q", "-r", "lib", "sync"]), "");
}

#[test]
fn sync_fast_forwards_every_branch_it_safely_can() {
    let fx = Fixture::new();
    fx.ok(&["sync"]);
    let (lib, other) = (fx.ws.join("lib"), fx.root.join("seed/lib"));
    let advance = |branch: &str| {
        fx.git(&other, &["commit", "--quiet", "--allow-empty", "-m", "upstream work"]);
        fx.git(&other, &["push", "--quiet", "origin", &format!("HEAD:{branch}")]);
    };
    fx.git(&lib, &["switch", "--quiet", "-c", "feat"]);
    fx.git(&lib, &["push", "--quiet", "-u", "origin", "feat"]);
    advance("main");
    advance("feat");
    assert_eq!(fx.json(&["-r", "lib", "sync"])[0]["message"], "fetched; fast-forwarded main; fast-forwarded feat");
    for branch in ["main", "feat"] {
        assert_eq!(fx.git(&lib, &["rev-parse", branch]), fx.git(&lib, &["rev-parse", &format!("origin/{branch}")]));
    }

    // Uncommitted changes and diverged branches are reported, not touched.
    advance("feat");
    std::fs::write(lib.join("wip.txt"), "wip\n").unwrap();
    assert!(fx.json(&["-r", "lib", "sync"])[0]["message"].as_str().unwrap().contains("uncommitted changes"));
    std::fs::remove_file(lib.join("wip.txt")).unwrap();
    fx.git(&lib, &["commit", "--quiet", "--allow-empty", "-m", "local"]);
    assert!(fx.json(&["-r", "lib", "sync"])[0]["message"].as_str().unwrap().contains("feat has diverged"));
}

/// Commits `text` to `file` on `branch` of a bare remote, through a throwaway clone.
fn commit_upstream(fx: &Fixture, repo: &str, branch: &str, file: &str, text: &str) {
    let clone = fx.root.join(format!("tmp-{repo}"));
    let _ = std::fs::remove_dir_all(&clone);
    let remote = fx.root.join(format!("remotes/{repo}.git"));
    fx.git(&fx.root, &["clone", "--quiet", "-b", branch, remote.to_str().unwrap(), clone.to_str().unwrap()]);
    std::fs::write(clone.join(file), text).unwrap();
    fx.git(&clone, &["add", "."]);
    fx.git(&clone, &["commit", "--quiet", "-m", &format!("{file} on {branch}")]);
    fx.git(&clone, &["push", "--quiet", "origin", branch]);
}

#[test]
fn drift_fix_merges_back_without_a_checkout() {
    let fx = Fixture::new();
    fx.ok(&["sync"]);
    for name in ["lib", "api", "web"] {
        for branch in ["develop", "staging"] {
            fx.git(&fx.ws.join(name), &["push", "--quiet", "origin", &format!("main:refs/heads/{branch}")]);
        }
    }
    let tip = |repo: &str, branch: &str| fx.git(&fx.root.join(format!("remotes/{repo}.git")), &["rev-parse", branch]);
    let config = std::fs::read_to_string(fx.ws.join("regatta.toml")).unwrap();

    // Without a promote order nothing moves, even when perennial branches differ.
    std::fs::write(fx.ws.join("regatta.toml"), format!("[branches]\nperennial = [\"develop\", \"staging\", \"main\"]\n\n{config}")).unwrap();
    commit_upstream(&fx, "lib", "main", "hotfix.txt", "fix\n");
    let before = tip("lib", "develop");
    assert!(fx.json(&["drift", "--fix"]).iter().all(|r| r["message"].as_str().unwrap().contains("no promote order")));
    assert_eq!(tip("lib", "develop"), before);

    // lib: only main moved, so both earlier branches fast-forward. api: develop moved too, so it gets a merge.
    std::fs::write(fx.ws.join("regatta.toml"), format!("[branches]\npromote = [\"develop\", \"staging\", \"main\"]\n\n{config}")).unwrap();
    commit_upstream(&fx, "api", "main", "hotfix.txt", "fix\n");
    commit_upstream(&fx, "api", "develop", "work.txt", "work\n");
    // web: main and develop edit the same file, so develop can't be merged; staging alone could.
    commit_upstream(&fx, "web", "main", "README.md", "from main\n");
    commit_upstream(&fx, "web", "develop", "README.md", "from develop\n");
    let web_before = (tip("web", "develop"), tip("web", "staging"));
    std::fs::write(fx.ws.join("api/wip.txt"), "wip\n").unwrap();

    let preview = fx.json(&["-r", "lib", "--dry-run", "drift", "--fix"]);
    assert_eq!(preview[0]["message"], "[dry-run] main → staging (1 commit(s)); staging → develop (1 commit(s))");
    assert_eq!(tip("lib", "develop"), before);

    let out = fx.regatta_in(&fx.ws, &["--json", "drift", "--fix"]);
    assert!(!out.status.success());
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["data"][2]["message"], "cannot merge staging into develop: conflicts in README.md");
    assert_eq!((tip("web", "develop"), tip("web", "staging")), web_before, "a conflict pushes nothing");
    assert_eq!(tip("lib", "develop"), tip("lib", "main"));
    let api = fx.root.join("remotes/api.git");
    assert_eq!(fx.git(&api, &["log", "-1", "--format=%s", "develop"]), "Merge branch 'staging' into develop");
    assert_eq!(fx.git(&api, &["ls-tree", "--name-only", "develop"]), "README.md\nhotfix.txt\nwork.txt");
    assert!(fx.ws.join("api/wip.txt").exists());
    assert_eq!(fx.json(&["-r", "api", "drift", "--fix"])[0]["message"], "no drift");

    // The earlier branch now fast-forwards into the later ones; unpushed commits go along.
    fx.git(&fx.ws.join("lib"), &["switch", "--quiet", "develop"]);
    fx.git(&fx.ws.join("lib"), &["commit", "--quiet", "--allow-empty", "-m", "unpushed"]);
    assert_eq!(fx.json(&["-r", "lib", "drift", "--fix"])[0]["message"], "push local commits on develop");
    assert_eq!(tip("lib", "develop"), fx.git(&fx.ws.join("lib"), &["rev-parse", "develop"]));
}

#[test]
fn ship_keeps_recovers_and_previews() {
    let fx = Fixture::new();
    fx.ok(&["sync"]);
    let lib = fx.ws.join("lib");
    let current = || fx.git(&lib, &["branch", "--show-current"]);
    let state = || fx.git(&lib, &["for-each-ref", "--format=%(refname) %(objectname)"]);
    fx.ok(&["-r", "lib", "hack", "feat"]);
    std::fs::write(lib.join("README.md"), "feature\n").unwrap();
    fx.ok(&["-r", "lib", "commit", "-a", "-m", "feature"]);

    let before = state();
    assert_eq!(fx.json(&["-r", "lib", "--dry-run", "ship"])[0]["message"], "[dry-run] merge feat into main, push main, delete feat");
    assert_eq!((state(), current()), (before, "feat".to_string()));

    assert_eq!(fx.json(&["-r", "lib", "ship", "--keep"])[0]["message"], "shipped feat into main; kept feat");
    assert_eq!(current(), "feat");
    assert_eq!(fx.git(&fx.root.join("remotes/lib.git"), &["log", "-1", "--format=%s", "main"]), "Merge branch 'feat'");

    // A conflict puts the repo back on the feature branch with no merge in progress.
    std::fs::write(lib.join("README.md"), "feature again\n").unwrap();
    fx.ok(&["-r", "lib", "commit", "-a", "-m", "more"]);
    commit_upstream(&fx, "lib", "main", "README.md", "someone else\n");
    let out = fx.regatta_in(&fx.ws, &["-r", "lib", "ship"]);
    assert!(!out.status.success());
    assert_eq!((current().as_str(), fx.git(&lib, &["status", "--porcelain"]).as_str()), ("feat", ""));
    assert!(!lib.join(".git/MERGE_HEAD").exists());
}

#[test]
fn clones_outer_repos_before_the_ones_inside_them() {
    let fx = Fixture::new();
    // Names sort innermost first, so only the folders can give the right order.
    let remote = |name: &str| fx.root.join(format!("remotes/{name}.git")).display().to_string();
    let entry = |name: &str, path: &str, url: &str| format!("[repo.{name}]\npath = \"{path}\"\nurl = \"{url}\"\n");
    let repos = [("a-inner", "outer/libs/mid/inner", remote("api")), ("b-mid", "outer/libs/mid", remote("lib")), ("c-outer", "outer", remote("web"))];
    let config: String = repos.iter().map(|(name, path, url)| entry(name, path, url)).collect();
    std::fs::write(fx.ws.join("regatta.toml"), config).unwrap();

    // An inner repo alone would block its outer repo for good, so it is refused.
    let out = fx.regatta_in(&fx.ws, &["--json", "-r", "a-inner", "sync"]);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(doc["data"][0]["ok"] == false && doc["data"][0]["message"].as_str().unwrap().contains("which isn't cloned yet"), "{doc}");
    assert!(!fx.ws.join("outer").exists());

    let synced = fx.json(&["sync"]);
    assert_eq!(Fixture::names(&synced, "repo"), ["a-inner", "b-mid", "c-outer"], "reported in selection order");
    assert!(synced.iter().all(|r| r["message"] == "cloned"), "{synced:?}");
    assert!(fx.json(&["sync"]).iter().all(|r| r["message"] == "fetched"));

    fx.ok(&["lock"]);
    std::fs::remove_dir_all(fx.ws.join("outer")).unwrap();
    fx.ok(&["lock", "restore"]);
    assert!(fx.ws.join("outer/libs/mid/inner/README.md").exists());

    // When the outer clone fails, the ones inside it are not cloned in its place.
    std::fs::remove_dir_all(fx.ws.join("outer")).unwrap();
    let broken = std::fs::read_to_string(fx.ws.join("regatta.toml")).unwrap().replace("web.git", "missing.git");
    std::fs::write(fx.ws.join("regatta.toml"), broken).unwrap();
    assert!(!fx.regatta_in(&fx.ws, &["sync"]).status.success());
    assert!(!fx.ws.join("outer").exists());
}

#[test]
fn json_covers_setup_commands_and_errors() {
    let fx = Fixture::new();
    fx.ok(&["sync"]);
    let data = |dir: &Path, args: &[&str]| -> Value {
        let out = fx.regatta_in(dir, args);
        serde_json::from_slice::<Value>(&out.stdout).unwrap_or_else(|e| panic!("{args:?}: {e}"))["data"].clone()
    };
    let found = data(&fx.root.join("seed"), &["--json", "init"]);
    assert_eq!(found[0]["added"], serde_json::json!(["api", "lib", "web"]));
    assert_eq!(found[0]["config"], fx.root.join("seed/regatta.toml").to_str().unwrap());

    let mani = fx.root.join("mani");
    std::fs::create_dir_all(&mani).unwrap();
    std::fs::write(mani.join("mani.yaml"), "projects:\n  one:\n    url: x\ntasks:\n  hello: echo hello\n").unwrap();
    let imported = data(&mani, &["--json", "import", "mani.yaml"]);
    assert_eq!((&imported[0]["kind"], &imported[0]["added"], &imported[0]["tasks_found"]), (&"mani".into(), &serde_json::json!(["one"]), &1.into()));

    assert_eq!(fx.json(&["path", "ap"]), [serde_json::json!({"repo": "api", "path": fx.ws.join("api")})]);
    let tasks = fx.json(&["run"]);
    assert_eq!((&tasks[0]["name"], &tasks[0]["description"]), (&"order".into(), &Value::Null));

    let out = fx.regatta_in(&fx.ws, &["--json", "run", "nope"]);
    assert_eq!(out.status.code(), Some(2));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc, serde_json::json!({"schema_version": 1, "error": "no task `nope`; known tasks: order"}));
}

#[test]
fn org_mirror_survives_an_empty_listing_and_previews() {
    let fx = Fixture::new();
    let config_file = fx.ws.join("regatta.toml");
    let config = std::fs::read_to_string(&config_file).unwrap() + "\n[[mirror]]\nsource = \"github:acme\"\npath = \"org\"\non_deleted = \"delete\"\n";
    std::fs::write(&config_file, &config).unwrap();
    let stray = fx.ws.join("org/old");
    std::fs::create_dir_all(&stray).unwrap();

    write_script(&fx, "gh", "#!/bin/sh\necho '[]'\n");
    let out = fx.regatta_in(&fx.ws, &["mirror"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("github:acme lists no repos"));
    assert!(stray.exists());

    let lib = fx.root.join("remotes/lib.git");
    write_script(&fx, "gh", &format!("#!/bin/sh\necho '[{{\"name\":\"new\",\"sshUrl\":\"{}\",\"url\":\"x\",\"isFork\":false,\"parent\":null}}]'\n", lib.display()));
    let preview = fx.json(&["--dry-run", "mirror"]);
    assert_eq!(Fixture::names(&preview, "message"), ["[dry-run] clone", "[dry-run] gone upstream; delete"]);
    assert!(stray.exists() && !fx.ws.join("org/new").exists());
    assert_eq!(std::fs::read_to_string(&config_file).unwrap(), config);

    fx.ok(&["mirror"]);
    assert!(!stray.exists() && fx.ws.join("org/new/.git").exists());
}

#[test]
fn repo_mirrors_follow_origin() {
    let fx = Fixture::new();
    fx.ok(&["sync"]);
    let copy = |name: &str| fx.root.join(format!("copies/{name}.git"));
    for name in ["lib-a", "lib-b", "api"] {
        fx.git(&fx.root, &["init", "--quiet", "--bare", "-b", "main", copy(name).to_str().unwrap()]);
    }
    let original = std::fs::read_to_string(fx.ws.join("regatta.toml")).unwrap();
    let configure = |lib: &str| {
        let text = original
            .replace("path = \"lib\"\n", &format!("path = \"lib\"\n{lib}\n"))
            .replace("path = \"api\"\n", &format!("path = \"api\"\nmirrors = [\"{}\"]\n", copy("api").display()));
        std::fs::write(fx.ws.join("regatta.toml"), text).unwrap();
    };
    let both = format!("mirrors = [\"{}\", \"{}\"]", copy("lib-a").display(), copy("lib-b").display());
    configure(&both);
    let refs = |dir: &Path| fx.git(dir, &["for-each-ref", "--format=%(refname) %(objectname)"]);
    let tip = |dir: &Path| fx.git(dir, &["rev-parse", "main"]);

    // Branches and tags nobody has fetched yet still reach every mirror; repos not selected are left out.
    let seed = fx.root.join("seed/lib");
    fx.git(&seed, &["tag", "v1"]);
    fx.git(&seed, &["push", "--quiet", "origin", "v1", "main:refs/heads/feat/x"]);
    let out = fx.regatta_in(&fx.ws, &["mirror"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("add --push"));
    fx.ok(&["--dry-run", "-r", "lib", "mirror", "--push"]);
    assert_eq!(refs(&copy("lib-a")), "");
    assert_eq!(fx.json(&["-r", "lib", "mirror", "--push"]).len(), 1);
    let origin = fx.root.join("remotes/lib.git");
    assert!(refs(&origin).contains("refs/heads/feat/x") && refs(&origin).contains("refs/tags/v1"));
    assert_eq!((refs(&copy("lib-a")), refs(&copy("lib-b"))), (refs(&origin), refs(&origin)));
    assert_eq!(refs(&copy("api")), "");
    assert_eq!(Fixture::names(&fx.json(&["mirror", "--push"]), "repo"), ["api", "lib"]);

    // A plain push leaves mirrors behind unless the repo asks otherwise.
    let lib = fx.ws.join("lib");
    let commit = |message: &str| fx.git(&lib, &["commit", "--quiet", "--allow-empty", "-m", message]);
    commit("one");
    assert_eq!(fx.json(&["-r", "lib", "--dry-run", "push"])[0]["message"], "[dry-run] push main");
    assert_ne!(tip(&origin), tip(&lib));
    fx.ok(&["-r", "lib", "push"]);
    assert_eq!(tip(&origin), tip(&lib));
    assert_ne!(tip(&copy("lib-a")), tip(&lib));
    configure(&format!("{both}\nmirror_on_push = true"));
    fx.ok(&["-r", "lib", "push"]);
    assert_eq!(tip(&copy("lib-b")), tip(&lib));

    // One unreachable mirror fails the repo without holding back origin or the other mirror.
    configure(&format!("mirrors = [\"{}\", \"{}\"]\nmirror_on_push = true", copy("missing").display(), copy("lib-b").display()));
    commit("two");
    let out = fx.regatta_in(&fx.ws, &["--json", "-r", "lib", "push"]);
    assert_eq!(out.status.code(), Some(1));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let message = doc["data"][0]["message"].as_str().unwrap();
    assert!(message.starts_with("pushed main, but not to every mirror") && message.contains("missing.git"), "{message}");
    assert_eq!((tip(&origin), tip(&copy("lib-b"))), (tip(&lib), tip(&lib)));
}

#[test]
fn user_config_fills_what_the_workspace_leaves_unset() {
    let fx = Fixture::new();
    fx.ok(&["sync"]);
    let user_config = fx.root.join("config/regatta/config.toml");
    std::fs::create_dir_all(user_config.parent().unwrap()).unwrap();
    std::fs::write(
        &user_config,
        "[workspace]\nforge = \"nope\"\n[task.hello]\ncmd = \"echo from-user\"\n[task.order]\ncmd = \"echo from-user\"\n",
    )
    .unwrap();
    assert_eq!(fx.json(&["run", "hello", "-r", "lib"])[0]["stdout"].as_str().unwrap().trim(), "from-user");
    fx.ok(&["run", "order", "-r", "lib"]);
    assert_eq!(std::fs::read_to_string(fx.ws.join("order.log")).unwrap().trim(), "lib", "the workspace's own task wins");

    // The forge name is only checked when used, which shows whose value is in effect.
    let pr_status = |dir: &Path| {
        let out = fx.regatta_in(dir, &["--json", "pr", "status", "-r", "lib"]);
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    assert!(pr_status(&fx.ws).contains("unknown forge `nope`"), "{}", pr_status(&fx.ws));
    assert!(pr_status(&fx.ws.join("../seed/lib")).contains("unknown forge `nope`"), "applies without a regatta.toml too");
    let config = std::fs::read_to_string(fx.ws.join("regatta.toml")).unwrap();
    std::fs::write(fx.ws.join("regatta.toml"), format!("[workspace]\nforge = \"mine\"\n{config}")).unwrap();
    assert!(pr_status(&fx.ws).contains("unknown forge `mine`"), "{}", pr_status(&fx.ws));

    for text in ["[branches]\npromote = [\"a\", \"b\"]\n", "[hooks]\npre_push = \"x\"\n", "[workspace]\ndiscover = true\n"] {
        std::fs::write(&user_config, text).unwrap();
        let out = fx.regatta_in(&fx.ws, &["list"]);
        let error = String::from_utf8_lossy(&out.stderr).to_string();
        assert_eq!(out.status.code(), Some(2));
        assert!(error.contains("regatta/config.toml") && error.contains("unknown field"), "{error}");
    }
}

#[test]
fn setup_creates_only_missing_branches() {
    let fx = Fixture::new();
    let config = std::fs::read_to_string(fx.ws.join("regatta.toml")).unwrap();
    let remote = |repo: &str| fx.root.join(format!("remotes/{repo}.git"));
    let tip = |repo: &str, branch: &str| fx.git(&remote(repo), &["rev-parse", branch]);
    // api already has its own `development`, and its clone knows only `main`.
    fx.git(&fx.root.join("seed/api"), &["push", "--quiet", "origin", "main:development"]);
    fx.ok(&["sync", "--single-branch"]);
    commit_upstream(&fx, "api", "development", "dev.txt", "dev");
    let api_development = tip("api", "development");
    assert!(fx.ok(&["setup", "-r", "lib"]).contains("no branches configured"));

    std::fs::write(fx.ws.join("regatta.toml"), format!("[branches]\npromote = [\"development\", \"main\"]\n{config}")).unwrap();
    commit_upstream(&fx, "lib", "main", "late.txt", "not fetched yet");
    assert!(!fx.regatta_in(&fx.ws, &["drift", "--fix", "-r", "web"]).status.success());

    let preview = fx.ok(&["setup", "--dry-run"]);
    assert!(preview.contains("[dry-run] create development from main"), "{preview}");
    assert_eq!(fx.git(&remote("lib"), &["branch", "--list", "development"]), "");

    let rows = fx.json(&["setup"]);
    assert!(rows.iter().all(|r| r["ok"] == true), "{rows:?}");
    assert_eq!(tip("lib", "development"), tip("lib", "main"), "starts from the newest commit");
    assert_eq!(tip("api", "development"), api_development, "existing branches stay put");
    assert_eq!(fx.git(&fx.ws.join("lib"), &["branch", "--show-current"]), "main");
    let again = fx.json(&["setup"]);
    assert!(again.iter().all(|r| r["message"] == "every configured branch exists"), "{again:?}");
}

#[test]
fn drift_fix_works_after_setup() {
    let fx = Fixture::new();
    let config = std::fs::read_to_string(fx.ws.join("regatta.toml")).unwrap();
    std::fs::write(fx.ws.join("regatta.toml"), format!("[branches]\npromote = [\"development\", \"main\"]\n{config}")).unwrap();
    let not_cloned = fx.regatta_in(&fx.ws, &["setup", "-r", "lib"]);
    assert_eq!(not_cloned.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&not_cloned.stdout).contains("not cloned"));
    fx.ok(&["sync"]);
    assert!(!fx.regatta_in(&fx.ws, &["drift", "--fix"]).status.success());
    fx.ok(&["setup"]);
    fx.ok(&["drift", "--fix"]);
    fx.git(&fx.ws.join("lib"), &["switch", "--quiet", "development"]);
}

#[test]
fn code_workspace_file_lists_repos() {
    let fx = Fixture::new();
    fx.ok(&["sync"]);
    let file = fx.root.join("team.code-workspace");
    std::fs::write(&file, r#"{"folders": [{"path": "ws/api"}, {"path": "ws/lib"}, {"path": "seed"}]}"#).unwrap();
    let file = file.to_str().unwrap();
    let out = fx.regatta_in(&fx.root, &["--json", "-C", file, "status"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let repos: Vec<&str> = doc["data"].as_array().unwrap().iter().map(|r| r["repo"].as_str().unwrap()).collect();
    assert_eq!(repos, ["api", "lib", "seed-api", "seed-lib", "web"]);
    assert!(!fx.regatta_in(&fx.root, &["-C", file, "run", "order"]).status.success());
}

#[test]
fn state_filters_report_repos_that_are_not_cloned() {
    let fx = Fixture::new();
    fx.ok(&["-r", "lib", "sync"]);
    let out = fx.regatta_in(&fx.ws, &["--json", "--stale", "0d", "list"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(Fixture::names(doc["data"].as_array().unwrap(), "name"), ["lib"]);
    let note = String::from_utf8_lossy(&out.stderr);
    assert!(note.contains("2 repo(s) not cloned"), "{note}");
    let out = fx.regatta_in(&fx.ws, &["list"]);
    assert!(!String::from_utf8_lossy(&out.stderr).contains("not cloned"));
}

#[test]
fn git_aliases_run_as_commands() {
    let fx = Fixture::new();
    fx.ok(&["sync"]);
    std::fs::write(fx.root.join("gitconfig"), "[user]\n\tname = Test\n\temail = test@example.com\n[init]\n\tdefaultBranch = main\n[alias]\n\tlast = log -1\n").unwrap();
    let out = fx.regatta_in(&fx.ws, &["-r", "lib", "last", "--format=%s by %an"]);
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && stdout.contains("init by Test") && !stdout.contains("api"), "{stdout}\n{stderr}");
    assert!(stderr.contains("git alias last = log -1, in 1 repo(s)"), "{stderr}");

    let out = fx.regatta_in(&fx.ws, &["--dry-run", "last"]);
    assert!(out.status.success() && out.stdout.is_empty(), "{}", String::from_utf8_lossy(&out.stdout));
    let out = fx.regatta_in(&fx.ws, &["nosuch"]);
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("no git alias `nosuch`"));
}

#[test]
fn here_selects_only_cloned_repos_under_the_current_folder() {
    let fx = Fixture::new();
    fx.ok(&["-r", "lib", "-r", "api", "sync"]);
    let out = fx.regatta_in(&fx.ws, &["--here", "list"]);
    assert!(out.status.success());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("not cloned"));
    assert_eq!(Fixture::names(&fx.json(&["--here", "list"]), "name"), ["api", "lib"]);
    assert_eq!(Fixture::names(&fx.json(&["--here", "-t", "svc", "list"]), "name"), ["api"]);
    assert_eq!(Fixture::names(&fx.json(&["--cwd", "list"]), "name"), ["api", "lib", "web"]);
    let out = fx.regatta_in(&fx.ws.join("lib"), &["--json", "--here", "list"]);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(Fixture::names(doc["data"].as_array().unwrap(), "name"), ["lib"]);
}
