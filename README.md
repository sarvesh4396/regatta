# regatta

A fast, single-binary workspace for many git repos, built for humans and coding agents alike.

![regatta showing the status of five repos, pulling them, and running git commands in each](docs/demo/demo.gif)

**Try it with no setup:** run `regatta status` in any folder of git repos.

**Using mani? Run `regatta import mani.yaml`.** gita, myrepos, meta, gitopolis and ghq users: see [Switching](#switching-from-another-tool).

regatta covers the whole multi-repo lifecycle in one tool: clone → status → run tasks → branch across repos → linked PRs → merge in dependency order. It also has a lockfile, a live dashboard, and an MCP server for coding agents.

```console
$ regatta status
REPO  BRANCH  UPSTREAM    CHANGES
api   feat-x  ↑1          ~2 ?1
lib   feat-x  up to date  clean
web   main    ↓3          clean
3 repos: 1 dirty, 1 ahead, 1 behind

$ regatta -t svc run test          # in dependency order: lib, then api, then web
$ regatta --dirty exec -- git diff --stat
$ regatta propose --title "Bump logging to v2"   # one PR per repo, cross-linked
```

## Install

```sh
# macOS and Linux, with Homebrew
brew install sarvesh4396/tap/regatta

# macOS and Linux, without it
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/sarvesh4396/regatta/releases/latest/download/regatta-installer.sh | sh

# Windows
powershell -ExecutionPolicy Bypass -c "irm https://github.com/sarvesh4396/regatta/releases/latest/download/regatta-installer.ps1 | iex"

# With Rust installed
cargo install --locked regatta
```

Runs on macOS and Linux. The ready-made Linux builds need glibc 2.35 or newer (Ubuntu 22.04, Debian 12); on older systems or Alpine, build it with `cargo install`. On Windows, CI runs only the unit tests so far, so treat it as experimental.

You need `git` on `PATH`. The PR, promote and mirror commands also need the forge's CLI, logged in: [`gh`](https://cli.github.com/) for GitHub, [`glab`](https://gitlab.com/gitlab-org/cli) for GitLab (including self-hosted instances).

Optional shell setup (`rcd <repo>` to jump into a repo, `rgt` as a short alias):

```sh
eval "$(regatta shell-init zsh)"              # or bash; fish: regatta shell-init fish | source
git config --global alias.rgt '!regatta'      # `git rgt status` works too
regatta completions zsh > ~/.zfunc/_regatta   # bash, zsh, fish, powershell, elvish
regatta man > regatta.1
```

## Quick start

```sh
cd ~/src
regatta status                          # every repo at a glance
regatta status -v                       # each repo in turn: changed files, unpushed and incoming commits
regatta -q status                       # only repos with changes, or out of step with their upstream
regatta pull                            # fetch everything and fast-forward what is safe to (same as `sync`)
regatta exec -v -- git log --oneline -3 # any command, one block of output per repo
regatta -C team.code-workspace pull     # the repos in a VS Code workspace's folders
```

None of that needs a config. Without one, regatta uses the repo you're in, or else every repo up to 3 folders below the current one, and tells you which.

Run `regatta init` to write those repos to `regatta.toml` once you want tags, tasks, dependency order, a branch model, a lockfile or repos that clone themselves on a new machine. From then on commands work anywhere inside that folder: regatta finds `regatta.toml` by walking up, the way git finds `.git`.

## Configuration

`regatta.toml` at the workspace root, or `.regatta.toml` if you'd rather keep it hidden, as in a home folder (a full example with every option: [examples/regatta.toml](examples/regatta.toml)):

```toml
[workspace]
jobs = 16                          # repos processed at once (default: 2 × CPUs)
forge = "gitlab"                   # "github" or "gitlab"; else guessed from each repo's URL
discover = true                    # also use repos found on disk that aren't listed here (default: false)

[branches]                         # the workspace's branch model (optional)
main = "develop"                   # feature branches start here and ship here
perennial = ["develop", "staging", "production"]
promote = ["develop", "staging", "production"]
sync_strategy = "rebase"           # or "merge"

[hooks]                            # run in the repo folder; a repo's own hooks win
post_clone = "npm ci"
pre_push = "make lint"

[repo.lib]
path = "libs/lib"
url = "git@github.com:acme/lib.git"
tags = ["core"]
mirrors = ["git@gitlab.com:acme/lib.git"]   # copies of origin; `mirror --push` overwrites their branches and tags
mirror_on_push = true              # `push` also sends the current branch to them (default: false)

[repo.api]
path = "services/api"
url = "git@github.com:acme/api.git"
tags = ["svc", "go"]
depends_on = ["lib"]               # run order, and --affected-since
forge = "github"                   # per-repo override
env = { GOFLAGS = "-mod=mod" }
branches = { main = "main", promote = ["main", "prod"] }   # per-repo override

[task.test]
cmd = "make test"
description = "Unit tests"
cache = true                       # skip repos whose tree is unchanged since the last pass

[task.fmt]
cmd = "gofmt -l ."
shell = "bash"                     # sh by default; cmd on Windows; pwsh works too

[remote.box]                       # run tasks on another machine over ssh
host = "me@dev-box"
root = "~/src"

[[mirror]]                         # keep a folder in step with a GitHub org or GitLab group
source = "gitlab:acme/platform"    # or "github:acme"; GitLab subgroups included
host = "gitlab.example.com"        # self-hosted instance (default: the CLI's configured host)
protocol = "https"                 # or "ssh" (default)
path = "platform"                  # folder to mirror into (default: the org/group name)
include = ["^svc-"]
exclude = ["-archive$"]
on_deleted = "archive"             # or "keep", "delete"
bare = false                       # true = `git clone --mirror` backups instead of checkouts
push_to = "git@backup.example:acme"   # `mirror --push` sends each repo to <push_to>/<name>.git
```

Repo paths are relative to `regatta.toml`'s folder, absolute, or start with `~/` for your home folder.

`regatta init`, `import` and `mirror` add entries without disturbing your comments or layout. A misspelled key is an error, not silently ignored.

Defaults for all your workspaces go in `~/.config/regatta/config.toml` (or under `$XDG_CONFIG_HOME`). The file is optional, and a workspace's own `regatta.toml` wins:

```toml
[workspace]
jobs = 8
forge = "github"                   # turns off guessing from the URL, so only if all your repos are on one forge

[task.recent]                      # a workspace task of the same name replaces it
cmd = "git log --oneline -5"
```

Only `jobs`, `forge` and tasks are allowed there. Branch models and hooks belong to a workspace, so that a personal default can't push to a repo nobody set up for it.

A repo may sit inside another repo's folder: give it its own entry, and `sync` clones the outer one first. `init` doesn't look inside repos, so add such entries by hand. For git submodules, set `post_clone = "git submodule update --init --recursive"`.

## Choosing repos

Every command takes the same selection flags, and they combine:

| Flag | Selects |
| --- | --- |
| `-r api -r 'web-*'` | names or globs |
| `-t 'svc && !legacy'` | a tag expression: `&&`, `\|\|`, `!` and parentheses; a comma means "or" |
| `--path 'services/*'` | a glob on the repo path |
| `--cwd` | the repo you're in, or the repos under the current folder |
| `--here` | like `--cwd`, but only repos that are cloned |
| `--dirty`, `--ahead`, `--behind` | live git state |
| `--on-branch feat-x` | repos currently on a branch |
| `--stale 30d` | no commit for 30 days (`h`, `d`, `w` also work) |
| `--affected-since main` | repos changed since `main`, plus everything that depends on them |
| `--campaign NAME` | the repos of a campaign |

## Commands

| Area | Commands |
| --- | --- |
| Workspace | `init`, `import`, `sync` / `pull` `[--partial] [--depth N] [--single-branch] [--update]`, `status`, `list`, `graph`, `path`, `tui` |
| Running things | `exec -- CMD`, `run TASK` (dependency order, `--no-order` to skip), with `--fail-fast`, `--timeout SECS`, `--remote NAME`, `--ordered` |
| Branches across repos | `branch new/switch`, `commit [-a] -m`, `push` |
| Branch model | `setup` (create the configured branches missing on origin), `hack NAME`, `sync --update`, `ship [--keep]`, `promote TARGET [--ff]`, `drift [--fetch] [--fix]` |
| Pull/merge requests | `propose` / `pr open`, `pr status` (PR/MR, review and CI board), `pr merge` (dependency order, stops at the first failure). GitHub and GitLab |
| Reproducibility | `lock`, `lock restore`, `lock diff` |
| Fleet changes | `campaign new NAME --grep REGEX`, `campaign list`, then `--campaign NAME` on any command |
| Mirrors | `mirror [--push]` (GitHub orgs, GitLab groups, and each repo's own `mirrors`) |
| Agents | `serve --mcp`, `feature new/list/rm` |
| Search | `grep PATTERN [-i] [-F]` |
| Extending | any `regatta-NAME` on `PATH` runs as `regatta NAME`, with `REGATTA_ROOT` set; otherwise a git alias `NAME` runs as `git NAME` in each selected repo (built-in commands win, `--dry-run` shows what it would run) |

Global flags: `-v` (each repo in full), `-q` (only what needs attention), `-C DIR` (run as if in DIR), `-j N`, `-o stream|table|json|jsonl`, `--json`, `--dry-run` (describes pushes, PRs and other remote changes instead of making them).

Every option of every command: [docs/CLI.md](docs/CLI.md).

Exit codes: 0 when every repo succeeded, 1 when any failed (or `lock diff` / `drift` found differences), 2 for usage or config errors.

## For coding agents

Agents break in multi-repo setups: shell state is lost between tool calls, paths get built wrong, and repos drift apart. regatta gives them two things:

**An MCP server.** `regatta serve --mcp` speaks the Model Context Protocol over stdio. Its tools are `list_repos`, `status`, `exec`, `run_task`, `grep`, `branch_new`, `commit`, `push`, `feature_new`, `graph`, `lock`, `lock_diff` and `pr_status`. Every tool accepts the selection arguments (`repos`, `tags`, `dirty`, `on_branch`, `affected_since`, `campaign`).

```sh
claude mcp add regatta -- regatta -C ~/src serve --mcp
```

**Feature worktrees.** `regatta -t svc feature new agent-1` creates one git worktree per repo on branch `agent-1` under `.features/agent-1/`, with its own `regatta.toml`. An agent works there without touching your checkouts. `regatta feature rm agent-1` removes the worktrees and keeps the branches.

**Stable JSON.** Every command that reports something takes `--json` and prints `{"schema_version": 1, "data": [...]}`. When the command itself can't run (exit code 2) it prints `{"schema_version": 1, "error": "..."}` instead; mistyped flags are still reported as text. Breaking changes bump `schema_version`.

## Recipes

```sh
# What did I leave unfinished?
regatta --dirty status
regatta --ahead exec -- git log --oneline @{u}..

# Start a cross-repo feature, then ship it
regatta -r api -r web hack feat-login
regatta --on-branch feat-login commit -a -m "Add login"
regatta --on-branch feat-login propose --title "Login" --body "Adds login to api and web"
regatta --on-branch feat-login pr status
regatta --on-branch feat-login pr merge

# Test only what a change can break
regatta --affected-since origin/main run test

# Share a known-good state, then reproduce it on another machine
regatta lock && git add regatta.lock && git commit -m "Pin workspace"
regatta lock restore

# Promote develop → staging everywhere, and catch hotfixes never merged back
regatta promote staging --ff
regatta drift --fetch
regatta drift --fix            # merge them back, without checking anything out

# Two-way sync of development and main, with promote = ["development", "main"]
regatta drift --fix && regatta promote main --ff

# Keep copies of some repos on another host (their `mirrors` in regatta.toml)
regatta --dry-run mirror --push
regatta -r lib mirror --push   # only lib's mirrors

# A fleet-wide change, turbolift style
regatta campaign new log4j --grep 'log4j-core'
regatta --campaign log4j exec -- sed -i '' 's/2.14.1/2.17.1/' pom.xml
regatta --campaign log4j commit -a -m "Bump log4j" && regatta --campaign log4j propose --title "Bump log4j"

# Fresh laptop
regatta sync --partial

# Find a symbol everywhere
regatta grep -F 'func ParseConfig' --json
```

## Switching from another tool

| From | Run |
| --- | --- |
| mani | `regatta import mani.yaml` (projects, tags and tasks) |
| gita | `regatta import gita` (reads `~/.config/gita/repos.csv`) |
| myrepos | `regatta import mr` (reads `~/.mrconfig`) |
| meta | `regatta import .meta` |
| gitopolis | `regatta import .gitopolis.toml` (with tags and origin URLs) |
| ghq, or any folder of clones | `regatta import ghq`, or `regatta import ~/src` |
| VS Code multi-root workspace | `regatta -C team.code-workspace status` (folders that are repos, hold repos, or sit inside one) |

## How it compares

All of these are good tools, and regatta borrows ideas from each of them.

| | regatta | mani | gita | gfold | multi-gitter |
| --- | --- | --- | --- | --- | --- |
| Run tasks across repos | ✓ | ✓ | ✓ | – | script per repo |
| Status across repos | ✓ | – | ✓ | ✓ | – |
| Tag expressions and state filters | ✓ | tags | groups | – | – |
| Dependency order and `--affected-since` | ✓ | – | – | – | – |
| Cross-repo branches, linked PRs/MRs, ordered merge | ✓ (GitHub, GitLab) | – | – | – | PRs, many forges |
| Org/group mirroring with archive and backup push | ✓ (GitHub, GitLab) | import only | – | – | – |
| Lockfile | ✓ | – | – | – | – |
| MCP server and feature worktrees | ✓ | – | – | – | – |
| Imports other tools' configs | ✓ | – | – | – | – |
| Language | Rust | Go | Python | Rust | Go |

## Performance

`status` across generated repos (20 files each, every tenth dirty), mean of 5 runs with [hyperfine](https://github.com/sharkdp/hyperfine). Same concurrency (20) for regatta and mani.

regatta 0.1.0 on macOS, 10-core Apple M4:

| Repos | regatta | mani 0.35 | gita 0.16 | gfold 2026.9 |
| --- | --- | --- | --- | --- |
| 100 | 26 ms | 168 ms | 1.08 s | 29 ms |
| 500 | 123 ms | 847 ms | 5.83 s | 113 ms |
| 1,000 | 240 ms | 2.18 s | 10.3 s | 184 ms |

regatta reads status in-process with [gitoxide](https://github.com/GitoxideLabs/gitoxide), so it starts no process per repo. It is 6–9× faster than mani and 40–47× faster than gita. gfold, which reports only clean or unclean, is about as fast up to 500 repos and 1.3× faster at 1,000. regatta also counts staged, modified, untracked and conflicted files, ahead/behind and stashes.

Status output matches `git status` (a unit test compares the two across 14 repo states). Repos that gitoxide doesn't cover yet go through `git status` instead: submodules, sparse checkouts, and branches whose upstream is a local branch. Set `REGATTA_GIT_STATUS=cli` to use `git status` everywhere.

Reproduce: `bench/bench.sh 100 500 1000` with the tools on `PATH`, or, on Linux, `docker build -f bench/Dockerfile -t regatta-bench . && docker run --rm -v "$PWD/results:/results" regatta-bench`.

## Roadmap

Not built yet, in rough order:

- Gitea/Forgejo and Bitbucket.
- A file-watching TUI (it polls every 3 s today).
- Packages for Scoop and winget.
- A docs site and a JSON Schema for `regatta.toml`.
- Nushell completions and a WASM plugin API.

svn, hg and other VCSs are out of scope; myrepos covers them.

## Development

```sh
cargo test        # unit tests, plus end-to-end tests on throwaway local repos
```

The end-to-end tests in `tests/cli.rs` build bare "remote" repos in a temp folder, so `sync`, `push`, `lock restore` and `promote` run against real git without the network. Fake `gh`, `glab` and `ssh` scripts on `PATH` cover the PR/MR board, mirroring and remote targets. Their output shapes come from a real GitLab CE instance, against which mirror, propose, the board, ordered merge, promote, drift and push mirroring were also run end to end.

## License

MIT or Apache-2.0, at your option.
