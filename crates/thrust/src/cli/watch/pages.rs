//! The pages, drawn as rows of styled spans. They follow the Claude Code pane
//! (`plugins/thrust-board-ui/hooks/panel.tsx`) in the Codex CLI's look. Each page is laid out
//! into columns 2.., leaving a gutter for the `›` that marks the focused row, as Codex's own
//! pickers do.

use std::collections::{HashMap, HashSet};

use super::app::{Act, App, Page, Setting, Sub, TABS};
use super::model::{
    Issue, Look, Snapshot, Task, forecast, issues, look, recovery_steps, spend, stamp, total_spend,
    verb_name, wall,
};
use super::theme::{ACCENT, BAD, BRAND, DIM, GOOD, HEAD, Line, Style, TEXT, cells, fit, pad, wrap};

type Row = Line<Act>;
/// A map entry: the task, its open rails, whether it continues its parent's row, and the task a
/// wrapped chain came from.
type Item = (usize, Vec<bool>, bool, Option<usize>);

/// A page before it is fitted to the terminal's height.
pub(super) struct Page3 {
    pub head: Vec<Row>,
    pub body: Vec<Row>,
    pub foot: Vec<Row>,
}

/// Columns the focus gutter takes.
const GUTTER: usize = 2;

fn rule(w: usize) -> Row {
    Line::of("─".repeat(w), DIM)
}

fn blank() -> Row {
    Line::new()
}

fn heading(s: &str, n: usize) -> Row {
    Line::of(s, HEAD).add(format!("   {n}"), BRAND.bold())
}

fn para(out: &mut Vec<Row>, text: &str, w: usize, indent: &str, style: Style) {
    for l in wrap(text, w.saturating_sub(cells(indent))) {
        out.push(Line::of(indent, DIM).add(l, style));
    }
}

/// `label  value`, the value wrapped beside the label.
fn fact(out: &mut Vec<Row>, label: &str, value: &str, w: usize) {
    if value.is_empty() {
        return;
    }
    let side = if w < 48 { 0 } else { 16 };
    if side == 0 {
        out.push(Line::of(label, HEAD));
        para(out, value, w, "  ", TEXT);
        return;
    }
    for (i, l) in wrap(value, w - side).into_iter().enumerate() {
        out.push(Line::of(pad(if i == 0 { label } else { "" }, side), HEAD).add(l, TEXT));
    }
}

fn crumb(app: &App, here: &str) -> Row {
    let parent = app.trail.last().map_or(Page::Sessions, |t| t.0);
    Line::new()
        .button(format!("← {}", parent.name()), ACCENT, Act::Back)
        .add(format!(" / {here}"), TEXT)
}

fn input(app: &App, name: &'static str, label: &str, hint: &str, w: usize) -> Row {
    let editing = app.editing == Some(name);
    let value = app.fields.get(name).map_or("", String::as_str);
    let room = w.saturating_sub(cells(label) + 3);
    let line = Line::of(format!("{label} "), HEAD).add("› ", ACCENT);
    let line = if editing {
        // The end of a long value stays visible while it is typed.
        let mut tail: Vec<char> = value.chars().collect();
        while cells(&tail.iter().collect::<String>()) > room.saturating_sub(1) {
            tail.remove(0);
        }
        line.add(tail.into_iter().collect::<String>(), TEXT)
            .add("▌", ACCENT)
    } else if value.is_empty() {
        line.add(fit(hint, room), DIM)
    } else {
        line.add(fit(value, room), TEXT)
    };
    line.press(&Act::Edit(name))
}

struct View<'a> {
    app: &'a App,
    snap: &'a Snapshot,
    tasks: Vec<Task>,
    queue: Vec<Issue>,
    now: i64,
    w: usize,
}

