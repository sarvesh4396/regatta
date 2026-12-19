//! Workspace configuration (`regatta.toml`): model, discovery and comment-preserving edits, plus the
//! per-user defaults shared by every workspace.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub const CONFIG_FILE: &str = "regatta.toml";
/// The same file under a hidden name, for workspaces such as a home folder.
pub const HIDDEN_CONFIG_FILE: &str = ".regatta.toml";

/// The workspace file in `root`: `regatta.toml`, or `.regatta.toml` when only that one exists.
/// Fails when both exist, since either could be the one meant.
pub fn config_file(root: &Path) -> Result<PathBuf> {
    let plain = root.join(CONFIG_FILE);
    let hidden = root.join(HIDDEN_CONFIG_FILE);
    match (plain.is_file(), hidden.is_file()) {
        (true, true) => bail!("found both {CONFIG_FILE} and {HIDDEN_CONFIG_FILE} in {}; keep one", root.display()),
        (false, true) => Ok(hidden),
        _ => Ok(plain),
    }
}
pub const DEFAULT_MAIN_BRANCH: &str = "main";

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    #[serde(skip_serializing_if = "WorkspaceSettings::is_empty")]
    pub workspace: WorkspaceSettings,
    #[serde(skip_serializing_if = "BranchModel::is_empty")]
    pub branches: BranchModel,
    #[serde(skip_serializing_if = "Hooks::is_empty")]
    pub hooks: Hooks,
    #[serde(rename = "repo", skip_serializing_if = "BTreeMap::is_empty")]
    pub repos: BTreeMap<String, Repo>,
    #[serde(rename = "task", skip_serializing_if = "BTreeMap::is_empty")]
    pub tasks: BTreeMap<String, Task>,
    #[serde(rename = "remote", skip_serializing_if = "BTreeMap::is_empty")]
    pub remotes: BTreeMap<String, Remote>,
    #[serde(rename = "mirror", skip_serializing_if = "Vec::is_empty")]
    pub mirrors: Vec<Mirror>,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceSettings {
    /// Maximum number of repos processed at once.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jobs: Option<usize>,
    /// Default forge for PRs: "github" or "gitlab" (otherwise guessed from each repo's URL).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forge: Option<String>,
    /// Also use git repos found under the workspace root that the config doesn't list.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub discover: bool,
}

impl WorkspaceSettings {
    fn is_empty(&self) -> bool {
        self.jobs.is_none() && self.forge.is_none() && !self.discover
    }
}

/// Long-lived branches of a repo and how feature branches relate to them.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct BranchModel {
    /// Branch that feature branches start from and ship into.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub main: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub perennial: Vec<String>,
    /// Promotion order, e.g. develop → staging → production.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub promote: Vec<String>,
    /// "rebase" (default) or "merge".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync_strategy: Option<String>,
}

impl BranchModel {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Fills every unset field of `self` from `fallback`.
    fn or(&self, fallback: &BranchModel) -> BranchModel {
        BranchModel {
            main: self.main.clone().or_else(|| fallback.main.clone()),
            perennial: if self.perennial.is_empty() { fallback.perennial.clone() } else { self.perennial.clone() },
            promote: if self.promote.is_empty() { fallback.promote.clone() } else { self.promote.clone() },
            sync_strategy: self.sync_strategy.clone().or_else(|| fallback.sync_strategy.clone()),
        }
    }

    /// The main branch, the perennial ones and those in the promote order, each once.
    pub fn long_lived(&self) -> impl Iterator<Item = &str> {
        let all: BTreeSet<&str> = self.main.iter().chain(&self.perennial).chain(&self.promote).map(String::as_str).collect();
        all.into_iter()
    }

    pub fn is_long_lived(&self, branch: &str) -> bool {
        self.long_lived().any(|b| b == branch)
    }
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Hooks {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_clone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_sync: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pre_push: Option<String>,
}

#[derive(Clone, Copy, Debug)]
pub enum HookKind {
    PostClone,
    PostSync,
    PrePush,
}

impl Hooks {
    fn is_empty(&self) -> bool {
        self.post_clone.is_none() && self.post_sync.is_none() && self.pre_push.is_none()
    }

