//! Reads other multi-repo tools' configs: mani, gita, myrepos, meta, gitopolis and ghq-style folders.

use crate::config::{Repo, Task};
use crate::git;
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

pub struct Imported {
    pub kind: &'static str,
    pub repos: Vec<(String, Repo)>,
    pub tasks: Vec<(String, Task)>,
}

/// Imports from `source`: a file path, a folder of clones, or `gita` / `mr` / `ghq` for their default locations.
/// Repo paths inside `ws_root` become relative; others stay absolute.
pub fn import(source: &str, ws_root: &Path) -> Result<Imported> {
    let path = match source {
        "gita" => config_home().join("gita/repos.csv"),
        "mr" => home().join(".mrconfig"),
        "ghq" => git::run("ghq", ws_root, &["root"]).map(PathBuf::from).unwrap_or_else(|_| home().join("ghq")),
        _ => PathBuf::from(source),
    };
    if path.is_dir() {
        let repos = from_folder(&path, ws_root);
        return Ok(Imported { kind: "folder", repos, tasks: vec![] });
    }
    let text = std::fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
    let base = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let base = base.canonicalize().unwrap_or_else(|_| base.to_path_buf());
    let file_name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let place = |p: &str| workspace_path(ws_root, &base, p);
    Ok(if file_name.ends_with(".yaml") || file_name.ends_with(".yml") {
        let (repos, tasks) = from_mani(&text, place)?;
        Imported { kind: "mani", repos, tasks }
    } else if file_name == ".meta" {
        Imported { kind: "meta", repos: from_meta(&text, place)?, tasks: vec![] }
    } else if file_name.ends_with(".mrconfig") {
        Imported { kind: "myrepos", repos: from_mrconfig(&text, place), tasks: vec![] }
    } else if file_name.ends_with(".csv") {
        Imported { kind: "gita", repos: from_gita(&text, place), tasks: vec![] }
    } else if file_name.ends_with(".toml") {
        Imported { kind: "gitopolis", repos: from_gitopolis(&text, place)?, tasks: vec![] }
    } else {
        bail!("don't know how to import {}; expected mani.yaml, .meta, .mrconfig, gita repos.csv, .gitopolis.toml or a folder", path.display())
    })
}

pub(crate) fn home() -> PathBuf {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_default()
}

/// The folder for per-user settings: `$XDG_CONFIG_HOME`, else `~/.config`.
pub fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config"))
}

/// `base/path`, made relative to `ws_root` when it lies inside it.
fn workspace_path(ws_root: &Path, base: &Path, path: &str) -> String {
    let full = base.join(path);
    let shown = full.strip_prefix(ws_root).map(Path::to_path_buf).unwrap_or(full);
    shown.to_string_lossy().replace('\\', "/")
}

fn last_component(path: &str) -> String {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path).to_string()
}

fn repo(path: String, url: Option<String>, tags: Vec<String>) -> Repo {
    Repo { path, url, tags, ..Default::default() }
}

/// Entries with their names, in file order.
type Named<T> = Vec<(String, T)>;

fn from_mani(text: &str, place: impl Fn(&str) -> String) -> Result<(Named<Repo>, Named<Task>)> {
    use serde_yaml_ng::Value;
    let doc: Value = serde_yaml_ng::from_str(text).context("invalid mani YAML")?;
    let as_str = |v: &Value| v.as_str().map(str::to_string);
    let mut repos = Vec::new();
    if let Some(projects) = doc.get("projects").and_then(Value::as_mapping) {
        for (name, project) in projects {
            let Some(name) = as_str(name) else { continue };
            let path = project.get("path").and_then(as_str).unwrap_or_else(|| name.clone());
            let url = project.get("url").and_then(as_str);
            let tags = project
                .get("tags")
                .and_then(Value::as_sequence)
                .map(|t| t.iter().filter_map(as_str).collect())
                .unwrap_or_default();
            repos.push((name, repo(place(&path), url, tags)));
        }
    }
    let mut tasks = Vec::new();
    if let Some(defs) = doc.get("tasks").and_then(Value::as_mapping) {
        for (name, def) in defs {
            let Some(name) = as_str(name) else { continue };
            let cmd = as_str(def).or_else(|| def.get("cmd").and_then(as_str));
            if let Some(cmd) = cmd {
                let description = def.get("desc").and_then(as_str);
                tasks.push((name, Task { cmd: cmd.trim_end().to_string(), description, ..Default::default() }));
            }
        }
    }
    Ok((repos, tasks))
}

fn from_meta(text: &str, place: impl Fn(&str) -> String) -> Result<Vec<(String, Repo)>> {
    let doc: serde_json::Value = serde_json::from_str(text).context("invalid .meta JSON")?;
    let projects = doc.get("projects").and_then(|p| p.as_object()).context(".meta has no `projects` object")?;
    Ok(projects
        .iter()
        .map(|(path, url)| (last_component(path), repo(place(path), url.as_str().map(str::to_string), vec![])))
        .collect())
}