impl View<'_> {
    fn fix_of(&self, t: &Task) -> Option<&Task> {
        let key = t.fix.as_deref()?;
        self.tasks.iter().find(|x| x.key == key)
    }

    fn tag(&self, t: &Task) -> String {
        t.label.clone().unwrap_or_else(|| t.key.clone())
    }

    fn attempt(&self, t: &Task) -> String {
        format!(
            "{}/{}",
            t.attempt.max(1),
            self.snap.ui.fix_limit.unwrap_or(2)
        )
    }

    fn output(&self, t: &Task) -> String {
        if let Some(fix) = self.fix_of(t) {
            return format!(
                "Fix attempt {} assigned to {}",
                self.attempt(t),
                self.tag(fix)
            );
        }
        let step = t.run.as_ref().and_then(|r| r.step.as_ref()).map(|s| {
            let tail = s
                .result
                .as_deref()
                .map(|r| format!(" · {r}"))
                .unwrap_or_default();
            format!("{} {}{tail}", s.tool, s.summary)
        });
        step.into_iter()
            .chain(t.run.as_ref().and_then(|r| r.text.clone()))
            .chain([t.gate.clone(), t.reason.clone(), t.note.clone()])
            .chain(t.evidence.clone())
            .chain(t.until.clone())
            .find(|s| !s.is_empty())
            .unwrap_or_default()
    }

    fn after(&self, t: &Task) -> Vec<&str> {
        self.snap
            .edges
            .iter()
            .filter(|(from, to)| {
                *to == t.key
                    && self
                        .tasks
                        .iter()
                        .any(|x| x.key == *from && x.status != "done")
            })
            .map(|(from, _)| from.as_str())
            .collect()
    }

    fn plan(&self, t: &Task) -> String {
        if self.app.no_forecasts {
            String::new()
        } else {
            forecast(t)
        }
    }

    fn wide(&self) -> bool {
        self.w >= 74
    }

    fn session_rows(&self, out: &mut Vec<Row>, t: &Task) {
        let l = look(t);
        let act = Act::Open(t.id.clone());
        let status = format!("{} {}", l.glyph, l.word);
        let output = self.output(t);
        let tag = self.tag(t);
        if self.wide() {
            let (agent, st, wl, est) = (14, 17, 8, 9);
            let room = self.w - agent - st - wl - est;
            let titles = if self.app.compact {
                vec![fit(&t.title, room - 2)]
            } else {
                wrap(&t.title, room - 2)
            };
            for (i, title) in titles.iter().enumerate() {
                let first = i == 0;
                out.push(
                    Line::of(pad(if first { &tag } else { "" }, agent), ACCENT)
                        .add(pad(title, room), TEXT)
                        .add(pad(if first { &status } else { "" }, st), l.style)
                        .add(
                            pad(
                                &if first {
                                    wall(t, self.now)
                                } else {
                                    String::new()
                                },
                                wl,
                            ),
                            TEXT,
                        )
                        .add(
                            format!("{:>est$}", if first { spend(t) } else { String::new() }),
                            DIM,
                        )
                        .press(&act),
                );
            }
            if !self.app.compact && !output.is_empty() {
                out.push(
                    Line::of(" ".repeat(agent), TEXT)
                        .add(format!("↳ {}", fit(&output, self.w - agent - 2)), DIM)
                        .press(&act),
                );
            }
        } else {
            out.push(
                Line::of(fit(&self.tag(t), 20), ACCENT)
                    .add(format!("  {status}"), l.style)
                    .add(format!("  {}  {}", wall(t, self.now), spend(t)), DIM)
                    .press(&act),
            );
            for title in wrap(&t.title, self.w) {
                out.push(Line::of(title, TEXT).press(&act));
            }
            if !self.app.compact && !output.is_empty() {
                out.push(
                    Line::of(format!("↳ {}", fit(&output, self.w.saturating_sub(2))), DIM)
                        .press(&act),
                );
            }
        }
    }

    fn sessions(&self) -> Vec<Row> {
        let mut out = Vec::new();
        let c = &self.snap.counts;
        let recovering = self
            .tasks
            .iter()
            .filter(|t| t.fix.is_some() || t.until.is_some())
            .count();
        let mut line = Line::of(format!("{}/{} done", c.done, c.total), GOOD.bold());
        if c.running > 0 {
            line = line.add(format!(" · {} running", c.running), TEXT);
        }
        if recovering > 0 {
            line = line.add(format!(" · {recovering} recovering"), BRAND);
        }
        if !self.queue.is_empty() {
            let n = self.queue.len();
            let word = if n == 1 { "needs you" } else { "need you" };
            line = line.button(format!(" · {n} {word}"), BRAND, Act::Go(Page::Inbox));
        }
        let usd = total_spend(&self.tasks);
        if usd > 0.0 {
            line = line.add(format!(" · ~${usd:.2}"), DIM);
        }
        out.push(line);
        // The column titles need the room the stacked narrow layout gives up.
        if self.wide() {
            let (agent, st, wl, est) = (14, 17, 8, 9);
            out.push(rule(self.w));
            out.push(
                Line::of(pad("Agent", agent), HEAD)
                    .add(
                        pad("Task / Last output", self.w - agent - st - wl - est),
                        HEAD,
                    )
                    .add(pad("Status", st), HEAD)
                    .add(pad("Wall", wl), HEAD)
                    .add(format!("{:>est$}", "Est."), HEAD),
            );
        }
        out.push(rule(self.w));
        let claimed = |t: &Task| {
            t.owner.is_some()
                || t.run.is_some()
                || matches!(
                    t.status.as_str(),
                    "running" | "review" | "failed" | "blocked"
                )
        };
        let closed = |t: &Task| matches!(t.status.as_str(), "done" | "cancelled");
        let working: Vec<&Task> = self
            .tasks
            .iter()
            .filter(|t| !closed(t) && claimed(t))
            .collect();
        let waiting: Vec<&Task> = self
            .tasks
            .iter()
            .filter(|t| !closed(t) && !claimed(t))
            .collect();
        let finished: Vec<&Task> = self.tasks.iter().filter(|t| closed(t)).collect();
        if working.is_empty() {
            out.push(Line::of("Nothing running.", DIM));
        }
        let cap = |n: usize| if self.app.more { usize::MAX } else { n };
        for t in working.iter().take(cap(8)) {
            self.session_rows(&mut out, t);
        }
        for t in waiting.iter().take(cap(4)) {
            let act = Act::Open(t.row.id.clone());
            let l = look(t);
            let name = format!(" {} · {}", t.key, t.title);
            out.push(
                Line::of(l.glyph, l.style)
                    .add(fit(&name, self.w - 1), TEXT)
                    .press(&act),
            );
            let after = self.after(t);
            let why = if after.is_empty() {
                "Ready · next available worker".to_owned()
            } else {
                format!("After {}", after.join(", "))
            };
            let plan = self.plan(t);
            let lead = if plan.is_empty() {
                "  ↳ ".to_owned()
            } else {
                format!("  {plan} · ")
            };
            out.push(Line::of(fit(&format!("{lead}{why}"), self.w), DIM).press(&act));
        }
        if working.len() > 8 || waiting.len() > 4 {
            let word = if self.app.more {
                "▴ Show fewer"
            } else {
                "▾ Show all"
            };
            out.push(Line::new().button(word, ACCENT, Act::More));
        }
        out.push(rule(self.w));
        let arrow = if self.app.history { "▼" } else { "▶" };
        let mut actions = Line::new().button(
            format!("{arrow} {} completed", finished.len()),
            TEXT,
            Act::History,
        );
        if self.app.controls() {
            actions = actions
                .add("    ", TEXT)
                .button("New task", ACCENT, Act::Go(Page::New));
        }
        if self.snap.ui.boards.len() > 1 {
            actions = actions.add("    ", TEXT).button(
                format!("⇄ {} boards", self.snap.ui.boards.len()),
                ACCENT,
                Act::Go(Page::Boards),
            );
        }
        out.push(actions);
        if self.app.history {
            for t in finished {
                self.session_rows(&mut out, t);
            }
        }
        if !self.snap.ui.notices.is_empty() {
            out.push(rule(self.w));
            out.push(heading("Changes on main", self.snap.ui.notices.len()));
            for n in &self.snap.ui.notices {
                out.push(Line::of(fit(n, self.w), DIM));
            }
        }
        out
    }

    fn inbox(&self) -> Vec<Row> {
        let mut out = vec![heading("Needs you", self.queue.len())];
        if self.snap.merges_paused() {
            out.push(Line::of("! Merges paused · target checks failed", BRAND));
        }
        if self.queue.is_empty() {
            out.push(Line::of("✓ No decisions waiting", GOOD));
        }
        for d in &self.queue {
            let act = Act::Show(Page::Decision, d.id.clone());
            let (glyph, style) = if d.verbs.contains(&"approve") {
                ("!", BRAND)
            } else if d.verbs.contains(&"retry") {
                ("✗", BAD)
            } else {
                ("◇", ACCENT)
            };
            out.push(Line::of(format!("{glyph} {}", d.kind), style.bold()).press(&act));
            out.push(Line::of(fit(&d.what, self.w), TEXT).press(&act));
            out.push(
                Line::of(
                    format!("  ↳ {}", fit(&d.detail, self.w.saturating_sub(4))),
                    DIM,
                )
                .press(&act),
            );
        }
        let recovery: Vec<&Task> = self
            .tasks
            .iter()
            .filter(|t| t.fix.is_some() || t.until.is_some())
            .collect();
        if !recovery.is_empty() {
            out.push(rule(self.w));
            out.push(heading("Recovering", recovery.len()));
            for t in recovery {
                let (glyph, page, when) = if t.fix.is_some() {
                    ("↻", Page::Recovery, format!("Attempt {}", self.attempt(t)))
                } else {
                    ("◇", Page::Task, "Waiting".to_owned())
                };
                let act = Act::Show(page, t.id.clone());
                out.push(
                    Line::of(format!("{glyph} {}", self.tag(t)), ACCENT)
                        .add(format!("  {when}"), DIM)
                        .press(&act),
                );
                out.push(Line::of(fit(&t.title, self.w), TEXT).press(&act));
                let why = match self.fix_of(t) {
                    Some(f) => format!("{} is fixing it", self.tag(f)),
                    None => format!("Until {}", t.until.as_deref().unwrap_or_default()),
                };
                out.push(
                    Line::of(format!("  ↳ {}", fit(&why, self.w.saturating_sub(4))), DIM)
                        .press(&act),
                );
            }
        }
        if self.app.planner() {
            out.push(rule(self.w));
            out.push(input(
                self.app,
                "question",
                "Ask the board",
                "A question for the board inbox",
                self.w,
            ));
        }
        out
    }

    fn decision(&self) -> Vec<Row> {
        let Some(d) = self.queue.iter().find(|i| i.id == self.app.selected) else {
            return vec![
                crumb(self.app, "Decision"),
                Line::of("Decision closed or changed.", DIM),
            ];
        };
        let mut out = vec![crumb(self.app, d.kind)];
        para(&mut out, &format!("◇ {}", d.what), self.w, "", HEAD);
        if let Some(t) = &d.task {
            self.details(&mut out, t);
            if let Some(b) = &t.branch {
                let target = self.snap.ui.target.as_deref().unwrap_or("target");
                out.push(Line::of(format!("{b} → {target}"), ACCENT));
            }
        }
        out.push(blank());
        para(&mut out, &d.detail, self.w, "", TEXT);
        if self.app.planner() {
            if d.verbs
                .iter()
                .any(|v| matches!(*v, "answer" | "reject" | "dismiss"))
            {
                out.push(blank());
                out.push(input(
                    self.app,
                    "reply",
                    "Reply / reason",
                    "Required to reply, dismiss or reject",
                    self.w,
                ));
            }
            out.push(blank());
            let merge = d.task.as_ref().and_then(|t| t.merge.as_deref());
            for verb in d.verbs {
                let confirm = self.app.pending == format!("{verb}{}", d.rev);
                let mut name = if *verb == "approve" && merge != Some("awaiting_approval") {
                    "Retry merge gate"
                } else {
                    verb_name(verb)
                }
                .to_owned();
                if confirm {
                    name = format!("Confirm · {name}");
                }
                out.push(Line::new().button(
                    format!("[{name}]"),
                    if confirm { BRAND.bold() } else { ACCENT },
                    Act::Decide(verb, d.id.clone()),
                ));
            }
        }
        if let Some(t) = &d.task {
            out.push(Line::new().button("[View task]", DIM, Act::Show(Page::Task, t.id.clone())));
        }
        out
    }

    fn details(&self, out: &mut Vec<Row>, t: &Task) {
        let plan = self.plan(t);
        if !plan.is_empty() {
            out.push(Line::of(plan, ACCENT));
        }
        fact(
            out,
            "Acceptance",
            t.acceptance.as_deref().unwrap_or_default(),
            self.w,
        );
        fact(out, "Write scope", &t.scope.join("  "), self.w);
    }

    fn task_page(&self, t: &Task) -> Vec<Row> {
        let l = look(t);
        let mut out =
            vec![crumb(self.app, &t.key).add(format!("   {} {}", l.glyph, l.word), l.style)];
        para(&mut out, &t.title, self.w, "", HEAD);
        fact(
            &mut out,
            "Created by",
            t.created_by.as_deref().unwrap_or_default(),
            self.w,
        );
        let exec = t.running_with.as_deref().or(t.executor.as_deref());
        fact(&mut out, "Executor", exec.unwrap_or_default(), self.w);
        if t.usage_paused {
            fact(
                &mut out,
                "Waiting",
                "Paused for usage · thrust handoff list",
                self.w,
            );
        }
        let owner = match (&t.owner, t.headless) {
            (Some(_), true) => format!("{} · headless", self.tag(t)),
            (Some(_), false) => self.tag(t),
            (None, _) => "Unassigned".to_owned(),
        };
        fact(&mut out, "Owner", &owner, self.w);
        self.details(&mut out, t);
        fact(
            &mut out,
            "Branch",
            t.branch.as_deref().unwrap_or_default(),
            self.w,
        );
        fact(
            &mut out,
            "Last check",
            t.evidence.as_deref().unwrap_or_default(),
            self.w,
        );
        fact(
            &mut out,
            "Waiting",
            t.until.as_deref().unwrap_or_default(),
            self.w,
        );
        let note = if t.note.is_empty() {
            &t.reason
        } else {
            &t.note
        };
        fact(&mut out, "Note", note, self.w);
        for (label, pre) in [("Depends on", true), ("Unblocks", false)] {
            let near: Vec<&Task> = self
                .tasks
                .iter()
                .filter(|r| {
                    self.snap.edges.iter().any(|(from, to)| {
                        if pre {
                            *to == t.key && *from == r.key
                        } else {
                            *from == t.key && *to == r.key
                        }
                    })
                })
                .collect();
            for (i, r) in near.iter().enumerate() {
                let rl = look(r);
                out.push(
                    Line::of(pad(if i == 0 { label } else { "" }, 16), HEAD).button(
                        format!("{} {}", rl.glyph, r.key),
                        rl.style,
                        Act::Open(r.row.id.clone()),
                    ),
                );
            }
        }
        out.push(blank());
        if t.owner.is_some() || t.run.is_some() {
            out.push(Line::new().button(
                "[Activity & usage]",
                ACCENT,
                Act::Show(Page::Agent, t.id.clone()),
            ));
        }
        if self.queue.iter().any(|d| d.id == t.id) {
            out.push(Line::new().button(
                "[Review in inbox]",
                BRAND,
                Act::Show(Page::Decision, t.id.clone()),
            ));
        }
        out
    }

    fn agent(&self, t: &Task) -> Vec<Row> {
        let l = look(t);
        let mut out = vec![crumb(self.app, &self.tag(t))];
        para(&mut out, &t.title, self.w, "", HEAD);
        out.push(
            Line::of(format!("{} {}", l.glyph, l.word), l.style)
                .add(format!("   {}   {}", wall(t, self.now), spend(t)), DIM),
        );
        let place = match (&t.run, &t.owner) {
            (Some(r), _) => format!("Headless run   {}", fit(&r.session, 9)),
            (None, Some(o)) => format!("Session   {}", fit(o, 9)),
            _ => "Not started".to_owned(),
        };
        out.push(Line::of(place, DIM));
        let plan = self.plan(t);
        if !plan.is_empty() {
            out.push(Line::of(plan, ACCENT));
        }
        out.push(rule(self.w));
        let mut subs = Line::new();
        for (i, (s, name)) in [
            (Sub::Activity, "Activity"),
            (Sub::Changes, "Changes"),
            (Sub::Usage, "Usage"),
        ]
        .into_iter()
        .enumerate()
        {
            if i > 0 {
                subs = subs.add("    ", TEXT);
            }
            let style = if self.app.sub == s {
                ACCENT.bold()
            } else {
                DIM
            };
            subs = subs.button(name, style, Act::Sub(s));
        }
        out.push(subs);
        out.push(rule(self.w));
        match (&self.app.detail, self.app.sub) {
            (Some((id, act, _)), Sub::Activity) if id == &t.id => {
                let steps = &act.steps[act.steps.len().saturating_sub(12)..];
                for s in steps {
                    let failed = s
                        .result
                        .as_deref()
                        .is_some_and(|r| r.starts_with("error") || r.starts_with("exit 1"));
                    let at = clock(&s.at);
                    let style = if failed { BAD } else { GOOD };
                    out.push(
                        Line::of(format!("{at}  "), DIM)
                            .add(pad(&s.tool, 8), style.bold())
                            .add(fit(&s.summary, self.w.saturating_sub(17)), TEXT),
                    );
                    if let Some(r) = s.result.as_deref().filter(|r| !r.is_empty()) {
                        out.push(Line::of(
                            format!("         ↳ {}", fit(r, self.w.saturating_sub(12))),
                            DIM,
                        ));
                    }
                }
                if act.run.is_none() {
                    out.push(Line::of("No recorded activity yet", DIM));
                }
                if let Some(text) = act.run.as_ref().and_then(|r| r.text.as_deref()) {
                    out.push(blank());
                    for (i, l) in wrap(text, self.w - 2).into_iter().take(6).enumerate() {
                        out.push(Line::of(if i == 0 { "● " } else { "  " }, BRAND).add(l, TEXT));
                    }
                }
            }
            (Some((id, _, changes)), Sub::Changes) if id == &t.id => {
                for f in &changes.files {
                    let mut line = Line::of(fit(&f.path, self.w.saturating_sub(16)), TEXT);
                    if let Some(n) = f.added {
                        line = line.add(format!("  +{n}"), GOOD);
                    }
                    if let Some(n) = f.removed {
                        line = line.add(format!("  −{n}"), BAD);
                    }
                    out.push(line);
                }
                if changes.files.is_empty() {
                    let note = changes.note.as_deref().unwrap_or("No changes yet");
                    para(&mut out, note, self.w, "", DIM);
                }
            }
            (_, Sub::Usage) => {
                let count = |n: Option<u64>| n.map_or("—".into(), |n| n.to_string());
                let mut rows = vec![
                    ("Wall time", wall(t, self.now)),
                    ("Estimated spend", spend(t)),
                ];
                if let Some(r) = &t.run {
                    rows.push(("Tokens in", count(r.tokens_in)));
                    rows.push(("Tokens out", count(r.tokens_out)));
                }
                for (k, v) in rows {
                    out.push(Line::of(pad(k, 18), DIM).add(v, TEXT));
                }
            }
            _ => out.push(Line::of("Loading…", DIM)),
        }
        out.push(blank());
        let mut actions = Line::new().button(
            "[Task details]",
            ACCENT,
            Act::Show(Page::Task, t.id.clone()),
        );
        if t.fix.is_some() {
            actions = actions.add("   ", TEXT).button(
                "[Recovery details]",
                ACCENT,
                Act::Show(Page::Recovery, t.id.clone()),
            );
        }
        out.push(actions);
        if self.app.controls() && t.owner.is_some() && t.status == "running" {
            out.push(rule(self.w));
            out.push(input(
                self.app,
                "message",
                &format!("To {}", self.tag(t)),
                "Message this worker",
                self.w,
            ));
        }
        out
    }

    fn recovery(&self, t: &Task) -> Vec<Row> {
        let fix = self.fix_of(t);
        let (badge, style) = if t.fix.is_some() {
            ("↻ Recovering", BRAND)
        } else {
            ("✓ Recovered", GOOD)
        };
        let mut out = vec![crumb(self.app, &self.tag(t)).add(format!("   {badge}"), style)];
        para(&mut out, &t.title, self.w, "", HEAD);
        let why = [t.gate.as_str(), t.reason.as_str()]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or("Verification failed");
        out.push(Line::of(fit(why, self.w), DIM));
        out.push(blank());
        out.push(
            Line::of("Automatic recovery", HEAD)
                .add(format!("  ·  Attempt {}", self.attempt(t)), BRAND.bold()),
        );
        for (name, state) in recovery_steps(t, fix) {
            let (glyph, style) = match state {
                1 => ("✓", GOOD),
                0 => ("●", ACCENT),
                _ => ("○", DIM),
            };
            out.push(Line::of(format!("{glyph}  "), style).add(fit(&name, self.w - 4), style));
        }
        out.push(blank());
        out.push(Line::of("Independent work continues.", TEXT));
        out.push(blank());
        if let Some(f) = fix {
            out.push(Line::new().button("[Open worker]", ACCENT, Act::Open(f.id.clone())));
        }
        out.push(Line::new().button(
            "[Task details]",
            ACCENT,
            Act::Show(Page::Task, t.id.clone()),
        ));
        if self.app.planner() && t.fix.is_some() {
            let confirm = self.app.pending == format!("stop{}", t.rev);
            let name = if confirm {
                "[Confirm · Stop recovery]"
            } else {
                "[Stop recovery]"
            };
            out.push(Line::new().button(
                name,
                if confirm { BRAND.bold() } else { ACCENT },
                Act::Stop(t.id.clone()),
            ));
        }
        out
    }

    fn options(&self) -> Vec<Row> {
        let ui = &self.snap.ui;
        let toggle = |name: &str, value: String, s: Setting| {
            Line::of(pad(name, 22), TEXT)
                .add(value, ACCENT)
                .press(&Act::Set(s))
        };
        let on = |b: bool| if b { "On" } else { "Off" }.to_owned();
        let mut out = vec![
            Line::of("Display", HEAD),
            toggle(
                "Map labels",
                if self.app.keys_only {
                    "Keys only".into()
                } else {
                    "With titles".into()
                },
                Setting::Titles,
            ),
            toggle(
                "Task forecasts",
                on(!self.app.no_forecasts),
                Setting::Forecasts,
            ),
            toggle(
                "Density",
                if self.app.compact {
                    "Compact".into()
                } else {
                    "With output".into()
                },
                Setting::Density,
            ),
        ];
        if ui.mode == "worktree" {
            out.push(blank());
            out.push(Line::of("Autonomy", HEAD));
            let approval = if ui.approval.as_deref() == Some("manual") {
                "Manual approval"
            } else {
                "Automatic"
            };
            out.push(toggle(
                "Verified merges",
                approval.into(),
                Setting::Approval,
            ));
            out.push(toggle(
                "Recovery attempts",
                format!("{} ↻", ui.fix_limit.unwrap_or(2)),
                Setting::FixLimit,
            ));
            let workers = ui
                .workers
                .as_deref()
                .map_or("Run's own ↻".into(), |w| format!("{w} ↻"));
            out.push(toggle("Workers", workers, Setting::Workers));
            para(
                &mut out,
                "Explicit approvals always stay in the inbox. Independent work continues.",
                self.w,
                "",
                DIM,
            );
        }
        out.push(blank());
        out.push(Line::of("Boards", HEAD));
        out.push(Line::new().button(
            format!("⇄ {} open · switch, pause or resume", ui.boards.len()),
            ACCENT,
            Act::Go(Page::Boards),
        ));
        out
    }

    fn boards(&self) -> Vec<Row> {
        let mut out = vec![
            crumb(self.app, "Boards"),
            heading("Open boards", self.snap.ui.boards.len()),
        ];
        for b in &self.snap.ui.boards {
            let current = self.snap.board.as_deref() == Some(b.id.as_str());
            let mark = if current { "✓ " } else { "  " };
            let style = if current { ACCENT.bold() } else { TEXT };
            out.push(
                Line::of(fit(&format!("{mark}{}", b.title), self.w), style)
                    .press(&Act::Board(b.id.clone())),
            );
            let c = &b.counts;
            let mut info = format!("  ↳ {}/{} done", c.done, c.total);
            if c.running > 0 {
                info += &format!(" · {} running", c.running);
            }
            if c.attention > 0 {
                info += &format!(" · {} need attention", c.attention);
            }
            if b.state != "running" {
                info += &format!(" · {}", b.state);
            }
            let mut line = Line::of(info, if c.attention > 0 { BRAND } else { DIM });
            if self.app.planner() && matches!(b.state.as_str(), "running" | "paused") {
                let pause = b.state == "running";
                line = line.add("   ", TEXT).button(
                    if pause { "‖ Pause" } else { "▶ Resume" },
                    ACCENT,
                    Act::Pause(b.id.clone(), pause),
                );
            }
            out.push(line);
        }
        out.push(rule(self.w));
        para(
            &mut out,
            "Pausing stops new claims; running agents finish their current task.",
            self.w,
            "",
            DIM,
        );
        out
    }

    fn new_task(&self) -> Vec<Row> {
        let worker = self.snap.ui.role.as_deref() == Some("worker");
        let mut out = vec![
            crumb(self.app, if worker { "Propose task" } else { "New task" }),
            rule(self.w),
        ];
        for (name, label, hint) in [
            ("title", "Title     ", "Add missing cookie validation"),
            ("acceptance", "Acceptance", "Missing cookies return 401"),
            ("scope", "Scope     ", "src/auth/cookies.ts"),
        ] {
            out.push(input(self.app, name, label, hint, self.w));
        }
        out.push(Line::of("Depends on", HEAD));
        let open: Vec<&Task> = self
            .tasks
            .iter()
            .filter(|t| !matches!(t.status.as_str(), "done" | "cancelled"))
            .collect();
        if open.is_empty() {
            out.push(Line::of("  No open tasks", DIM));
        }
        for t in open {
            let mark = if self.app.deps.contains(&t.key) {
                "x"
            } else {
                " "
            };
            out.push(
                Line::of(
                    fit(&format!("  [{mark}] {}  {}", self.tag(t), t.title), self.w),
                    TEXT,
                )
                .press(&Act::Dep(t.key.clone())),
            );
        }
        if !self.app.related.is_empty() || worker {
            out.push(input(
                self.app,
                "why",
                "Reason    ",
                "Why this work is needed or separate",
                self.w,
            ));
        }
        out.push(blank());
        let name = if worker {
            "[Submit proposal]"
        } else {
            "[Create task]"
        };
        out.push(
            Line::new()
                .button(name, ACCENT.bold(), Act::Create)
                .add("   ", TEXT)
                .button("[Cancel]", DIM, Act::Back),
        );
        out
    }

    /// The task tree: one parent per task, critical and latest dependencies first.
    fn tree(&self) -> (Vec<usize>, Vec<Vec<usize>>, Vec<Vec<String>>) {
        let index: HashMap<&str, usize> = self
            .tasks
            .iter()
            .enumerate()
            .map(|(i, t)| (t.key.as_str(), i))
            .collect();
        let critical: HashSet<&str> = self.snap.critical.iter().map(String::as_str).collect();
        let mut deps: Vec<Vec<usize>> = vec![Vec::new(); self.tasks.len()];
        for (from, to) in &self.snap.edges {
            if let (Some(&a), Some(&b)) = (index.get(from.as_str()), index.get(to.as_str()))
                && a < b
            {
                deps[b].push(a);
            }
        }
        let mut roots = Vec::new();
        let mut children = vec![Vec::new(); self.tasks.len()];
        let mut also = vec![Vec::new(); self.tasks.len()];
        for (i, d) in deps.iter().enumerate() {
            // Map order is by layer, so the highest index is the latest dependency.
            let parent = d
                .iter()
                .copied()
                .filter(|&p| critical.contains(self.tasks[p].key.as_str()))
                .max()
                .or_else(|| d.iter().copied().max());
            match parent {
                Some(p) => children[p].push(i),
                None => roots.push(i),
            }
            also[i] = d
                .iter()
                .filter(|&&x| Some(x) != parent)
                .map(|&x| self.tasks[x].key.clone())
                .collect();
        }
        (roots, children, also)
    }

    fn map(&self) -> Vec<Row> {
        let cards = self.w >= 54;
        let capacity = if cards {
            ((self.w + 3) / 28).max(1)
        } else {
            usize::MAX
        };
        let (roots, children, also) = self.tree();
        let mut items = Vec::new();
        let mut stack: Vec<(usize, Vec<bool>, bool, Option<usize>)> = roots
            .iter()
            .rev()
            .map(|&r| (r, Vec::new(), false, None))
            .collect();
        while let Some((i, rails, first, from)) = stack.pop() {
            let t = &self.tasks[i];
            if !self.app.folded.contains(&t.id) {
                let n = children[i].len();
                for (k, &c) in children[i].iter().enumerate().rev() {
                    if rails.len() + 1 >= capacity {
                        stack.push((c, Vec::new(), false, Some(i)));
                    } else {
                        let mut r = rails.clone();
                        r.push(k + 1 < n);
                        stack.push((c, r, k == 0, None));
                    }
                }
            }
            items.push((i, rails, first, from));
        }
        let mut out = vec![
            Line::of("Task map", HEAD)
                .add(
                    format!("  {}/{} shown  ", items.len(), self.tasks.len()),
                    DIM,
                )
                .button(
                    if self.app.folded.is_empty() {
                        "Collapse all"
                    } else {
                        "Expand all"
                    },
                    ACCENT,
                    Act::FoldAll,
                ),
        ];
        let critical: HashSet<&str> = self.snap.critical.iter().map(String::as_str).collect();
        let merge_line = |t: &Task| {
            let target = self.snap.ui.target.as_deref().unwrap_or("target");
            let verb = if t.status == "done" {
                "Merged"
            } else {
                "Merge"
            };
            format!("──▶ {verb} into {target}")
        };
        let extras = |i: usize| {
            let t = &self.tasks[i];
            let mut x = Vec::new();
            if !also[i].is_empty() {
                x.push(format!("+ {}", also[i].join(", ")));
            }
            if children[i].is_empty() && self.snap.ui.mode == "worktree" {
                x.push(merge_line(t));
            }
            x
        };
        let fold = |i: usize| {
            let t = &self.tasks[i];
            let n = children[i].len();
            (n > 0).then(|| {
                let text = if self.app.folded.contains(&t.id) {
                    format!("[+] {n} hidden")
                } else {
                    format!("[-] {n} next")
                };
                (text, Act::Fold(t.id.clone()))
            })
        };
        let head = |i: usize, l: &Look| {
            let t = &self.tasks[i];
            let hot = if critical.contains(t.key.as_str()) {
                "▸ "
            } else {
                ""
            };
            let name = match &t.label {
                Some(label) => format!("{label} · {}", t.key),
                None => t.key.clone(),
            };
            format!("{hot}{} {name}", l.glyph)
        };
        if !cards {
            for (i, rails, _, _) in &items {
                let t = &self.tasks[*i];
                let l = look(t);
                let depth = rails.len();
                let mut prefix = String::new();
                for (k, more) in rails.iter().enumerate() {
                    if k + 1 < depth {
                        prefix += if *more { "│  " } else { "   " };
                    } else {
                        prefix += if *more { "├─ " } else { "└─ " };
                    }
                }
                let act = Act::Open(t.id.clone());
                let mut line = Line::of(prefix.clone(), BRAND)
                    .button(head(*i, &l), l.style, act.clone())
                    .add(format!("  {}", l.word), l.style);
                if let Some((text, f)) = fold(*i) {
                    line = line.add("  ", TEXT).button(text, ACCENT, f);
                }
                out.push(line);
                let indent = " ".repeat(cells(&prefix) + 3);
                let mut info = Vec::new();
                if !self.app.keys_only {
                    info.push(t.title.clone());
                }
                info.extend(extras(*i));
                for text in info {
                    for part in wrap(&text, self.w.saturating_sub(cells(&indent))) {
                        out.push(Line::of(indent.clone(), DIM).add(part, DIM).press(&act));
                    }
                }
            }
            return out;
        }
        // A band is one chain; a later sibling starts the next band under its parent's column.
        let depth = items.iter().map(|x| x.1.len() + 1).max().unwrap_or(1);
        let card_w = ((self.w + 3) / depth.min(capacity).max(1))
            .saturating_sub(4)
            .min(40);
        let inner = card_w.saturating_sub(4);
        let tile = |i: usize| -> Vec<Vec<super::theme::Span<Act>>> {
            let t = &self.tasks[i];
            let l = look(t);
            let hot = critical.contains(t.key.as_str());
            let [tl, tr, bl, br, h, v] = if hot {
                ["┏", "┓", "┗", "┛", "━", "┃"]
            } else {
                ["╭", "╮", "╰", "╯", "─", "│"]
            };
            let act = Act::Open(t.id.clone());
            let row = |text: &str, style: Style, act: &Act| {
                Line::new()
                    .add(format!("{v} "), l.style)
                    .button(pad(text, inner), style, act.clone())
                    .add(format!(" {v}"), l.style)
                    .0
            };
            let edge = |a: &str, b: &str| {
                Line::<Act>::of(
                    format!("{a}{}{b}", h.repeat(card_w.saturating_sub(2))),
                    l.style,
                )
                .0
            };
            let mut rows = vec![edge(tl, tr)];
            for part in wrap(&head(i, &l), inner) {
                rows.push(row(&part, if hot { l.style.bold() } else { l.style }, &act));
            }
            if !self.app.keys_only {
                for part in wrap(&t.title, inner) {
                    rows.push(row(&part, TEXT, &act));
                }
            }
            for x in extras(i) {
                for part in wrap(&x, inner) {
                    rows.push(row(&part, DIM, &act));
                }
            }
            rows.push(row(l.word, DIM, &act));
            if let Some((text, f)) = fold(i) {
                rows.push(row(&text, ACCENT, &f));
            }
            rows.push(edge(bl, br));
            rows
        };
        let mut bands: Vec<Vec<&Item>> = Vec::new();
        for item in &items {
            match bands.last_mut() {
                Some(b) if item.2 => b.push(item),
                _ => bands.push(vec![item]),
            }
        }
        for band in bands {
            let start = band[0];
            if let Some(p) = start.3 {
                out.push(Line::of(format!("From {}", self.tasks[p].key), DIM));
            }
            let tiles: Vec<_> = band.iter().map(|x| tile(x.0)).collect();
            let height = tiles.iter().map(Vec::len).max().unwrap_or(0) + 1;
            let lead = start.1.len();
            for y in 0..height {
                let mut line: Row = Line::new();
                for col in 0..lead + band.len() {
                    let k = col.checked_sub(lead);
                    if col > 0 {
                        let item = k.map(|k| band[k]);
                        let below = item.unwrap_or(start).1.get(col - 1) == Some(&true);
                        let above = item.map_or(below, |i| !i.2);
                        let joint = match item {
                            None if below => " │  ",
                            None => "    ",
                            Some(i) if i.2 && below => "─┬─▶",
                            Some(i) if i.2 => "───▶",
                            Some(_) if below => " ├─▶",
                            Some(_) => " └─▶",
                        };
                        let wire = match y {
                            0 if above => " │  ",
                            0 => "    ",
                            1 => joint,
                            _ if below => " │  ",
                            _ => "    ",
                        };
                        line = line.add(wire, BRAND);
                    }
                    match k.and_then(|k| tiles[k].get(y)) {
                        Some(spans) => line.0.extend(spans.iter().cloned()),
                        None => line = line.add(" ".repeat(card_w), TEXT),
                    }
                }
                out.push(line);
            }
        }
        out
    }

    /// One sentence on what is happening.
    fn pulse(&self) -> (String, Style) {
        if !self.app.notice.is_empty() {
            return (self.app.notice.clone(), BRAND);
        }
        if !self.app.load_error.is_empty() {
            return (self.app.load_error.clone(), BAD);
        }
        if let Some(t) = self.tasks.iter().find(|t| self.fix_of(t).is_some()) {
            let fix = self.fix_of(t).map(|f| self.tag(f)).unwrap_or_default();
            return (
                format!("{fix} is fixing {}. Other work continues.", t.key),
                GOOD,
            );
        }
        if !self.queue.is_empty() {
            let n = self.queue.len();
            let word = if n == 1 {
                "decision waits"
            } else {
                "decisions wait"
            };
            return (format!("{n} {word} for you."), BRAND);
        }
        let said = self.tasks.iter().find_map(|t| {
            let text = t.run.as_ref()?.text.as_deref()?;
            (t.status == "running").then(|| format!("{}: {text}", self.tag(t)))
        });
        if let Some(s) = said {
            return (s, GOOD);
        }
        let c = &self.snap.counts;
        if c.running > 0 {
            (format!("{} running.", c.running), GOOD)
        } else if c.done == c.total {
            ("All tasks done.".into(), DIM)
        } else {
            ("Nothing running.".into(), DIM)
        }
    }

    fn head(&self, tall: bool) -> Vec<Row> {
        let ui = &self.snap.ui;
        let mut state = String::new();
        if ui.state != "running" {
            state += &format!("  {}", ui.state);
        }
        if ui.managed || self.app.read_only {
            state += "  read only";
        }
        let mut out = Vec::new();
        if tall && self.app.page == Page::Sessions {
            // Codex opens with a rounded box naming itself; the board does the same.
            let inner = self.w.saturating_sub(4).min(76);
            let target = ui.target.as_deref().unwrap_or("target");
            let place = if ui.mode == "worktree" {
                format!("worktrees → {target}")
            } else {
                "shared branch".to_owned()
            };
            let c = &self.snap.counts;
            let info = format!(
                "{place} · {} ready · {} blocked · {} in review",
                c.ready, c.blocked, c.review
            );
            let boxed = |l: Row| {
                let used = l.width();
                let mut row = Line::of("│ ", DIM);
                row.0.extend(l.0);
                row.add(" ".repeat(inner.saturating_sub(used)), TEXT)
                    .add(" │", DIM)
            };
            out.push(Line::of(format!("╭{}╮", "─".repeat(inner + 2)), DIM));
            out.push(boxed(
                Line::of(">_ ", BRAND.bold())
                    .add("Thrust board", HEAD)
                    .add(state.clone(), BRAND),
            ));
            out.push(boxed(Line::of(fit(&ui.title, inner), TEXT)));
            out.push(boxed(Line::of(fit(&info, inner), DIM)));
            out.push(Line::of(format!("╰{}╯", "─".repeat(inner + 2)), DIM));
        } else {
            out.push(
                Line::of(">_ ", BRAND.bold())
                    .add("Thrust", HEAD)
                    .add(state, BRAND)
                    .add(
                        format!("  {}", fit(&ui.title, self.w.saturating_sub(22))),
                        DIM,
                    ),
            );
        }
        let parent = self.app.trail.first().map(|t| t.0);
        let mut tabs = Line::new();
        for (i, t) in TABS.into_iter().enumerate() {
            if i > 0 {
                tabs = tabs.add(if self.w < 60 { " " } else { "    " }, TEXT);
            }
            let page = self.app.page;
            let on = match parent.filter(|p| TABS.contains(p)) {
                Some(p) => p == t,
                None => {
                    page == t
                        || (t == Page::Inbox && page == Page::Decision)
                        || (t == Page::Options && page == Page::Boards)
                        || (t == Page::Sessions
                            && matches!(
                                page,
                                Page::Agent | Page::Recovery | Page::Task | Page::New
                            ))
                }
            };
            let mut name = t.name().to_owned();
            if t == Page::Inbox && !self.queue.is_empty() {
                name += &format!(" ({})", self.queue.len());
            }
            let style = if on { ACCENT.bold() } else { DIM };
            tabs = tabs.button(name, style, Act::Go(t));
        }
        out.push(tabs);
        out.push(rule(self.w));
        out
    }

    fn foot(&self) -> Vec<Row> {
        let (text, style) = self.pulse();
        let keys = if self.app.editing.is_some() {
            "enter send · esc stop typing · ctrl+u clear"
        } else if self.app.page == Page::Sessions {
            "↑↓ select · enter open · 1-4 tabs · b boards · q quit"
        } else {
            "↑↓ select · enter open · esc back · 1-4 tabs · q quit"
        };
        vec![
            rule(self.w),
            Line::of("● ", style).add(fit(&text, self.w.saturating_sub(2)), style),
            Line::of(fit(keys, self.w), DIM),
        ]
    }
}