    fn get(&self, kind: HookKind) -> Option<&str> {
        match kind {
            HookKind::PostClone => self.post_clone.as_deref(),
            HookKind::PostSync => self.post_sync.as_deref(),
            HookKind::PrePush => self.pre_push.as_deref(),
        }
    }
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Repo {
    /// Checkout location, relative to the workspace root or absolute.
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Git URLs kept as copies of `origin`: `mirror --push` overwrites their branches and tags.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mirrors: Vec<String>,
    /// Also push the current branch to `mirrors` on every `push`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mirror_on_push: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    /// "github" or "gitlab"; overrides the workspace forge and URL guess.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forge: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branches: Option<BranchModel>,
    #[serde(skip_serializing_if = "Hooks::is_empty")]
    pub hooks: Hooks,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Task {
    pub cmd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Program used to run `cmd` (sh, bash, pwsh, cmd, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    /// Skip repos whose tree is unchanged since the last successful run.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cache: bool,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Remote {
    /// ssh destination, e.g. `user@dev-box`.
    pub host: String,
    /// Folder on the remote machine that holds the repos, laid out like the workspace.
    pub root: String,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Mirror {
    /// `github:<org>` or `gitlab:<group>` (subgroups as `gitlab:<group>/<subgroup>`).
    pub source: String,
    /// Forge host for self-hosted instances, e.g. `gitlab.example.com` (default: the CLI's configured host).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Clone over "ssh" (default) or "https".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    /// Folder (relative to the workspace root) to mirror into; defaults to the org name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
    /// "archive" (default), "keep" or "delete".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_deleted: Option<String>,
    /// Keep bare `git clone --mirror` copies instead of working checkouts.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub bare: bool,
    /// Git URL prefix to push mirrors to; each repo goes to `<push_to>/<name>.git`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub push_to: Option<String>,
}

/// Per-user defaults for every workspace. Limited to settings that can't cause a push to a repo whose
/// workspace didn't ask for it, so branch models and hooks are rejected.
#[derive(Deserialize, Default, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct UserConfig {
    workspace: UserSettings,
    #[serde(rename = "task")]
    tasks: BTreeMap<String, Task>,
}

#[derive(Deserialize, Default, Debug)]
#[serde(default, deny_unknown_fields)]
struct UserSettings {
    jobs: Option<usize>,
    forge: Option<String>,
}

impl UserConfig {
    /// Reads `regatta/config.toml` in the user's config folder; empty when there is no such file.
    pub fn load() -> Result<Self> {
        let file = crate::import::config_home().join("regatta").join("config.toml");
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", file.display())),
        };
        toml::from_str(&text).with_context(|| format!("invalid {}", file.display()))
    }

    /// Fills the settings `config` leaves unset and adds the tasks it doesn't define.
    pub fn apply_to(self, config: &mut Config) {
        let settings = &mut config.workspace;
        settings.jobs = settings.jobs.or(self.workspace.jobs);
        settings.forge = settings.forge.take().or(self.workspace.forge);
        for (name, task) in self.tasks {
            config.tasks.entry(name).or_insert(task);
        }
    }
}

/// A workspace: its root folder and its config, parsed from `regatta.toml` or built from the repos on disk.
#[derive(Clone, Debug)]
pub struct Workspace {
    pub root: PathBuf,
    pub config: Config,
    /// False when there is no `regatta.toml` and the repos were found by looking.
    pub has_config: bool,
}

/// `path` with a leading `~/` replaced by the user's home folder.
fn expand_home(path: &str) -> String {
    match path.strip_prefix("~/") {
        Some(rest) => crate::import::home().join(rest).to_string_lossy().to_string(),
        None => path.to_string(),
    }
}

impl Workspace {
    /// Finds `regatta.toml` in `start` or the nearest parent folder and loads it.
    pub fn discover(start: &Path) -> Result<Self> {
        Self::load(&Self::require_root(start)?)
    }

    /// `find_root`, failing with a pointer to `init` when there is none.
    pub fn require_root(start: &Path) -> Result<PathBuf> {
        Self::find_root(start)?
            .with_context(|| format!("no {CONFIG_FILE} in {} or any parent folder; run `regatta init`", start.display()))
    }

    /// `start` or the nearest parent folder that holds a `regatta.toml` or `.regatta.toml`.
    pub fn find_root(start: &Path) -> Result<Option<PathBuf>> {
        let start = start.canonicalize().with_context(|| format!("cannot open {}", start.display()))?;
        Ok(start.ancestors().find(|dir| dir.join(CONFIG_FILE).is_file() || dir.join(HIDDEN_CONFIG_FILE).is_file()).map(Path::to_path_buf))
    }

    pub fn load(root: &Path) -> Result<Self> {
        let file = config_file(root)?;
        let text = std::fs::read_to_string(&file).with_context(|| format!("cannot read {}", file.display()))?;
        let mut config: Config = toml::from_str(&text).with_context(|| format!("invalid {}", file.display()))?;
        for repo in config.repos.values_mut() {
            repo.path = expand_home(&repo.path);
        }
        for mirror in &mut config.mirrors {
            mirror.path = mirror.path.as_deref().map(expand_home);
        }
        for (name, repo) in &config.repos {
            for dep in &repo.depends_on {
                if !config.repos.contains_key(dep) {
                    bail!("repo `{name}` depends on unknown repo `{dep}` in {}", file.display());
                }
            }
        }
        Ok(Self { root: root.to_path_buf(), config, has_config: true })
    }

    /// Repos processed at once: `requested`, else `workspace.jobs`, else twice the CPU count.
    pub fn jobs(&self, requested: Option<usize>) -> usize {
        let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        requested.or(self.config.workspace.jobs).unwrap_or(cpus * 2)
    }

    /// Folder for workspace state (campaigns, task cache).
    pub fn state_dir(&self) -> PathBuf {
        self.root.join(".regatta")
    }

    pub fn repo_dir(&self, repo: &Repo) -> PathBuf {
        let path = Path::new(&repo.path);
        if path.is_absolute() { path.to_path_buf() } else { self.root.join(path) }
    }

    /// Fails when `dir` lies inside another repo of the workspace that isn't cloned yet: cloning into it
    /// now would leave the outer repo's folder non-empty, so that one could never be cloned.
    pub fn check_outer_repo_is_cloned(&self, dir: &Path) -> Result<()> {
        let missing = self.config.repos.iter().find(|(_, outer)| {
            let outer_dir = self.repo_dir(outer);
            outer_dir != dir && dir.starts_with(&outer_dir) && !outer_dir.join(".git").exists()
        });
        match missing {
            Some((name, _)) => bail!("not cloned: it lies inside repo `{name}`, which isn't cloned yet; sync `{name}` first"),
            None => Ok(()),
        }
    }

    /// The repo's branch model, with unset fields taken from the workspace defaults.
    pub fn branch_model(&self, repo: &str) -> BranchModel {
        match self.config.repos.get(repo).and_then(|r| r.branches.as_ref()) {
            Some(own) => own.or(&self.config.branches),
            None => self.config.branches.clone(),
        }
    }

    /// The configured main branch, else the remote's default branch, else `main`.
    pub fn main_branch(&self, repo: &str, dir: &Path) -> String {
        if let Some(main) = self.branch_model(repo).main {
            return main;
        }
        crate::git::git(dir, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
            .ok()
            .and_then(|r| r.strip_prefix("origin/").map(str::to_string))
            .unwrap_or_else(|| DEFAULT_MAIN_BRANCH.to_string())
    }

    /// The repo's own hook, else the workspace hook.
    pub fn hook(&self, repo: &str, kind: HookKind) -> Option<&str> {
        self.config
            .repos
            .get(repo)
            .and_then(|r| r.hooks.get(kind))
            .or_else(|| self.config.hooks.get(kind))
    }

    /// Adds repos and tasks to `regatta.toml` (creating it if needed) without disturbing comments.
    /// Existing names are left alone. Returns the names actually added.
    pub fn add_entries(root: &Path, repos: &[(String, Repo)], tasks: &[(String, Task)]) -> Result<Vec<String>> {
        let mut added = Vec::new();
        edit_config(root, |doc| {
            for (section, entries) in [("repo", to_items(repos)?), ("task", to_items(tasks)?)] {
                let table = implicit_table(doc, section)?;
                for (name, item) in entries {
                    if !table.contains_key(&name) {
                        table.insert(&name, item);
                        if section == "repo" {
                            added.push(name);
                        }
                    }
                }
            }
            Ok(())
        })?;
        Ok(added)
    }

    /// Removes repos from `regatta.toml` without disturbing comments.
    pub fn remove_repos(&self, names: &[String]) -> Result<()> {
        edit_config(&self.root, |doc| {
            let table = implicit_table(doc, "repo")?;
            for name in names {
                table.remove(name);
            }
            Ok(())
        })
    }
}

fn to_items<T: Serialize>(entries: &[(String, T)]) -> Result<Vec<(String, toml_edit::Item)>> {
    entries
        .iter()
        .map(|(name, value)| {
            let table = toml_edit::ser::to_document(value)?.as_table().clone();
            Ok((name.clone(), toml_edit::Item::Table(table)))
        })
        .collect()
}

fn implicit_table<'a>(doc: &'a mut toml_edit::DocumentMut, key: &str) -> Result<&'a mut toml_edit::Table> {
    let item = doc.entry(key).or_insert_with(|| {
        let mut table = toml_edit::Table::new();
        table.set_implicit(true);
        toml_edit::Item::Table(table)
    });
    item.as_table_mut().with_context(|| format!("`{key}` in {CONFIG_FILE} must be a table"))
}

fn edit_config(root: &Path, f: impl FnOnce(&mut toml_edit::DocumentMut) -> Result<()>) -> Result<()> {
    let file = config_file(root)?;
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", file.display())),
    };
    let mut doc: toml_edit::DocumentMut = text.parse().with_context(|| format!("invalid {}", file.display()))?;
    f(&mut doc)?;
    std::fs::write(&file, doc.to_string()).with_context(|| format!("cannot write {}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hidden_config_file_works_alone_and_conflicts_with_the_plain_one() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join(HIDDEN_CONFIG_FILE), "# mine\n[repo.a]\npath = \"a\"\n").unwrap();
        std::fs::create_dir(root.join("a")).unwrap();
        assert_eq!(Workspace::find_root(&root.join("a")).unwrap(), Some(root.clone()));
        assert!(Workspace::load(&root).unwrap().config.repos.contains_key("a"));
        Workspace::add_entries(&root, &[("b".into(), Repo { path: "b".into(), ..Default::default() })], &[]).unwrap();
        let text = std::fs::read_to_string(root.join(HIDDEN_CONFIG_FILE)).unwrap();
        assert!(text.starts_with("# mine") && text.contains("[repo.b]"), "{text}");
        assert!(!root.join(CONFIG_FILE).exists());

        std::fs::write(root.join(CONFIG_FILE), "").unwrap();
        let error = Workspace::load(&root).unwrap_err().to_string();
        assert!(error.contains("found both"), "{error}");
    }

    #[test]
    fn paths_starting_with_tilde_are_in_the_home_folder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(CONFIG_FILE), "[repo.a]\npath = \"~/src/a\"\n[repo.b]\npath = \"b\"\n").unwrap();
        let ws = Workspace::load(dir.path()).unwrap();
        assert_eq!(ws.repo_dir(&ws.config.repos["a"]), crate::import::home().join("src/a"));
        assert_eq!(ws.repo_dir(&ws.config.repos["b"]), dir.path().join("b"));
    }

