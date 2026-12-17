//! Rendering helpers: output modes, JSON envelope, plain tables and terminal colour.

use serde::Serialize;
use std::io::IsTerminal;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// Version of the JSON envelope and payload shapes; bump on breaking changes.
pub const JSON_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, clap::ValueEnum)]
pub enum Output {
    /// Each command's natural format (stream for exec/run, table elsewhere).
    #[default]
    Auto,
    Stream,
    Table,
    Json,
    Jsonl,
}

impl Output {
    pub fn is_json(self) -> bool {
        matches!(self, Output::Json | Output::Jsonl)
    }
}

/// `{"schema_version": N, "data": ...}`.
pub fn envelope<T: Serialize>(data: &T) -> serde_json::Value {
    serde_json::json!({ "schema_version": JSON_SCHEMA_VERSION, "data": data })
}

/// Prints `items` as one JSON envelope, or one JSON object per line for `Jsonl`.
pub fn print_json<T: Serialize>(output: Output, items: &[T]) {
    if output == Output::Jsonl {
        for item in items {
            println!("{}", serde_json::to_string(item).expect("serializable"));
        }
    } else {
        println!("{}", serde_json::to_string_pretty(&envelope(&items)).expect("serializable"));
    }
}

/// Prints a failure of the whole command as `{"schema_version": N, "error": ...}` on one line.
pub fn print_json_error(error: &anyhow::Error) {
    println!("{}", serde_json::json!({ "schema_version": JSON_SCHEMA_VERSION, "error": format!("{error:#}") }));
}

/// Left-aligned columns; only the last column may span several lines.
pub fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let last = headers.len() - 1;
    let mut widths: Vec<usize> = headers.iter().map(|h| h.len()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate().take(last) {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }
    let indent: usize = widths[..last].iter().map(|w| w + 2).sum();
    let mut text = String::new();
    let header_cells: Vec<String> = headers.iter().map(|h| h.to_string()).collect();
    for row in std::iter::once(&header_cells).chain(rows) {
        let mut line = String::new();
        for (i, cell) in row.iter().enumerate().take(last) {
            line.push_str(&format!("{cell:<w$}  ", w = widths[i]));
        }
        let mut last_lines = row[last].lines();
        line.push_str(last_lines.next().unwrap_or(""));
        text.push_str(line.trim_end());
        text.push('\n');
        for more in last_lines {
            text.push_str(&format!("{:indent$}{more}\n", ""));
        }
    }
    text
}

/// Whether per-repo operations print a line as each repo finishes. Off unless the CLI turns it on,
/// so front ends that own stdout (the MCP server) stay silent.
static LIVE: AtomicBool = AtomicBool::new(false);

pub fn enable_live() {
    LIVE.store(true, Ordering::Relaxed);
}

pub fn is_live() -> bool {
    LIVE.load(Ordering::Relaxed)
}

pub fn stdout_is_terminal() -> bool {
    std::io::stdout().is_terminal()
}

/// Prefixes every line of `text` with two spaces, for the body of a repo's block.
pub fn indent(text: &str) -> String {
    text.lines().map(|line| format!("  {line}\n")).collect()
}

/// `── repo ── detail`, the heading of a repo's block in verbose output.
pub fn heading(repo: &str, detail: &str) -> String {
    format!("── {} ── {detail}\n", paint(repo, repo_color(repo)))
}

pub fn color_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("NO_COLOR").is_none() && stdout_is_terminal())
}

/// Wraps `text` in an ANSI SGR code when colour is enabled.
pub fn paint(text: &str, sgr: &str) -> String {
    if color_enabled() { format!("\x1b[{sgr}m{text}\x1b[0m") } else { text.to_string() }
}

/// A stable colour per repo name, so its lines are easy to follow in a stream.
pub fn repo_color(name: &str) -> &'static str {
    const COLORS: [&str; 6] = ["36", "32", "33", "35", "34", "96"];
    COLORS[name.bytes().map(usize::from).sum::<usize>() % COLORS.len()]
}

#[cfg(test)]
mod tests {
    #[test]
    fn table_aligns_and_indents_multiline_last_column() {
        let text = super::table(&["A", "B"], &[vec!["long-name".into(), "x\ny".into()]]);
        assert_eq!(text, "A          B\nlong-name  x\n           y\n");
    }
}
