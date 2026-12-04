//! The task board.

mod board;
mod form;
mod repos;

use std::io::stdout;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use anyhow::Result;
use ratatui::DefaultTerminal;
use ratatui::Frame;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::farm::Configured;
use crate::rex;
use crate::task::{Phase, Snapshot, State, Task};
use form::Form;
use repos::RepoList;

const REFRESH_EVERY: Duration = Duration::from_millis(1500);

const DIM: Style = Style::new().fg(Color::DarkGray);
const BOLD: Style = Style::new().bold();
const ACCENT: Style = Style::new().fg(Color::Green).bold();
const ERROR: Style = Style::new().fg(Color::Red);
const WARN: Style = Style::new().fg(Color::Yellow).bold();

/// What reaches the main thread from the others.
enum Msg {
    Input(Event),
    InputFailed(String),
    /// Task state as of a generation; see [`Shared::generation`].
    Snapshot(u64, Result<Snapshot>),
    Preview(u32, Result<String>),
    Finished(Result<String>),
    Unsaved(u32, Vec<String>),
}

/// Tells the refresher to look again now, and what to preview.
struct Wake(Option<Task>);

enum Screen {
    Board,
    Form(Box<Form>),
    Repos(Box<RepoList>),
}

/// What to do once the user says yes.
enum Action {
    Stop(u32),
    Finish(u32),
    Remove { id: u32, force: bool },
    Clean(Vec<u32>),
    Unregister(String),
}

struct Confirm {
    lines: Vec<Line<'static>>,
    action: Action,
}

enum Note {
    Info(String),
    Error(String),
}

/// What a screen asks of the app after a key.
enum Outcome {
    Stay,
    Close,
    Saved(Note, Option<Box<Task>>),
    Confirm(Confirm),
}

struct App {
    farm: Configured,
    tx: Sender<Msg>,
    wake: Sender<Wake>,
    /// Bumped when this thread changes tasks, so that a snapshot begun before
    /// then is recognizably out of date.
    generation: Arc<AtomicU64>,
    tasks: Vec<Task>,
    rex_error: Option<String>,
    selected: Option<u32>,
    preview: Option<(u32, Result<String>)>,
    screen: Screen,
    confirm: Option<Confirm>,
    note: Option<Note>,
    busy: Option<&'static str>,
    quit: bool,
}

pub fn run(farm: Configured) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let (wake, woken) = mpsc::channel();
    let generation = Arc::new(AtomicU64::new(0));
    let mut app = App {
        farm: farm.clone(),
        tx: tx.clone(),
        wake,
        generation: generation.clone(),
        tasks: Vec::new(),
        rex_error: None,
        selected: None,
        preview: None,
        screen: Screen::Board,
        confirm: None,
        note: None,
        busy: None,
        quit: false,
    };
    let mut terminal = ratatui::try_init()?;
    let pasting = execute!(stdout(), EnableBracketedPaste);
    let input = tx.clone();
    thread::spawn(move || read_input(input));
    thread::spawn(move || refresh(farm, generation, woken, tx));
    let result = app.main_loop(&mut terminal, rx);
    if pasting.is_ok() {
        let _ = execute!(stdout(), DisableBracketedPaste);
    }
    ratatui::restore();
    result
}

fn read_input(tx: Sender<Msg>) {
    loop {
        let msg = match event::read() {
            Ok(event) => Msg::Input(event),
            Err(e) => Msg::InputFailed(e.to_string()),
        };
        let failed = matches!(msg, Msg::InputFailed(_));
        if tx.send(msg).is_err() || failed {
            return;
        }
    }
}

