//! Repo selection: by name, path, tag expression, current folder, live git state, campaign or change set.

use crate::config::{Repo, Workspace};
use crate::{campaign, exec, git, graph};
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::PathBuf;

#[derive(clap::Args, Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(default)]
#[command(next_help_heading = "Repo selection")]
pub struct Selection {
    /// Repo name or glob (repeatable)
    #[arg(short = 'r', long = "repo", value_name = "NAME", global = true)]
    pub repos: Vec<String>,
    /// Tag expression: `svc && !legacy`, `(a || b) && c`; a comma means "or"
    #[arg(short = 't', long, value_name = "EXPR", global = true)]
    pub tags: Option<String>,
    /// Glob on the repo path, e.g. `services/*`
    #[arg(long, value_name = "GLOB", global = true)]
    pub path: Option<String>,
    /// Only repos containing, or inside, the current folder
    #[arg(long, global = true)]
    pub cwd: bool,
    /// Like --cwd, but only repos that are cloned
    #[arg(long, global = true)]
    pub here: bool,
    /// Only repos with uncommitted changes
    #[arg(long, global = true)]
    pub dirty: bool,
    /// Only repos with commits their upstream lacks
    #[arg(long, global = true)]
    pub ahead: bool,
    /// Only repos missing commits from their upstream
    #[arg(long, global = true)]
    pub behind: bool,
    /// Only repos currently on this branch
    #[arg(long, value_name = "BRANCH", global = true)]
    pub on_branch: Option<String>,
    /// Only repos with no commit for this long: 30d, 2w, 12h
    #[arg(long, value_name = "AGE", global = true)]
    pub stale: Option<String>,
    /// Only the repos of a campaign
    #[arg(long, value_name = "NAME", global = true)]
    pub campaign: Option<String>,
    /// Only repos changed since REF, plus everything that depends on them
    #[arg(long, value_name = "REF", global = true)]
    pub affected_since: Option<String>,
}

/// A selected repo with its resolved checkout folder.
#[derive(Clone, Debug)]
pub struct Selected {
    pub name: String,
    pub repo: Repo,
    pub dir: PathBuf,
}

/// Returns the repos matching every given filter, in name order.
pub fn select(ws: &Workspace, sel: &Selection, jobs: usize) -> Result<Vec<Selected>> {
    let tag_expr = sel.tags.as_deref().map(TagExpr::parse).transpose()?;
    let path_glob = sel.path.as_deref().map(glob::Pattern::new).transpose()?;
    let name_globs = sel.repos.iter().map(|n| glob::Pattern::new(n)).collect::<Result<Vec<_>, _>>()?;
    for name in &sel.repos {
        if !name.contains(['*', '?', '[']) && !ws.config.repos.contains_key(name) {
            bail!("unknown repo `{name}`");
        }
    }
    let campaign_repos: Option<BTreeSet<String>> =
        sel.campaign.as_deref().map(|c| campaign::load(ws, c)).transpose()?.map(|c| c.repos.into_iter().collect());
    let cwd = if sel.cwd || sel.here { Some(std::env::current_dir()?.canonicalize()?) } else { None };

    let mut selected: Vec<Selected> = ws
        .config
        .repos
        .iter()
        .filter(|(name, repo)| {
            (name_globs.is_empty() || name_globs.iter().any(|g| g.matches(name)))
                && tag_expr.as_ref().is_none_or(|e| e.matches(&repo.tags))
                && path_glob.as_ref().is_none_or(|g| g.matches(&repo.path))
                && campaign_repos.as_ref().is_none_or(|c| c.contains(*name))
        })
        .map(|(name, repo)| Selected { name: name.clone(), repo: repo.clone(), dir: ws.repo_dir(repo) })
        .filter(|s| !sel.here || s.dir.join(".git").exists())
        .filter(|s| {
            cwd.as_ref().is_none_or(|cwd| {
                let dir = s.dir.canonicalize().unwrap_or_else(|_| s.dir.clone());
                dir.starts_with(cwd) || cwd.starts_with(&dir)
            })
        })
        .collect();

    // Live-state filters can't look at repos that aren't on disk; say so instead of dropping them silently.
    if sel.dirty || sel.ahead || sel.behind || sel.on_branch.is_some() || sel.stale.is_some() {
        let listed = selected.len();
        selected.retain(|s| s.dir.join(".git").exists());
        let missing = listed - selected.len();
        if missing > 0 {
            eprintln!("note: {missing} repo(s) not cloned, so --dirty, --ahead, --behind, --on-branch and --stale skip them; `regatta sync` clones them");
        }
    }
    if sel.dirty || sel.ahead || sel.behind || sel.on_branch.is_some() {
        let statuses = exec::par_map(jobs, &selected, |s| git::status(&s.name, &s.dir));
        let mut keep = statuses.iter().map(|st| {
            st.cloned
                && (!sel.dirty || st.dirty)
                && (!sel.ahead || st.ahead > 0)
                && (!sel.behind || st.behind > 0)
                && sel.on_branch.as_ref().is_none_or(|b| st.branch.as_ref() == Some(b))
        });
        selected.retain(|_| keep.next().unwrap_or(false));
    }
    if let Some(age) = &sel.stale {
        let min_secs = parse_age(age)?;
        let ages = exec::par_map(jobs, &selected, |s| git::last_commit_age_secs(&s.dir));
        let mut keep = ages.iter().map(|a| a.is_some_and(|a| a >= min_secs));
        selected.retain(|_| keep.next().unwrap_or(false));
    }
    if let Some(base) = &sel.affected_since {
        let affected = graph::affected_since(ws, base, jobs);
        selected.retain(|s| affected.contains(&s.name));
    }
    Ok(selected)
}