fn clock(at: &str) -> String {
    stamp(Some(at))
        .and_then(|s| jiff::Timestamp::from_second(s).ok())
        .map(|t| {
            let z = t.to_zoned_datetime(jiff::tz::TimeZone::system());
            format!("{:02}:{:02}", z.hour(), z.minute())
        })
        .unwrap_or_default()
}

/// The current page for a terminal `width` columns wide, without the focus gutter.
pub(super) fn page(app: &App, width: usize, height: usize, now: i64) -> Page3 {
    let snap = &app.snap;
    let w = width.saturating_sub(GUTTER + 1).max(20);
    if snap.board.is_none() {
        return Page3 {
            head: vec![Line::of(">_ ", BRAND.bold()).add("Thrust", HEAD), rule(w)],
            body: vec![
                Line::of("No board for this repository yet.", TEXT),
                Line::of("Ask Codex to plan one with $thrust-plan.", DIM),
            ],
            foot: vec![rule(w), Line::of("r refresh · q quit", DIM)],
        };
    }
    let view = View {
        app,
        snap,
        tasks: snap.tasks(),
        queue: issues(snap),
        now,
        w,
    };
    let selected = view.tasks.iter().find(|t| t.id == app.selected);
    let body = match (app.page, selected) {
        (Page::Sessions, _) => view.sessions(),
        (Page::Map, _) => view.map(),
        (Page::Inbox, _) => view.inbox(),
        (Page::Options, _) => view.options(),
        (Page::Boards, _) => view.boards(),
        (Page::New, _) => view.new_task(),
        (Page::Decision, _) => view.decision(),
        (Page::Agent, Some(t)) => view.agent(t),
        (Page::Recovery, Some(t)) => view.recovery(t),
        (Page::Task, Some(t)) => view.task_page(t),
        _ => vec![
            crumb(app, "Gone"),
            Line::of("That task is no longer on the board.", DIM),
        ],
    };
    Page3 {
        head: view.head(height >= 26),
        body,
        foot: view.foot(),
    }
}