/// Keeps the main thread supplied with task state and the selected terminal.
fn refresh(farm: Configured, generation: Arc<AtomicU64>, woken: Receiver<Wake>, tx: Sender<Msg>) {
    let mut watched: Option<Task> = None;
    loop {
        if let Some(task) = watched.as_ref().filter(|t| t.live)
            && let Some(pane) = &task.pane
            && tx.send(Msg::Preview(task.id, rex::capture(pane))).is_err()
        {
            return;
        }
        let now = generation.load(Ordering::SeqCst);
        if tx.send(Msg::Snapshot(now, farm.snapshot())).is_err() {
            return;
        }
        match woken.recv_timeout(REFRESH_EVERY) {
            Ok(Wake(task)) => watched = task,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        // Only the latest matters.
        while let Ok(Wake(task)) = woken.try_recv() {
            watched = task;
        }
    }
}

/// Puts what needs the user first and what is finished last.
fn rank(task: &Task) -> u8 {
    match (task.state, &task.status.phase) {
        (State::Done, _) => 5,
        (State::Todo, Phase::Failed(_)) => 0,
        (State::Todo, _) | (State::Active, Phase::None) => 4,
        (State::Active, Phase::Blocked | Phase::Failed(_)) => 0,
        (State::Active, Phase::Idle) => 1,
        (State::Active, Phase::Cloning(_) | Phase::Starting | Phase::Working) => 2,
        (State::Active, Phase::Stopped) => 3,
    }
}

fn label_style(task: &Task) -> Style {
    match task.label() {
        "needs you" => WARN,
        "your turn" => Style::new().fg(Color::Cyan),
        "working" | "cloning" | "starting" => Style::new().fg(Color::Green),
        "failed" => ERROR,
        _ => DIM,
    }
}

fn is_ctrl(key: &KeyEvent, c: char) -> bool {
    key.code == KeyCode::Char(c) && key.modifiers.contains(KeyModifiers::CONTROL)
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl App {
    fn main_loop(&mut self, terminal: &mut DefaultTerminal, rx: Receiver<Msg>) -> Result<()> {
        while !self.quit {
            terminal.draw(|frame| self.draw(frame))?;
            self.handle(rx.recv()?)?;
            // Catch up before drawing again, so that pasted keys don't lag.
            while !self.quit
                && let Ok(msg) = rx.try_recv()
            {
                self.handle(msg)?;
            }
        }
        Ok(())
    }

    fn handle(&mut self, msg: Msg) -> Result<()> {
        match msg {
            Msg::Input(Event::Key(key)) if key.kind != KeyEventKind::Release => self.key(key),
            Msg::Input(Event::Paste(text)) if self.confirm.is_none() => match &mut self.screen {
                Screen::Board => {}
                Screen::Form(form) => form.paste(&text),
                Screen::Repos(list) => list.paste(&text),
            },
            Msg::Input(_) => {}
            Msg::InputFailed(e) => anyhow::bail!("reading the terminal: {e}"),
            Msg::Snapshot(generation, snapshot) => {
                if generation == self.generation.load(Ordering::SeqCst) {
                    self.take_snapshot(snapshot);
                }
            }
            Msg::Preview(id, text) => {
                if self.selected == Some(id) {
                    self.preview = Some((id, text));
                }
            }
            Msg::Finished(result) => {
                self.busy = None;
                self.note = match result {
                    Ok(note) if note.is_empty() => None,
                    Ok(note) => Some(Note::Info(note)),
                    Err(e) => Some(Note::Error(format!("{e:#}"))),
                };
                self.changed();
            }
            Msg::Unsaved(id, lost) => {
                self.busy = None;
                self.confirm_remove(id, lost);
            }
        }
        Ok(())
    }

    fn take_snapshot(&mut self, snapshot: Result<Snapshot>) {
        match snapshot {
            Ok(Snapshot { mut tasks, rex_error }) => {
                tasks.sort_by_key(rank);
                let was_live = self.selected_task().is_some_and(|t| t.live);
                (self.tasks, self.rex_error) = (tasks, rex_error);
                let before = self.selected;
                if self.selected_task().is_none() {
                    self.selected = self.tasks.first().map(|t| t.id);
                }
                let live = self.selected_task().is_some_and(|t| t.live);
                if self.selected != before || live != was_live {
                    self.wake();
                }
            }
            Err(e) => self.note = Some(Note::Error(format!("{e:#}"))),
        }
    }

    fn wake(&self) {
        // This fails only if the refresher is gone, when there's nothing to wake.
        let _ = self.wake.send(Wake(self.selected_task().cloned()));
    }

    /// Discards snapshots already being taken and asks for a new one.
    fn changed(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.wake();
    }

    fn selected_index(&self) -> Option<usize> {
        self.tasks.iter().position(|t| Some(t.id) == self.selected)
    }

    fn selected_task(&self) -> Option<&Task> {
        self.selected_index().map(|i| &self.tasks[i])
    }

    fn move_by(&mut self, by: isize) {
        if self.tasks.is_empty() {
            return;
        }
        let i = self.selected_index().unwrap_or(0);
        let i = i.saturating_add_signed(by).min(self.tasks.len() - 1);
        self.selected = Some(self.tasks[i].id);
        self.wake();
    }

    /// Runs something slow in the background and shows how it went.
    fn spawn(
        &mut self,
        busy: &'static str,
        work: impl FnOnce(&Configured) -> Msg + Send + 'static,
    ) {
        self.busy = Some(busy);
        let (farm, tx) = (self.farm.clone(), self.tx.clone());
        thread::spawn(move || tx.send(work(&farm)));
    }

    fn spawn_action(
        &mut self,
        busy: &'static str,
        note: impl Into<String>,
        work: impl FnOnce(&Configured) -> Result<()> + Send + 'static,
    ) {
        let note = note.into();
        self.spawn(busy, move |farm| Msg::Finished(work(farm).map(|()| note)));
    }

    fn key(&mut self, key: KeyEvent) {
        if is_ctrl(&key, 'c') {
            self.quit = true;
        } else if self.confirm.is_some() {
            match key.code {
                KeyCode::Char('y' | 'Y') => {
                    if let Some(confirm) = self.confirm.take() {
                        self.act(confirm.action);
                    }
                }
                KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc => self.confirm = None,
                _ => {}
            }
        } else {
            let outcome = match &mut self.screen {
                Screen::Board => return self.board_key(key),
                Screen::Form(form) => form.key(key, &self.farm),
                Screen::Repos(list) => list.key(key, &self.farm),
            };
            match outcome {
                Outcome::Stay => {}
                Outcome::Close => self.screen = Screen::Board,
                Outcome::Confirm(confirm) => self.confirm = Some(confirm),
                Outcome::Saved(note, task) => {
                    self.note = Some(note);
                    self.screen = Screen::Board;
                    if let Some(task) = task {
                        self.selected = Some(task.id);
                        self.tasks.push(*task);
                    }
                    self.changed();
                }
            }
        }
    }

    fn board_key(&mut self, key: KeyEvent) {
        self.note = None;
        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('j') | KeyCode::Down => self.move_by(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_by(-1),
            KeyCode::Char('g') | KeyCode::Home => self.move_by(isize::MIN),
            KeyCode::Char('G') | KeyCode::End => self.move_by(isize::MAX),
            KeyCode::Char('n') => self.open_form(None),
            KeyCode::Char('C') if self.busy.is_none() => self.confirm_clean(),
            KeyCode::Char('r') => match RepoList::open(&self.farm) {
                Ok(list) => self.screen = Screen::Repos(Box::new(list)),
                Err(e) => self.note = Some(Note::Error(format!("{e:#}"))),
            },
            _ => {
                if let Some(task) = self.selected_task().cloned() {
                    self.task_key(key, task);
                }
            }
        }
    }

    fn task_key(&mut self, key: KeyEvent, task: Task) {
        let id = task.id;
        if key.code == KeyCode::Char('e') {
            return self.open_form(Some(&task));
        }
        if self.busy.is_some() {
            return; // one action at a time
        }
        match key.code {
            KeyCode::Char('s') => {
                if task.live && task.status.phase.is_running() {
                    self.note = Some(Note::Error(format!("task {id} is already running")));
                    return;
                }
                let note = format!("started {:?} in Rex", task.session_label());
                self.spawn_action("starting…", note, move |f| f.start(id));
            }
            KeyCode::Char('o') | KeyCode::Enter => match task.pane.clone().filter(|_| task.live) {
                Some(pane) => self.spawn_action("opening…", "", move |_| {
                    let label = task.session_label();
                    rex::show(&pane)
                        .map_err(|e| e.context(format!("pick {label:?} in Rex's sidebar")))
                }),
                None => {
                    let text = "no session to open; press s to start this task";
                    self.note = Some(Note::Info(text.into()));
                }
            },
            KeyCode::Char('S') if task.live => {
                self.ask(
                    format!("Stop task {id}? This closes its session. The workspace stays."),
                    Action::Stop(id),
                );
            }
            KeyCode::Char('d') if task.state == State::Done => {
                self.spawn_action("reopening…", "reopened", move |f| f.reopen(id));
            }
            KeyCode::Char('d') if task.live => {
                let text =
                    format!("Mark task {id} done? This closes its session. The workspace stays.");
                self.ask(text, Action::Finish(id));
            }
            KeyCode::Char('d') => self.act(Action::Finish(id)),
            KeyCode::Char('x') => {
                self.spawn("checking for unsaved work…", move |f| {
                    Msg::Unsaved(id, f.unsaved(&task))
                });
            }
            _ => {}
        }
    }

    fn open_form(&mut self, task: Option<&Task>) {
        match Form::open(&self.farm, task) {
            Ok(form) => self.screen = Screen::Form(Box::new(form)),
            Err(e) => self.note = Some(Note::Error(format!("{e:#}"))),
        }
    }

    fn ask(&mut self, text: String, action: Action) {
        self.confirm = Some(Confirm { lines: vec![text.into()], action });
    }

    fn confirm_remove(&mut self, id: u32, lost: Vec<String>) {
        const SHOWN: usize = 8;
        let mut lines = vec![Line::raw(format!("Remove task {id} and delete its workspace?"))];
        if !lost.is_empty() {
            lines.push(Line::default());
            lines.push(Line::styled("This would permanently lose:", WARN));
            lines.extend(lost.iter().take(SHOWN).map(|l| Line::raw(format!("  {l}"))));
            if lost.len() > SHOWN {
                lines.push(Line::raw(format!("  and {} more", lost.len() - SHOWN)));
            }
        }
        // Without a warning, let removal refuse if something changed meanwhile.
        let action = Action::Remove { id, force: !lost.is_empty() };
        self.confirm = Some(Confirm { lines, action });
    }

    fn confirm_clean(&mut self) {
        const SHOWN: usize = 8;
        let days = self.farm.config.cleanup.days;
        let stale = self.farm.stale(&self.tasks, None);
        if stale.is_empty() {
            self.note = Some(Note::Info(format!("no tasks were done over {days} days ago")));
            return;
        }
        let n = stale.len();
        let tasks = if n == 1 { "task" } else { "tasks" };
        let mut lines = vec![
            Line::raw(format!(
                "Remove {n} {tasks} done over {days} days ago, and their workspaces?"
            )),
            Line::default(),
        ];
        lines.extend(
            stale.iter().take(SHOWN).map(|t| Line::raw(format!("  {:>3} {}", t.id, t.title))),
        );
        if n > SHOWN {
            lines.push(Line::raw(format!("  and {} more", n - SHOWN)));
        }
        lines.push(Line::default());
        lines.push(Line::styled("Tasks with unpushed changes or stray files are kept.", DIM));
        let ids = stale.iter().map(|t| t.id).collect();
        self.confirm = Some(Confirm { lines, action: Action::Clean(ids) });
    }

    fn act(&mut self, action: Action) {
        match action {
            Action::Stop(id) => self.spawn_action("stopping…", "stopped", move |f| f.stop(id)),
            Action::Finish(id) => {
                self.spawn_action("finishing…", "marked done", move |f| f.finish(id));
            }
            Action::Remove { id, force } => {
                self.spawn_action("removing…", "removed", move |f| f.remove(id, force));
            }
            Action::Clean(ids) => self.spawn("cleaning up…", move |f| {
                let cleaned = f.clean(&ids, false);
                let mut note = format!("removed {}", cleaned.removed.len());
                match &cleaned.kept[..] {
                    [] => {}
                    [(id, why)] => note += &format!("; kept task {id}: {}", one_line(why)),
                    kept => {
                        let ids: Vec<String> = kept.iter().map(|(id, _)| id.to_string()).collect();
                        note += &format!("; kept tasks {} (x on each says why)", ids.join(", "));
                    }
                }
                Msg::Finished(Ok(note))
            }),
            Action::Unregister(name) => {
                let result = self.farm.remove_repo(&name);
                if let Screen::Repos(list) = &mut self.screen {
                    list.reload(&self.farm, result);
                }
            }
        }
    }

    fn draw(&mut self, frame: &mut Frame) {
        let [head, _, body, status, foot] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        frame.render_widget(self.header(), head);
        self.draw_body(frame, body);
        frame.render_widget(self.status_line(), status);
        let help = match &self.screen {
            _ if self.confirm.is_some() => "y yes  n no",
            Screen::Board => {
                "n new  s start  ⏎ open  e edit  d done  S stop  x remove  C clean  r repos  q quit"
            }
            Screen::Form(_) => "tab next field  space pick repo  ctrl+s save  esc cancel",
            Screen::Repos(list) => list.help(),
        };
        frame.render_widget(Line::styled(help, DIM), foot);
    }

    fn draw_body(&mut self, frame: &mut Frame, area: Rect) {
        if let Some(confirm) = &self.confirm {
            let mut lines = confirm.lines.clone();
            lines.push(Line::default());
            lines.push(Line::from_iter(["y".bold(), " yes   ".into(), "n".bold(), " no".into()]));
            frame.render_widget(Paragraph::new(lines), area);
            return;
        }
        match &mut self.screen {
            Screen::Board => self.draw_board(frame, area),
            Screen::Form(form) => form.draw(frame, area),
            Screen::Repos(list) => list.draw(frame, area),
        }
    }

    fn header(&self) -> Line<'static> {
        let mut spans = vec![Span::styled("farm", ACCENT)];
        for label in ["needs you", "your turn", "working"] {
            let mut matching = self.tasks.iter().filter(|t| t.label() == label);
            if let Some(first) = matching.next() {
                let n = 1 + matching.count();
                spans.push("  ".into());
                spans.push(Span::styled(format!("{n} {label}"), label_style(first)));
            }
        }
        let stale = self.farm.stale(&self.tasks, None).len();
        if stale > 0 {
            spans.push("  ".into());
            spans.push(Span::styled(format!("{stale} old done (C cleans up)"), DIM));
        }
        spans.into()
    }

    fn status_line(&self) -> Line<'static> {
        if let Some(busy) = self.busy {
            return Line::styled(busy, DIM);
        }
        match (&self.note, &self.rex_error) {
            (Some(Note::Info(s)), _) => Line::raw(s.clone()),
            (Some(Note::Error(s)), _) => Line::styled(one_line(s), ERROR),
            (None, Some(e)) => Line::styled(format!("can't reach Rex: {}", one_line(e)), ERROR),
            (None, None) => Line::default(),
        }
    }
}