fn from_mrconfig(text: &str, place: impl Fn(&str) -> String) -> Vec<(String, Repo)> {
    let mut repos: Vec<(String, Repo)> = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            if section != "DEFAULT" {
                repos.push((last_component(section), repo(place(section), None, vec![])));
            }
        } else if let (Some(checkout), Some((_, last))) = (line.strip_prefix("checkout"), repos.last_mut()) {
            // The url is the first argument after `git clone` that looks like a path or URL.
            last.url = checkout
                .split_whitespace()
                .skip_while(|t| *t != "clone")
                .skip(1)
                .map(|t| t.trim_matches(['\'', '"']))
                .find(|t| !t.starts_with('-') && t.contains([':', '/']))
                .map(str::to_string);
        }
    }
    repos
}

fn from_gita(text: &str, place: impl Fn(&str) -> String) -> Vec<(String, Repo)> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let mut fields = line.split(',');
            let path = fields.next().unwrap_or_default().trim().to_string();
            let name = fields.next().map(str::trim).filter(|n| !n.is_empty()).map(str::to_string);
            (name.unwrap_or_else(|| last_component(&path)), repo(place(&path), None, vec![]))
        })
        .collect()
}

fn from_gitopolis(text: &str, place: impl Fn(&str) -> String) -> Result<Vec<(String, Repo)>> {
    let doc: toml::Value = toml::from_str(text).context("invalid gitopolis TOML")?;
    let entries = doc.get("repos").and_then(|r| r.as_array()).context("gitopolis file has no [[repos]]")?;
    Ok(entries
        .iter()
        .filter_map(|entry| {
            let path = entry.get("path")?.as_str()?;
            let tags = entry
                .get("tags")
                .and_then(|t| t.as_array())
                .map(|t| t.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let url = entry.get("remotes").and_then(|r| r.get("origin")).and_then(|o| o.get("url")).and_then(|u| u.as_str());
            Some((last_component(path), repo(place(path), url.map(str::to_string), tags)))
        })
        .collect())
}

/// Every clone up to three folders deep (a ghq `host/owner/repo` layout or a plain folder of clones).
fn from_folder(root: &Path, ws_root: &Path) -> Vec<(String, Repo)> {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    crate::workspace::discover(&root, 3, &[])
        .into_iter()
        .map(|dir| {
            let url = git::git(&dir, &["remote", "get-url", "origin"]).ok();
            let path = workspace_path(ws_root, &dir, "");
            (last_component(&dir.to_string_lossy().replace('\\', "/")), repo(path.trim_end_matches('/').to_string(), url, vec![]))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(p: &str) -> String {
        p.to_string()
    }

    #[test]
    fn mani() {
        let text = "projects:\n  api:\n    url: git@x:api.git\n    tags: [svc]\n  web:\n    path: front/web\ntasks:\n  hi: echo hi\n  build:\n    desc: Build\n    cmd: |\n      make\n";
        let (repos, tasks) = from_mani(text, place).unwrap();
        assert_eq!(repos[0].0, "api");
        assert_eq!(repos[0].1.url.as_deref(), Some("git@x:api.git"));
        assert_eq!(repos[0].1.tags, vec!["svc"]);
        assert_eq!(repos[1].1.path, "front/web");
        assert_eq!(tasks.len(), 2);
        assert!(tasks.iter().any(|(n, t)| n == "build" && t.cmd == "make"));
    }

    #[test]
    fn meta() {
        let repos = from_meta(r#"{"projects": {"libs/core": "git@x:core.git"}}"#, place).unwrap();
        assert_eq!(repos[0].0, "core");
        assert_eq!(repos[0].1.path, "libs/core");
    }

    #[test]
    fn mrconfig() {
        let text = "[DEFAULT]\nlib = x\n\n[src/foo]\ncheckout = git clone 'https://h/foo.git' 'foo'\n[bar]\ncheckout = git clone --depth 1 https://h/bar.git\n";
        let repos = from_mrconfig(text, place);
        assert_eq!(repos.len(), 2);
        assert_eq!(repos[0].0, "foo");
        assert_eq!(repos[0].1.url.as_deref(), Some("https://h/foo.git"));
        assert_eq!(repos[1].1.url.as_deref(), Some("https://h/bar.git"));
    }

    #[test]
    fn gita() {
        let repos = from_gita("/home/u/src/api,api,\n/home/u/src/web,,\n", place);
        assert_eq!(repos[0].0, "api");
        assert_eq!(repos[1].0, "web");
        assert_eq!(repos[1].1.path, "/home/u/src/web");
    }

    #[test]
    fn gitopolis() {
        let text = "[[repos]]\npath = \"api\"\ntags = [\"svc\"]\n[repos.remotes.origin]\nname = \"origin\"\nurl = \"git@x:api.git\"\n";
        let repos = from_gitopolis(text, place).unwrap();
        assert_eq!(repos[0].1.tags, vec!["svc"]);
        assert_eq!(repos[0].1.url.as_deref(), Some("git@x:api.git"));
    }

    #[test]
    fn paths_inside_workspace_become_relative() {
        assert_eq!(workspace_path(Path::new("/w"), Path::new("/w/sub"), "api"), "sub/api");
        assert_eq!(workspace_path(Path::new("/w"), Path::new("/other"), "api"), "/other/api");
    }
}
