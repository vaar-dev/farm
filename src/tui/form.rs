//! Creating and editing a task.

use anyhow::Result;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui_textarea::{TextArea, WrapMode};

use super::board::truncate;
use super::{ACCENT, DIM, ERROR, Note, Outcome, is_ctrl, one_line};
use crate::farm::{Farm, Repo};
use crate::task::{Draft, Task};

const MAX_REPO_ROWS: usize = 8;

#[derive(Clone, Copy, PartialEq)]
enum Field {
    Title,
    Body,
    Repos,
}

pub struct Form {
    /// The task being edited, or None for a new one.
    id: Option<u32>,
    title: TextArea<'static>,
    body: TextArea<'static>,
    repos: Vec<(Repo, bool)>,
    cursor: usize,
    focus: Field,
    error: Option<String>,
}

pub fn text_area(text: &str, placeholder: &str) -> TextArea<'static> {
    let mut area = TextArea::new(text.split('\n').map(String::from).collect());
    area.set_cursor_line_style(Style::new());
    area.set_placeholder_text(placeholder);
    area.set_placeholder_style(DIM);
    area
}

/// Draws a text field, showing the cursor only where typing would go. The field
/// is indented so that its cursor and placeholder line up with list rows.
pub fn draw_field(frame: &mut Frame, area: Rect, field: &mut TextArea, focused: bool) {
    let [_, area] = Layout::horizontal([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    field.set_cursor_style(if focused { Style::new().reversed() } else { Style::new() });
    frame.render_widget(&*field, area);
}

impl Form {
    pub fn open(farm: &Farm, task: Option<&Task>) -> Result<Form> {
        let chosen = task.map(|t| t.repos.clone()).unwrap_or_default();
        let mut repos: Vec<_> = farm
            .repos()?
            .into_iter()
            .map(|r| {
                let picked = chosen.contains(&r.name);
                (r, picked)
            })
            .collect();
        // Show repositories the task has that aren't registered any more.
        for name in chosen {
            if !repos.iter().any(|(r, _)| r.name == name) {
                repos.push((Repo { name, url: "not registered".into() }, true));
            }
        }
        let mut body = text_area(task.map_or("", |t| &t.body), "Details for Claude (optional)");
        body.set_wrap_mode(WrapMode::WordOrGlyph);
        Ok(Form {
            id: task.map(|t| t.id),
            title: text_area(task.map_or("", |t| &t.title), "What needs doing?"),
            body,
            repos,
            cursor: 0,
            focus: Field::Title,
            error: None,
        })
    }

    pub fn paste(&mut self, text: &str) {
        match self.focus {
            Field::Title => drop(self.title.insert_str(one_line(text))),
            // Terminals paste line breaks as carriage returns.
            Field::Body => {
                self.body.insert_str(text.replace("\r\n", "\n").replace('\r', "\n"));
            }
            Field::Repos => {}
        }
    }

    pub fn key(&mut self, key: KeyEvent, farm: &Farm) -> Outcome {
        match (key.code, self.focus) {
            (KeyCode::Esc, _) => return Outcome::Close,
            _ if is_ctrl(&key, 's') => return self.save(farm),
            (KeyCode::Tab, Field::Title) | (KeyCode::BackTab, Field::Repos) => {
                self.focus = Field::Body;
            }
            (KeyCode::Tab, Field::Body) | (KeyCode::BackTab, Field::Title) => {
                self.focus = Field::Repos;
            }
            (KeyCode::Tab, Field::Repos) | (KeyCode::BackTab, Field::Body) => {
                self.focus = Field::Title;
            }
            (KeyCode::Enter, Field::Title) => self.focus = Field::Body,
            (_, Field::Title) if is_ctrl(&key, 'm') || is_ctrl(&key, 'j') => {}
            (_, Field::Title) => drop(self.title.input(key)),
            (_, Field::Body) => drop(self.body.input(key)),
            (KeyCode::Char('j') | KeyCode::Down, Field::Repos) => {
                self.cursor = (self.cursor + 1).min(self.repos.len().saturating_sub(1));
            }
            (KeyCode::Char('k') | KeyCode::Up, Field::Repos) => {
                self.cursor = self.cursor.saturating_sub(1);
            }
            (KeyCode::Char(' ' | 'x') | KeyCode::Enter, Field::Repos) => {
                if let Some((_, picked)) = self.repos.get_mut(self.cursor) {
                    *picked = !*picked;
                }
            }
            _ => {}
        }
        Outcome::Stay
    }

    fn save(&mut self, farm: &Farm) -> Outcome {
        let repos = self.repos.iter().filter(|(_, p)| *p).map(|(r, _)| r.name.clone()).collect();
        let draft = Draft::new(&self.title.lines().join(" "), &self.body.lines().join("\n"), repos);
        let saved = match self.id {
            Some(id) => farm.edit_task(id, draft).map(|()| (Note::Info("saved".into()), None)),
            None => farm.add_task(draft).map(|t| {
                let note = format!("added task {}; press s to start it", t.id);
                (Note::Info(note), Some(Box::new(t)))
            }),
        };
        match saved {
            Ok((note, task)) => Outcome::Saved(note, task),
            Err(e) => {
                self.error = Some(format!("{e:#}"));
                Outcome::Stay
            }
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let rows = self.repos.len().clamp(1, MAX_REPO_ROWS);
        let [title_label, title, _, body_label, body, _, repos_label, repos, error] =
            Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(rows as u16),
                Constraint::Length(1),
            ])
            .areas(Rect { width: area.width.min(100), ..area });
        let focus = self.focus;
        let label = |field, text| Line::styled(text, if focus == field { ACCENT } else { DIM });
        frame.render_widget(label(Field::Title, "Title"), title_label);
        draw_field(frame, title, &mut self.title, focus == Field::Title);
        frame.render_widget(label(Field::Body, "Details"), body_label);
        draw_field(frame, body, &mut self.body, focus == Field::Body);
        frame.render_widget(label(Field::Repos, "Repositories"), repos_label);
        frame.render_widget(self.repo_rows(repos), repos);
        if let Some(e) = &self.error {
            frame.render_widget(Line::styled(one_line(e), ERROR), error);
        }
    }

    fn repo_rows(&self, area: Rect) -> Paragraph<'static> {
        if self.repos.is_empty() {
            return Paragraph::new(Line::styled(
                "None registered. Press r on the board to add some.",
                DIM,
            ));
        }
        let height = area.height as usize;
        let top =
            self.cursor.saturating_sub(height / 2).min(self.repos.len().saturating_sub(height));
        let rows = self.repos.iter().enumerate().skip(top).take(height).map(|(i, (r, picked))| {
            let here = self.focus == Field::Repos && i == self.cursor;
            let room = (area.width as usize).saturating_sub(r.name.len() + 8);
            Line::from_iter([
                Span::styled(if here { "▌ " } else { "  " }, ACCENT),
                Span::raw(if *picked { "[x] " } else { "[ ] " }),
                Span::raw(format!("{}  ", r.name)),
                Span::styled(truncate(&r.url, room), DIM),
            ])
        });
        Paragraph::new(rows.collect::<Vec<_>>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Modifier;

    /// The text of a one-line field, and which of its columns are the cursor.
    fn drawn(field: &mut TextArea, focused: bool) -> (String, Vec<u16>) {
        let mut terminal = Terminal::new(TestBackend::new(12, 1)).unwrap();
        terminal.draw(|frame| draw_field(frame, frame.area(), field, focused)).unwrap();
        let buffer = terminal.backend().buffer();
        let text = (0..12).map(|x| buffer[(x, 0)].symbol()).collect::<String>();
        let cursor = (0..12).filter(|&x| buffer[(x, 0)].modifier.contains(Modifier::REVERSED));
        (text.trim_end().into(), cursor.collect())
    }

    #[test]
    fn fields_are_indented_with_a_one_cell_cursor() {
        let mut field = text_area("", "Hint");
        assert_eq!(drawn(&mut field, true), ("  Hint".into(), vec![1]));
        assert_eq!(drawn(&mut field, false), ("  Hint".into(), vec![]));
        field.insert_str("ab");
        assert_eq!(drawn(&mut field, true), (" ab".into(), vec![3]));
    }
}