    #[test]
    fn add_entries_keeps_comments_and_existing_repos() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(CONFIG_FILE), "# my workspace\n[repo.api]\npath = \"api\" # keep\n").unwrap();
        let repo = Repo { path: "lib".into(), tags: vec!["core".into()], ..Default::default() };
        let dup = Repo { path: "other".into(), ..Default::default() };
        let added = Workspace::add_entries(dir.path(), &[("lib".into(), repo), ("api".into(), dup)], &[]).unwrap();
        assert_eq!(added, vec!["lib"]);
        let text = std::fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap();
        assert!(text.contains("# my workspace") && text.contains("# keep"));
        let ws = Workspace::load(dir.path()).unwrap();
        assert_eq!(ws.config.repos["api"].path, "api");
        assert_eq!(ws.config.repos["lib"].tags, vec!["core"]);
    }

    #[test]
    fn misspelled_keys_are_rejected() {
        for text in ["[branches]\npromot = []\n", "[repo.a]\npath = \"a\"\ntag = []\n", "[repos.a]\npath = \"a\"\n"] {
            let error = toml::from_str::<Config>(text).unwrap_err().to_string();
            assert!(error.contains("unknown field") && error.contains("line"), "{error}");
        }
    }

    #[test]
    fn user_jobs_apply_only_when_the_workspace_sets_none() {
        for (text, expected) in [("", 3), ("[workspace]\njobs = 5\n", 5)] {
            let mut config: Config = toml::from_str(text).unwrap();
            toml::from_str::<UserConfig>("[workspace]\njobs = 3\n").unwrap().apply_to(&mut config);
            assert_eq!(config.workspace.jobs, Some(expected));
        }
    }

    #[test]
    fn repo_branch_model_overrides_workspace() {
        let config: Config = toml::from_str(
            r#"
            [branches]
            main = "develop"
            promote = ["develop", "staging", "production"]
            [repo.a]
            path = "a"
            [repo.b]
            path = "b"
            branches = { main = "main" }
            "#,
        )
        .unwrap();
        let ws = Workspace { root: "/w".into(), config, has_config: true };
        assert_eq!(ws.branch_model("a").main.as_deref(), Some("develop"));
        let b = ws.branch_model("b");
        assert_eq!(b.main.as_deref(), Some("main"));
        assert_eq!(b.promote.len(), 3);
    }
}