/// Parses `30d`, `2w`, `12h`, `45m` or a bare number of days into seconds.
pub fn parse_age(text: &str) -> Result<u64> {
    let text = text.trim();
    let (number, unit) = match text.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((i, _)) => text.split_at(i),
        None => (text, "d"),
    };
    let number: u64 = number.parse().with_context(|| format!("invalid age `{text}`"))?;
    let unit_secs = match unit {
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        "w" => 604_800,
        _ => bail!("invalid age unit in `{text}`; use m, h, d or w"),
    };
    Ok(number * unit_secs)
}

/// Boolean expression over repo tags.
#[derive(Debug, PartialEq)]
pub enum TagExpr {
    Tag(String),
    Not(Box<TagExpr>),
    And(Box<TagExpr>, Box<TagExpr>),
    Or(Box<TagExpr>, Box<TagExpr>),
}

impl TagExpr {
    /// Grammar: `or := and (("||" | ",") and)*`, `and := unary ("&&" unary)*`,
    /// `unary := "!" unary | "(" or ")" | tag`.
    pub fn parse(text: &str) -> Result<TagExpr> {
        let tokens = tokenize(text)?;
        let mut pos = 0;
        let expr = parse_or(&tokens, &mut pos)?;
        if pos != tokens.len() {
            bail!("unexpected `{}` in tag expression `{text}`", tokens[pos]);
        }
        Ok(expr)
    }

    pub fn matches(&self, tags: &[String]) -> bool {
        match self {
            TagExpr::Tag(t) => tags.iter().any(|x| x == t),
            TagExpr::Not(e) => !e.matches(tags),
            TagExpr::And(a, b) => a.matches(tags) && b.matches(tags),
            TagExpr::Or(a, b) => a.matches(tags) || b.matches(tags),
        }
    }
}

fn tokenize(text: &str) -> Result<Vec<String>> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if "(),!".contains(c) {
            tokens.push(c.to_string());
            i += 1;
        } else if (c == '&' || c == '|') && chars.get(i + 1) == Some(&c) {
            tokens.push(format!("{c}{c}"));
            i += 2;
        } else if c.is_alphanumeric() || "_-./:@".contains(c) {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || "_-./:@".contains(chars[i])) {
                i += 1;
            }
            tokens.push(chars[start..i].iter().collect());
        } else {
            bail!("unexpected `{c}` in tag expression `{text}`");
        }
    }
    Ok(tokens)
}

fn parse_or(tokens: &[String], pos: &mut usize) -> Result<TagExpr> {
    let mut left = parse_and(tokens, pos)?;
    while matches!(tokens.get(*pos).map(String::as_str), Some("||" | ",")) {
        *pos += 1;
        left = TagExpr::Or(Box::new(left), Box::new(parse_and(tokens, pos)?));
    }
    Ok(left)
}

fn parse_and(tokens: &[String], pos: &mut usize) -> Result<TagExpr> {
    let mut left = parse_unary(tokens, pos)?;
    while tokens.get(*pos).map(String::as_str) == Some("&&") {
        *pos += 1;
        left = TagExpr::And(Box::new(left), Box::new(parse_unary(tokens, pos)?));
    }
    Ok(left)
}

fn parse_unary(tokens: &[String], pos: &mut usize) -> Result<TagExpr> {
    let token = tokens.get(*pos).context("tag expression ends too early")?;
    *pos += 1;
    match token.as_str() {
        "!" => Ok(TagExpr::Not(Box::new(parse_unary(tokens, pos)?))),
        "(" => {
            let inner = parse_or(tokens, pos)?;
            if tokens.get(*pos).map(String::as_str) != Some(")") {
                bail!("missing `)` in tag expression");
            }
            *pos += 1;
            Ok(inner)
        }
        "&&" | "||" | "," | ")" => bail!("unexpected `{token}` in tag expression"),
        tag => Ok(TagExpr::Tag(tag.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn tag_expressions() {
        let e = TagExpr::parse("svc && !legacy").unwrap();
        assert!(e.matches(&tags(&["svc"])));
        assert!(!e.matches(&tags(&["svc", "legacy"])));
        let e = TagExpr::parse("(a || b) && c").unwrap();
        assert!(e.matches(&tags(&["b", "c"])));
        assert!(!e.matches(&tags(&["a"])));
        let e = TagExpr::parse("a,b").unwrap();
        assert!(e.matches(&tags(&["b"])));
        // && binds tighter than ||
        let e = TagExpr::parse("a || b && c").unwrap();
        assert!(e.matches(&tags(&["a"])));
        assert!(TagExpr::parse("a &&").is_err());
        assert!(TagExpr::parse("(a").is_err());
        assert!(TagExpr::parse("a b").is_err());
    }

    #[test]
    fn ages() {
        assert_eq!(parse_age("30d").unwrap(), 30 * 86_400);
        assert_eq!(parse_age("2w").unwrap(), 14 * 86_400);
        assert_eq!(parse_age("7").unwrap(), 7 * 86_400);
        assert!(parse_age("3y").is_err());
    }
}
