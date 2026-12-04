//! The task list and the selected task's details.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::{ACCENT, App, BOLD, DIM, ERROR, label_style, one_line};
use crate::task::{self, Phase, State, Task};

impl App {
    pub(super) fn draw_board(&self, frame: &mut Frame, area: Rect) {
        if self.tasks.is_empty() {
            let text = "No tasks yet. Press n to add one, or r to register repositories first.";
            frame.render_widget(Line::styled(text, DIM), area);
            return;
        }
        if area.width < 70 {
            frame.render_widget(self.list(area), area);
            return;
        }
        let left = (area.width * 2 / 5).clamp(30, 60);
        let [list, detail] =
            Layout::horizontal([Constraint::Length(left), Constraint::Min(0)]).areas(area);
        frame.render_widget(self.list(list), list);
        let divider = Block::new().borders(Borders::LEFT).border_style(DIM);
        let mut inner = divider.inner(detail);
        inner.x += 1;
        inner.width = inner.width.saturating_sub(1);
        frame.render_widget(divider, detail);
        if let Some(task) = self.selected_task() {
            frame.render_widget(self.detail(task, inner), inner);
        }
    }

    fn list(&self, area: Rect) -> Paragraph<'_> {
        let height = area.height as usize;
        let selected = self.selected_index().unwrap_or(0);
        let top = selected.saturating_sub(height / 2).min(self.tasks.len().saturating_sub(height));
        let rows = self.tasks.iter().skip(top).take(height).map(|t| {
            let is_selected = Some(t.id) == self.selected;
            let style = match t.state {
                _ if is_selected => BOLD,
                State::Done => DIM,
                _ => Default::default(),
            };
            // The cursor, label and ID before the title are 16 cells wide.
            let room = (area.width as usize).saturating_sub(17);
            Line::from_iter([
                Span::styled(if is_selected { "▌ " } else { "  " }, ACCENT),
                Span::styled(format!("{:<10}", t.label()), label_style(t)),
                Span::styled(format!("{:>3} ", t.id), DIM),
                Span::styled(truncate(&t.title, room), style),
            ])
        });
        Paragraph::new(rows.collect::<Vec<_>>())
    }

    fn detail(&self, task: &Task, area: Rect) -> Paragraph<'static> {
        let (width, height) = (area.width as usize, area.height as usize);
        let mut lines = vec![Line::styled(truncate(&task.title, width), BOLD)];
        let mut meta = task.label().to_string();
        if let Some(at) = task.finished_at() {
            meta += &format!(" {}", task::ago(at));
        }
        if let Phase::Cloning(Some(repo)) = &task.status.phase {
            meta += &format!(" {repo}");
        }
        if !task.repos.is_empty() {
            meta += &format!(" · {}", task.repos.join(", "));
        }
        lines.push(Line::styled(truncate(&meta, width), DIM));
        if let Some(workspace) = &task.workspace {
            lines.push(Line::styled(truncate(&workspace.to_string_lossy(), width), DIM));
        }
        if let Phase::Failed(reason) = &task.status.phase {
            lines
                .extend(wrap(&one_line(reason), width).into_iter().map(|l| Line::styled(l, ERROR)));
        }
        if !task.body.is_empty() {
            lines.push(Line::default());
            let body = wrap(&clean(&task.body), width);
            let limit = if task.live { height / 3 } else { usize::MAX };
            let cut = body.len() > limit;
            lines.extend(body.into_iter().take(limit).map(Line::raw));
            if cut {
                lines.push(Line::styled("…", DIM));
            }
        }
        if task.live
            && let Some((id, preview)) = &self.preview
            && *id == task.id
        {
            lines.push(Line::default());
            lines.push(Line::styled("─".repeat(width), DIM));
            match preview {
                Ok(text) => {
                    let text = clean(text);
                    let text = squeeze(&text);
                    let room = height.saturating_sub(lines.len());
                    let skip = text.len().saturating_sub(room);
                    lines.extend(text.iter().skip(skip).map(|l| Line::raw(truncate(l, width))));
                }
                Err(e) => lines.push(Line::styled(one_line(&format!("{e:#}")), ERROR)),
            }
        }
        Paragraph::new(lines)
    }
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    text.lines().flat_map(|l| textwrap::wrap(l, width.max(1))).map(|l| l.into_owned()).collect()
}

/// Drops control characters, which would disturb the layout.
fn clean(text: &str) -> String {
    text.replace('\t', "    ").chars().filter(|&c| c == '\n' || !c.is_control()).collect()
}

/// Collapses runs of blank lines, which full-screen programs are full of.
fn squeeze(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    lines.dedup_by(|a, b| a.is_empty() && b.is_empty());
    let end = lines.iter().rposition(|l| !l.is_empty()).map_or(0, |i| i + 1);
    lines.truncate(end);
    lines
}

pub(super) fn truncate(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.into();
    }
    let mut out = String::new();
    let mut used = 1; // for the ellipsis
    for c in text.chars() {
        used += c.width().unwrap_or(0);
        if used > width {
            break;
        }
        out.push(c);
    }
    out + "…"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_by_cells() {
        assert_eq!(truncate("hello", 5), "hello");
        assert_eq!(truncate("hello!", 5), "hell…");
        assert_eq!(truncate("日本語", 5), "日本…");
        assert_eq!(truncate("日本語", 4), "日…");
    }

    #[test]
    fn previews_are_compact_and_safe() {
        assert_eq!(squeeze("a  \n \n\n\nb\n\n"), ["a", "", "b"]);
        assert_eq!(clean("a\tb\x1b[0m\r\n"), "a    b[0m\n");
    }
}
