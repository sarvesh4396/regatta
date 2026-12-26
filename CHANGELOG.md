# Changelog

Notable changes to regatta. Versions follow [semantic versioning](https://semver.org/); before 1.0, a minor version may break things, and says so here. The JSON output has its own version, `schema_version`.

## 0.1.3 (2026-12-26)

- `--here` selects the repos under the current folder (or the one you're in) that are cloned. `--cwd` still includes configured repos that aren't, so `sync --cwd` can clone them.

## 0.1.2 (2026-12-19)

- A git alias runs as a regatta command in each selected repo: with `alias.lg` set, `regatta lg` runs `git lg` everywhere. Built-in commands and `regatta-NAME` plugins come first; `--dry-run` only names the alias.
- The workspace file may be named `.regatta.toml`. Having both names in one folder is an error.
- Repo and mirror paths in `regatta.toml` may start with `~/`, meaning the home folder.
- `--exclude 'dir/**'` (in `init`, and wherever repos are found by looking) also skips `dir` itself, not only what's inside it.
- `--dirty`, `--ahead`, `--behind`, `--on-branch` and `--stale` say how many repos they skipped for not being cloned, instead of leaving them out silently.

## 0.1.1 (2026-12-18)

- `-C` takes a VS Code `.code-workspace` file: its folders become the repos (a folder that is a repo, holds repos, or sits inside one).

## 0.1.0 (2026-12-18)

First public release.

- Works in any folder without a config: uses every repo found there, or the repo you're in.
- `status`, `sync`, `exec` and `run` across repos, selected by name, tag, path or live git state.
- `-v` shows each repo in full, `-q` shows only what needs attention.
- Branches across repos, linked pull/merge requests on GitHub and GitLab, and merges in dependency order.
- A branch model: `hack`, `ship`, `promote`, and `drift --fix` to merge hotfixes back.
- `setup`: creates the configured long-lived branches that a repo's origin lacks.
- Per-user defaults for `jobs`, `forge` and tasks in `~/.config/regatta/config.toml`.
- Per-repo `mirrors`: copies on other hosts, updated by `mirror --push` or, with `mirror_on_push`, by every `push`.
- Lockfile, campaigns, org and group mirroring, feature worktrees, cross-repo search and a terminal dashboard.
- An MCP server for coding agents, and versioned JSON output for scripts, errors included.
- Imports from mani, gita, myrepos, meta, gitopolis and ghq.
