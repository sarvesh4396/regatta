//! Terminal dashboard: live status of every repo, with a shell, editor or command one key away.

use crate::config::Workspace;
use crate::exec::{self, Job, RunOpts, Show};
use crate::git::RepoStatus;
use crate::select::Selected;
use crate::workspace;
use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Paragraph, Row, Table, TableState};
use ratatui::{DefaultTerminal, Frame};
use std::process::Command;
use std::time::{Duration, Instant};

// ponytail: polls every few seconds instead of watching files; add `notify` if large workspaces need it.
const REFRESH_EVERY: Duration = Duration::from_secs(3);
const LOG_LINES: usize = 200;
const HELP: &str = "↑/↓ move  r refresh  enter shell  e editor  : run command or task  q quit";

struct App<'a> {
    ws: &'a Workspace,
    selected: &'a [Selected],
    jobs: usize,
    statuses: Vec<RepoStatus>,
    table: TableState,
    input: Option<String>,
    log: Vec<String>,
    refreshed: Instant,
}

impl App<'_> {
    fn refresh(&mut self) {
        self.statuses = workspace::status(self.selected, self.jobs);
        self.refreshed = Instant::now();
    }

    fn current(&self) -> Option<&Selected> {
        let i = self.table.selected()?.min(self.selected.len().checked_sub(1)?);
        self.selected.get(i)
    }

    /// Runs a task (by name) or a shell command in the highlighted repo and appends its output to the log.
    fn run_command(&mut self, text: &str) {
        let Some(repo) = self.current().cloned() else { return };
        let job = match self.ws.config.tasks.get(text) {
            Some(task) => Job { cmd: task.cmd.clone(), shell: task.shell.clone(), env: task.env.clone(), cache_as: None },
            None => Job { cmd: text.to_string(), shell: None, env: Default::default(), cache_as: None },
        };
        let opts = RunOpts { jobs: 1, fail_fast: false, timeout: None, show: Show::Nothing, ordered: false, remote: None };
        self.log.push(format!("$ [{}] {text}", repo.name));
        match exec::run(self.ws, std::slice::from_ref(&repo), &job, &opts) {
            Ok(results) => {
                for r in results {
                    self.log.extend(format!("{}{}", r.stdout, r.stderr).lines().map(str::to_string));
                    self.log.push(if r.ok { "✓ done".into() } else { format!("✗ failed (exit {:?})", r.exit_code) });
                }
            }
            Err(e) => self.log.push(format!("✗ {e:#}")),
        }
        let excess = self.log.len().saturating_sub(LOG_LINES);
        self.log.drain(..excess);
        self.refresh();
    }
}

pub fn run(ws: &Workspace, selected: &[Selected], jobs: usize) -> Result<()> {
    let mut terminal = ratatui::init();
    let mut app = App {
        ws,
        selected,
        jobs,
        statuses: Vec::new(),
        table: TableState::default().with_selected(0),
        input: None,
        log: Vec::new(),
        refreshed: Instant::now(),
    };
    app.refresh();
    let result = event_loop(&mut terminal, &mut app);
    ratatui::restore();
    result
}

fn event_loop(terminal: &mut DefaultTerminal, app: &mut App) -> Result<()> {
    loop {
        terminal.draw(|frame| draw(frame, app))?;
        if app.refreshed.elapsed() >= REFRESH_EVERY {
            app.refresh();
        }
        if !event::poll(Duration::from_millis(250))? {
            continue;
        }
        let Event::Key(key) = event::read()? else { continue };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        if let Some(input) = &mut app.input {
            match key.code {
                KeyCode::Esc => app.input = None,
                KeyCode::Enter => {
                    let text = app.input.take().unwrap_or_default();
                    if !text.trim().is_empty() {
                        app.run_command(text.trim());
                    }
                }
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char(c) => input.push(c),
                _ => {}
            }
            continue;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
            KeyCode::Down | KeyCode::Char('j') => app.table.select_next(),
            KeyCode::Up | KeyCode::Char('k') => app.table.select_previous(),
            KeyCode::Char('r') => app.refresh(),
            KeyCode::Char(':') | KeyCode::Char('x') => app.input = Some(String::new()),
            KeyCode::Enter | KeyCode::Char('e') => {
                let Some(repo) = app.current().cloned() else { continue };
                let program = if key.code == KeyCode::Enter {
                    std::env::var("SHELL").unwrap_or_else(|_| if cfg!(windows) { "cmd".into() } else { "sh".into() })
                } else {
                    std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| "vi".into())
                };
                ratatui::restore();
                let mut command = Command::new(&program);
                if key.code != KeyCode::Enter {
                    command.arg(".");
                }
                let status = command.current_dir(&repo.dir).status();
                *terminal = ratatui::init();
                if let Err(e) = status {
                    app.log.push(format!("✗ cannot start {program}: {e}"));
                }
                app.refresh();
            }
            _ => {}
        }
    }
}

fn draw(frame: &mut Frame, app: &mut App) {
    let [top, bottom, footer] =
        Layout::vertical([Constraint::Min(5), Constraint::Length(10), Constraint::Length(1)]).areas(frame.area());
    let rows = app.statuses.iter().map(|st| Row::new(workspace::status_row(st)));
    let widths = [Constraint::Percentage(30), Constraint::Percentage(25), Constraint::Percentage(20), Constraint::Percentage(25)];
    let dirty = app.statuses.iter().filter(|s| s.dirty).count();
    let title = format!(" regatta · {} repos · {dirty} dirty ", app.statuses.len());
    let table = Table::new(rows, widths)
        .header(Row::new(workspace::STATUS_HEADERS).style(Style::new().add_modifier(Modifier::BOLD)))
        .block(Block::bordered().title(title))
        .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED));
    frame.render_stateful_widget(table, top, &mut app.table);

    let visible = bottom.height.saturating_sub(2) as usize;
    let log: Vec<Line> = app.log.iter().skip(app.log.len().saturating_sub(visible)).map(|l| Line::raw(l.as_str())).collect();
    frame.render_widget(Paragraph::new(log).block(Block::bordered().title(" output ")), bottom);

    let footer_text = match &app.input {
        Some(input) => format!(":{input}▏"),
        None => HELP.to_string(),
    };
    frame.render_widget(Paragraph::new(footer_text), footer);
}
