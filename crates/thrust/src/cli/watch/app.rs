//! What the terminal board is showing and what a key or click does to it. Nothing here does IO:
//! a board change comes out as an [`Effect`] the loop runs through the CLI, so it gets the same
//! role, repository and revision checks as the Claude Code pane.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use super::model::{Activity, Changes, Snapshot, Task, issues};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum Page {
    #[default]
    Sessions,
    Map,
    Inbox,
    Options,
    Boards,
    Agent,
    Recovery,
    Task,
    Decision,
    New,
}

pub(super) const TABS: [Page; 4] = [Page::Sessions, Page::Map, Page::Inbox, Page::Options];

impl Page {
    pub fn name(self) -> &'static str {
        match self {
            Page::Sessions => "Sessions",
            Page::Map => "Map",
            Page::Inbox => "Inbox",
            Page::Options => "Options",
            Page::Boards => "Boards",
            Page::Agent => "Agent",
            Page::Recovery => "Recovery",
            Page::Task => "Task",
            Page::Decision => "Decision",
            Page::New => "New task",
        }
    }

    pub fn from_tab(name: &str) -> Option<Page> {
        TABS.into_iter()
            .find(|p| p.name().eq_ignore_ascii_case(name))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum Sub {
    #[default]
    Activity,
    Changes,
    Usage,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Setting {
    Titles,
    Forecasts,
    Density,
    Approval,
    FixLimit,
    Workers,
}

/// Everything that can be pressed, by key or by mouse.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum Act {
    Go(Page),
    Open(String),
    Show(Page, String),
    Back,
    Sub(Sub),
    History,
    More,
    Fold(String),
    FoldAll,
    Board(String),
    Pause(String, bool),
    Set(Setting),
    Decide(&'static str, String),
    Stop(String),
    Edit(&'static str),
    Dep(String),
    Create,
}

/// What the loop has to do after an input.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Effect {
    /// A write through the CLI; `notice` shows when it succeeds.
    Run {
        args: Vec<String>,
        notice: String,
        then: Option<Page>,
    },
    /// The new-task form: a related-work check, then `task add`.
    NewTask,
    Reload,
    /// Shows another board, once it has been read.
    Switch(String),
    Quit,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Key {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Esc,
    Tab,
    BackTab,
    Backspace,
    PageUp,
    PageDown,
    Char(char),
    CtrlC,
    CtrlU,
    /// One pasted character: text for a field, never a command.
    Paste(char),
    Click(u16, u16),
}

#[derive(Default)]
pub(super) struct App {
    pub snap: Snapshot,
    pub page: Page,
    pub sub: Sub,
    pub selected: String,
    pub trail: Vec<(Page, String)>,
    pub focus: Option<Act>,
    pub history: bool,
    pub more: bool,
    pub keys_only: bool,
    pub no_forecasts: bool,
    pub compact: bool,
    pub folded: HashSet<String>,
    pub deps: BTreeSet<String>,
    /// The confirmation a first press asked for.
    pub pending: String,
    /// When it was asked. A second press sooner than `settle` cannot have been read.
    pub asked: Option<Instant>,
    pub settle: Duration,
    /// A refresh took the text field away: typed keys are dropped until Esc, Enter or an arrow.
    pub lost: bool,
    /// Why the last read of the board failed.
    pub load_error: String,
    /// The task the new-task form was told it looks like; creating again needs a reason.
    pub related: String,
    pub notice: String,
    pub editing: Option<&'static str>,
    pub fields: HashMap<&'static str, String>,
    /// `ui activity` and `ui changes` of the task on the Agent page.
    pub detail: Option<(String, Activity, Changes)>,
    pub read_only: bool,
    pub scroll: usize,
    /// Set when the person moves the focus, so the next frame scrolls it into view.
    pub follow: bool,
}

impl App {
    pub fn controls(&self) -> bool {
        !self.read_only && !self.snap.ui.managed
    }

    pub fn planner(&self) -> bool {
        !self.read_only && self.snap.planner()
    }

    pub fn task(&self, id: &str) -> Option<Task> {
        self.snap.tasks().into_iter().find(|t| t.id == id)
    }

    /// A fresh snapshot; another board starts over at Sessions.
    pub fn load(&mut self, snap: Snapshot) {
        if self.snap.board.is_some() && self.snap.board != snap.board {
            self.page = Page::Sessions;
            self.trail.clear();
            self.selected.clear();
            self.focus = None;
            self.lost |= self.editing.is_some();
            self.forget();
        }
        self.snap = snap;
    }

    /// Drops what was typed, picked and folded: it belongs to the board being left.
    fn forget(&mut self) {
        self.pending.clear();
        self.related.clear();
        self.editing = None;
        self.fields.clear();
        self.deps.clear();
        self.folded.clear();
        self.detail = None;
    }

    fn go(&mut self, page: Page, id: String) {
        if TABS.contains(&page) {
            self.trail.clear();
        } else {
            self.trail.push((self.page, self.selected.clone()));
        }
        self.show(page, id);
    }

    fn show(&mut self, page: Page, id: String) {
        self.page = page;
        self.selected = id;
        self.focus = None;
        self.editing = None;
        self.pending.clear();
        self.related.clear();
        self.notice.clear();
        // A draft belongs to the decision or worker it was typed for.
        self.fields.remove("reply");
        self.fields.remove("message");
        self.scroll = 0;
        if page == Page::Agent {
            self.sub = Sub::Activity;
        }
    }

    fn back(&mut self) {
        match self.trail.pop() {
            Some((page, id)) => self.show(page, id),
            None => self.show(Page::Sessions, String::new()),
        }
    }

    /// The task a row opens: recovery first, then a waiting decision, then its worker.
    fn open(&mut self, id: String) {
        let Some(t) = self.task(&id) else { return };
        let page = if t.fix.is_some() {
            Page::Recovery
        } else if issues(&self.snap).iter().any(|i| i.id == id) {
            Page::Decision
        } else if t.owner.is_some() || t.run.is_some() {
            Page::Agent
        } else {
            Page::Task
        };
        self.go(page, id);
    }

    fn field(&self, name: &str) -> String {
        self.fields
            .get(name)
            .map(|s| s.trim().to_owned())
            .unwrap_or_default()
    }

    /// Asks for a second press before anything that changes the board.
    fn confirm(&mut self, token: String, ask: &str) -> bool {
        if self.pending == token && self.asked.is_some_and(|at| at.elapsed() >= self.settle) {
            self.pending.clear();
            return true;
        }
        // Too soon (a held key, a double click) starts the wait again.
        self.pending = token;
        self.asked = Some(Instant::now());
        self.notice = ask.to_owned();
        false
    }

    fn run(&self, words: &[&str], notice: &str, then: Option<Page>) -> Effect {
        let mut args: Vec<String> = words.iter().map(|s| (*s).to_owned()).collect();
        if let Some(b) = &self.snap.board {
            args.push("--board".into());
            args.push(b.clone());
        }
        Effect::Run {
            args,
            notice: notice.to_owned(),
            then,
        }
    }

    pub fn press(&mut self, act: Act) -> Option<Effect> {
        if !matches!(
            act,
            Act::Decide(..) | Act::Stop(_) | Act::Create | Act::Set(_) | Act::Pause(..)
        ) {
            self.pending.clear();
        }
        self.notice.clear();
        self.editing = None;
        self.lost = false;
        match act {
            Act::Go(p) => self.go(p, String::new()),
            Act::Show(p, id) => self.go(p, id),
            Act::Open(id) => self.open(id),
            Act::Back => self.back(),
            Act::Sub(s) => self.sub = s,
            Act::History => self.history = !self.history,
            Act::More => self.more = !self.more,
            Act::Fold(id) => {
                if !self.folded.remove(&id) {
                    self.folded.insert(id);
                }
            }
            Act::FoldAll => {
                if self.folded.is_empty() {
                    let parents: HashSet<&str> =
                        self.snap.edges.iter().map(|(a, _)| a.as_str()).collect();
                    self.folded = self
                        .snap
                        .tasks()
                        .into_iter()
                        .filter(|t| parents.contains(t.key.as_str()))
                        .map(|t| t.row.id)
                        .collect();
                } else {
                    self.folded.clear();
                }
            }
            Act::Board(id) => return Some(Effect::Switch(id)),
            Act::Pause(id, pause) => {
                let verb = if pause { "pause" } else { "resume" };
                let title = self.snap.ui.boards.iter().find(|b| b.id == id);
                let title = title.map_or(id.as_str(), |b| b.title.as_str());
                let ask = format!("{verb} \"{title}\"? Press again to confirm.");
                if !self.confirm(format!("{verb}{id}"), &ask) {
                    return None;
                }
                return Some(Effect::Run {
                    args: ["board", verb, "--board", &id]
                        .iter()
                        .map(|s| (*s).to_owned())
                        .collect(),
                    notice: format!("Board {verb}d"),
                    then: None,
                });
            }
            Act::Set(s) => return self.set(s),
            Act::Decide(verb, id) => return self.decide(verb, &id),
            Act::Stop(id) => {
                let t = self.task(&id)?;
                if !self.confirm(
                    format!("stop{}", t.rev),
                    "Stop the fix and hold the merge? Press again to confirm.",
                ) {
                    return None;
                }
                return Some(self.run(
                    &["ui", "stop", "--key", &t.id, "--rev", &t.rev],
                    "Recovery stopped · merge held for review",
                    None,
                ));
            }
            Act::Edit(name) => self.editing = Some(name),
            Act::Dep(key) => {
                if !self.deps.remove(&key) {
                    self.deps.insert(key);
                }
            }
            Act::Create => return Some(Effect::NewTask),
        }
        None
    }

    fn set(&mut self, s: Setting) -> Option<Effect> {
        let ui = &self.snap.ui;
        let (flag, value) = match s {
            Setting::Titles => {
                self.keys_only = !self.keys_only;
                return None;
            }
            Setting::Forecasts => {
                self.no_forecasts = !self.no_forecasts;
                return None;
            }
            Setting::Density => {
                self.compact = !self.compact;
                return None;
            }
            Setting::Approval => (
                "--approval",
                if ui.approval.as_deref() == Some("manual") {
                    "auto".to_owned()
                } else {
                    "manual".to_owned()
                },
            ),
            Setting::FixLimit => (
                "--fix-limit",
                ((ui.fix_limit.unwrap_or(2) + 1) % 4).to_string(),
            ),
            Setting::Workers => {
                let n: u32 = ui
                    .workers
                    .as_deref()
                    .and_then(|w| w.parse().ok())
                    .unwrap_or(0);
                (
                    "--workers",
                    if n >= 6 {
                        "run".to_owned()
                    } else {
                        (n + 1).to_string()
                    },
                )
            }
        };
        if !self.planner() {
            self.notice = "Only the planner changes this".into();
            return None;
        }
        Some(self.run(
            &["ui", "set", flag, &value],
            &format!("Set {} {value}", flag.trim_start_matches('-')),
            None,
        ))
    }

    fn decide(&mut self, verb: &'static str, id: &str) -> Option<Effect> {
        let Some(issue) = issues(&self.snap).into_iter().find(|i| i.id == id) else {
            self.notice = "Decision closed or changed.".into();
            return None;
        };
        let needs_body = matches!(verb, "answer" | "dismiss" | "reject");
        let body = self.field("reply");
        if needs_body && body.is_empty() {
            self.editing = Some("reply");
            self.notice = "Type a reply or reason, press Enter, then choose again.".into();
            return None;
        }
        if !self.confirm(
            format!("{verb}{}", issue.rev),
            "Review this decision, then press again to confirm.",
        ) {
            return None;
        }
        let mut words = vec!["ui", verb, "--key", &issue.id, "--rev", &issue.rev];
        if needs_body {
            words.extend(["--body", &body]);
        }
        let done = match verb {
            "approve" => "Queued for revalidation",
            "resolve" => "Marked resolved",
            _ => "Decision recorded",
        };
        Some(self.run(&words, done, Some(Page::Inbox)))
    }

    /// Enter in a text field: send where the field sends, else just keep the text.
    fn submit(&mut self, name: &'static str) -> Option<Effect> {
        self.editing = None;
        let text = self.field(name);
        if text.is_empty() {
            return None;
        }
        match name {
            "question" => Some(self.run(&["ui", "ask", "--body", &text], "Question added", None)),
            "message" => {
                if text.split_whitespace().any(|w| w.starts_with("--")) {
                    self.notice = "Board messages cannot include CLI flags".into();
                    return None;
                }
                let to = self.task(&self.selected)?.owner.clone()?;
                Some(self.run(
                    &["msg", "send", "--to", &to, &text],
                    "Queued for inbox pickup",
                    None,
                ))
            }
            _ => None,
        }
    }

    /// One input, given the pressable actions of the last frame in reading order.
    pub fn key(&mut self, key: Key, rows: &[Vec<Act>]) -> Option<Effect> {
        if key == Key::CtrlC {
            return Some(Effect::Quit);
        }
        if self.lost {
            match key {
                Key::Char(_) | Key::Paste(_) | Key::Backspace | Key::CtrlU => return None,
                Key::Enter | Key::Esc => {
                    self.lost = false;
                    self.notice.clear();
                    return None;
                }
                _ => self.lost = false,
            }
        }
        if let Some(name) = self.editing {
            let buf = self.fields.entry(name).or_default();
            match key {
                Key::Char(c) | Key::Paste(c) if buf.len() + c.len_utf8() <= 4096 => buf.push(c),
                Key::Backspace => {
                    buf.pop();
                }
                Key::CtrlU => buf.clear(),
                Key::Enter => return self.submit(name),
                Key::Esc => self.editing = None,
                Key::Tab | Key::Down => {
                    self.editing = None;
                    self.step(rows, 1);
                }
                Key::BackTab | Key::Up => {
                    self.editing = None;
                    self.step(rows, -1);
                }
                _ => {}
            }
            return None;
        }
        match key {
            Key::Down | Key::Char('j') => self.line(rows, 1),
            Key::Up | Key::Char('k') => self.line(rows, -1),
            Key::Right | Key::Tab | Key::Char('l') => self.step(rows, 1),
            Key::Left | Key::BackTab | Key::Char('h') => self.step(rows, -1),
            Key::PageDown => {
                self.scroll += 10;
                self.follow = false;
            }
            Key::PageUp => {
                self.scroll = self.scroll.saturating_sub(10);
                self.follow = false;
            }
            Key::Enter | Key::Char(' ') => {
                if let Some(a) = self.focus.clone() {
                    return self.press(a);
                }
            }
            Key::Esc | Key::Backspace => {
                if self.page != Page::Sessions {
                    self.back();
                }
            }
            Key::Char('q') => return Some(Effect::Quit),
            Key::Char('r') => return Some(Effect::Reload),
            Key::Char(c @ '1'..='4') => {
                let i = c as usize - '1' as usize;
                return self.press(Act::Go(TABS[i]));
            }
            Key::Char('b') if self.snap.ui.boards.len() > 1 => {
                return self.press(Act::Go(Page::Boards));
            }
            Key::Char('n') if self.controls() => return self.press(Act::Go(Page::New)),
            _ => {}
        }
        None
    }

    /// The next pressable thing in reading order.
    fn step(&mut self, rows: &[Vec<Act>], by: isize) {
        let all: Vec<&Act> = rows.iter().flatten().collect();
        if all.is_empty() {
            return;
        }
        let at = self
            .focus
            .as_ref()
            .and_then(|f| all.iter().position(|a| *a == f));
        let n = all.len() as isize;
        let next = match at {
            Some(i) => (i as isize + by).rem_euclid(n),
            None if by > 0 => 0,
            None => n - 1,
        };
        self.focus = Some(all[next as usize].clone());
        self.follow = true;
    }

    /// The first pressable thing of the next row that offers something else.
    fn line(&mut self, rows: &[Vec<Act>], by: isize) {
        let n = rows.len() as isize;
        if n == 0 {
            return;
        }
        let at = self
            .focus
            .as_ref()
            .and_then(|f| rows.iter().position(|r| r.contains(f)));
        let mut i = match at {
            Some(i) => i as isize,
            None if by > 0 => -1,
            None => n,
        };
        for _ in 0..n {
            i = (i + by).rem_euclid(n);
            let row = &rows[i as usize];
            if !row.is_empty() && !self.focus.as_ref().is_some_and(|f| row.contains(f)) {
                self.focus = Some(row[0].clone());
                self.follow = true;
                return;
            }
        }
    }
}
