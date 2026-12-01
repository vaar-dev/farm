//! Registering and unregistering repositories.

use anyhow::{Result, bail};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui_textarea::TextArea;

use super::board::truncate;
use super::form::{set_focused, text_area};
use super::{ACCENT, Action, BOLD, Confirm, DIM, ERROR, Outcome, is_ctrl, one_line};
use crate::farm::{Farm, Repo};

pub struct RepoList {
    repos: Vec<Repo>,
    cursor: usize,
    /// The repository being typed, while adding one.
    input: Option<TextArea<'static>>,
    error: Option<String>,
}

impl RepoList {
    pub fn open(farm: &Farm) -> Result<RepoList> {
        Ok(RepoList { repos: farm.repos()?, cursor: 0, input: None, error: None })
    }

    /// Shows the outcome of a change.
    pub fn reload(&mut self, farm: &Farm, result: Result<()>) {
        match result.and_then(|()| farm.repos()) {
            Ok(repos) => {
                self.repos = repos;
                self.error = None;
                self.cursor = self.cursor.min(self.repos.len().saturating_sub(1));
            }
            Err(e) => self.error = Some(format!("{e:#}")),
        }
    }

    pub fn paste(&mut self, text: &str) {
        if let Some(input) = &mut self.input {
            input.insert_str(one_line(text));
        }
    }

    pub fn key(&mut self, key: KeyEvent, farm: &Farm) -> Outcome {
        if let Some(input) = &mut self.input {
            match key.code {
                KeyCode::Esc => self.input = None,
                KeyCode::Enter => {
                    let result = add(farm, &input.lines().join(" "));
                    if result.is_ok() {
                        self.input = None;
                    }
                    self.reload(farm, result);
                }
                _ if is_ctrl(&key, 'm') || is_ctrl(&key, 'j') => {}
                _ => drop(input.input(key)),
            }
            return Outcome::Stay;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q' | 'r') => return Outcome::Close,
            KeyCode::Char('j') | KeyCode::Down => {
                self.cursor = (self.cursor + 1).min(self.repos.len().saturating_sub(1));
            }
            KeyCode::Char('k') | KeyCode::Up => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Char('a' | 'n') => {
                self.error = None;
                self.input = Some(text_area("", "URL [name]"));
            }
            KeyCode::Char('x') => {
                if let Some(Repo { name, .. }) = self.repos.get(self.cursor) {
                    let text = format!("Unregister {name}? Existing workspaces keep their clones.");
                    let action = Action::Unregister(name.clone());
                    return Outcome::Confirm(Confirm { lines: vec![text.into()], action });
                }
            }
            _ => {}
        }
        Outcome::Stay
    }

    pub fn help(&self) -> &'static str {
        match self.input {
            Some(_) => "enter add  esc cancel",
            None => "a add  x unregister  esc back",
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let typing = if self.input.is_some() { 3 } else { 0 };
        let [heading, list, add, error] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Max(self.repos.len().max(1) as u16),
            Constraint::Length(typing),
            Constraint::Length(2),
        ])
        .areas(area);
        frame.render_widget(Line::styled("Repositories", BOLD), heading);
        frame.render_widget(self.rows(list), list);
        if let Some(input) = &mut self.input {
            let [_, label, field] = Layout::vertical([Constraint::Length(1); 3]).areas(add);
            frame.render_widget(Line::styled("Add", ACCENT), label);
            set_focused(input, true);
            frame.render_widget(&*input, field);
        }
        if let Some(e) = &self.error {
            let text = vec![Line::default(), Line::styled(one_line(e), ERROR)];
            frame.render_widget(Paragraph::new(text), error);
        }
    }

    fn rows(&self, area: Rect) -> Paragraph<'static> {
        if self.repos.is_empty() {
            return Paragraph::new(Line::styled("None yet. Press a to add one.", DIM));
        }
        let height = area.height as usize;
        let top =
            self.cursor.saturating_sub(height / 2).min(self.repos.len().saturating_sub(height));
        let rows = self.repos.iter().enumerate().skip(top).take(height).map(|(i, r)| {
            let here = i == self.cursor && self.input.is_none();
            let room = (area.width as usize).saturating_sub(r.name.len() + 4);
            Line::from_iter([
                Span::styled(if here { "▌ " } else { "  " }, ACCENT),
                Span::raw(format!("{}  ", r.name)),
                Span::styled(truncate(&r.url, room), DIM),
            ])
        });
        Paragraph::new(rows.collect::<Vec<_>>())
    }
}

fn add(farm: &Farm, text: &str) -> Result<()> {
    match text.split_whitespace().collect::<Vec<_>>()[..] {
        [url] => farm.add_repo(None, url).map(drop),
        [url, name] => farm.add_repo(Some(name), url).map(drop),
        _ => bail!("enter a URL, optionally followed by a name"),
    }
}
