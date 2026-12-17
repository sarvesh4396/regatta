//! Search tracked files across every repo with `git grep`.

use crate::exec;
use crate::select::Selected;
use anyhow::{bail, Result};
use serde::Serialize;

#[derive(Serialize, Debug)]
pub struct Match {
    pub repo: String,
    pub file: String,
    pub line: u64,
    pub text: String,
}

pub struct GrepOpts {
    pub ignore_case: bool,
    /// Treat the pattern as a fixed string rather than a regex.
    pub fixed: bool,
}

/// All matches of `pattern` in the tracked files of every selected repo, grouped by repo.
pub fn grep(selected: &[Selected], pattern: &str, opts: &GrepOpts, jobs: usize) -> Result<Vec<Match>> {
    let per_repo = exec::par_map(jobs, selected, |s| -> Result<Vec<Match>> {
        if !s.dir.exists() {
            return Ok(vec![]);
        }
        let mut args = vec!["grep", "-n", "-I", "--no-color", "--full-name", "-z", if opts.fixed { "-F" } else { "-E" }];
        if opts.ignore_case {
            args.push("-i");
        }
        args.extend(["-e", pattern]);
        let output = std::process::Command::new("git").args(&args).current_dir(&s.dir).output()?;
        match output.status.code() {
            Some(0) => Ok(parse(&s.name, &String::from_utf8_lossy(&output.stdout))),
            Some(1) => Ok(vec![]),
            _ => bail!("{}: {}", s.name, String::from_utf8_lossy(&output.stderr).trim()),
        }
    });
    let mut matches = Vec::new();
    for repo_matches in per_repo {
        matches.extend(repo_matches?);
    }
    Ok(matches)
}

/// Parses `file\0line\0text` lines from `git grep -n -z` (so file names may contain colons).
fn parse(repo: &str, out: &str) -> Vec<Match> {
    out.lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\0');
            let (file, number, text) = (fields.next()?, fields.next()?, fields.next()?);
            Some(Match { repo: repo.to_string(), file: file.to_string(), line: number.parse().ok()?, text: text.to_string() })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_git_grep_lines() {
        let matches = super::parse("api", "src/a:b.rs\u{0}12\u{0}let x = 1; // a:b\nREADME.md\u{0}3\u{0}hi\n");
        assert_eq!(matches.len(), 2);
        assert_eq!((matches[0].file.as_str(), matches[0].line), ("src/a:b.rs", 12));
        assert_eq!(matches[0].text, "let x = 1; // a:b");
    }
}
