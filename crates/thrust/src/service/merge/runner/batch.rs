//! Batched verification (`merge.batch` of 2 or more, automatic approval): the full verify is the
//! cost of a merge, and most queued items are green, so queued items are verified together.
//!
//! Each of up to `merge.batch` queued items of a board goes through steps 2-4 and its holds alone
//! (an item that is held, stale or conflicts with the target leaves the batch there, as it would
//! alone). The rest are merged in queue order, each with its own `--no-ff` merge commit, onto an
//! integration branch at the target's tip `t0`, in a detached worktree (the pool's `pool-batch`
//! slot when the pool is on, so its build output stays warm). The verify runs once at the tip,
//! with the retries and the infra rule of any gate (an infra red is retried, never bisected). On
//! green the target moves to that tip and every item lands with its merge commit as its gated
//! commit.
//!
//! On a red whose base is green the prefixes are bisected: a prefix of `k` items is the first `k`
//! merge commits. The items before the first red prefix land (the target moves to that prefix's
//! verified tip); the item that turned it red goes through the gate alone on the new target, so it
//! gets the same reruns, formatter, fix task and hold as ever; the items behind it go back to the
//! queue, to be batched again without it. A culprit that is green alone simply lands.
//! An environment or infra failure that survives its retries holds the batch's first item and
//! puts the rest back; a red base pauses the board as for one item.

use std::cell::Cell;
use std::path::Path;

use serde_json::json;
use thrust_core::setup::{DEFAULT_MERGE_BATCH, Settings};
use thrust_git::Git;

use super::{
    End, Gate, INFRA_GREEN_NOTE, ItemReport, Rebased, Run, Step, env_hold, infra_hold, landed_note,
    report, requeue_waiting, short,
};
use crate::service::merge::advance::{AdvanceError, advance};
use crate::service::merge::classify::Infra;
use crate::service::merge::gate::{GateOutcome, Slot, at_commit};
use crate::service::merge::queue::{self, MergeItem};
use crate::service::merge::{
    GateStep, branch_sha, commit_of, git_err, main_worktree, record_gate_step, run_ident,
};
use crate::service::{Board, Result, Service, Task, must_task};

/// `merge.batch` of the repo whose main worktree is `main`: the most items one verify covers.
/// The default when the file, the key or valid JSON is missing.
pub fn configured(main: &Path) -> usize {
    let n = crate::service::settings::read_text(main)
        .and_then(|t| serde_json::from_str::<Settings>(&t).ok())
        .map_or(DEFAULT_MERGE_BATCH, |s| s.merge.batch);
    usize::try_from(n).unwrap_or(1)
}

/// The queued items verified together, the oldest first: `first` and those queued behind it on
/// its board, at most `max` (else `merge.batch`). Just `first` when batching is off or the board
/// has its merges approved by hand.
pub(super) fn group(
    svc: &Service<'_>,
    board: &Board,
    repo: &Git,
    first: &MergeItem,
    max: Option<usize>,
) -> Result<Vec<MergeItem>> {
    // A repo git cannot list is no place to batch: the item's own gate says what is wrong.
    let max = max.unwrap_or_else(|| main_worktree(repo).map_or(1, |m| configured(&m)));
    if max < 2 || board.merge_approval != "auto" {
        return Ok(vec![first.clone()]);
    }
    let queued = svc.read(|c| super::fixes::gateable(c, Some(&board.id)))?;
    let mut group: Vec<MergeItem> = Vec::new();
    for it in queued {
        // The repair of a red target is gated alone.
        let task = svc.read(|c| must_task(c, &it.task_id))?;
        if !svc.repairs_target(&task)? {
            group.push(it);
        }
        if group.len() == max {
            break;
        }
    }
    Ok(if group.first().is_some_and(|i| i.id == first.id) {
        group
    } else {
        vec![first.clone()]
    })
}

/// What a drain does with the items of a group, in order.
#[derive(Default)]
pub(super) struct Batched {
    pub items: Vec<(ItemReport, Step)>,
    /// Why the drain ends now: the items still gating stay running for the next drain.
    pub stop: Option<String>,
    /// Batching ends for the rest of the drain.
    pub off: bool,
}

impl Batched {
    pub fn one(done: (ItemReport, Step)) -> Self {
        Batched {
            items: vec![done],
            ..Batched::default()
        }
    }
}

/// An item rebased onto the target and past its holds.
struct Ready {
    it: MergeItem,
    task: Task,
    rb: Rebased,
}

enum Prepared {
    Ready(Box<Ready>),
    /// The item ended before any verify (held, stale, a conflict for a fixer, ...).
    Ended(ItemReport, Step),
}

/// Why a batch's verify could not decide.
#[derive(Debug)]
enum Abort {
    /// The target is red too: nobody can merge.
    BaseRed(String),
    Env(i32),
    Infra(Infra, u32),
    /// The drain was stopped.
    Stopped,
}

/// What verifying the first `k` merge commits found.
#[derive(Debug)]
enum Probe {
    Green { flaky: bool },
    Red,
    Abort(Abort),
}

/// The items before the first red prefix.
#[derive(Debug, PartialEq, Eq)]
struct Split {
    green: usize,
    /// The green prefix needed its rerun to pass.
    flaky: bool,
}

/// Finds the first red prefix of `n` items whose whole is known red and whose empty prefix is
/// green, probing prefix sizes (halving). `Ok(Err(why))` when a probe could not decide.
fn bisect(
    n: usize,
    probe: &mut dyn FnMut(usize) -> Result<Probe>,
) -> Result<std::result::Result<Split, Abort>> {
    let (mut lo, mut hi, mut flaky) = (0, n, false);
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        match probe(mid)? {
            Probe::Green { flaky: f } => {
                lo = mid;
                flaky = f;
            }
            Probe::Red => hi = mid,
            Probe::Abort(a) => return Ok(Err(a)),
        }
    }
    Ok(Ok(Split { green: lo, flaky }))
}

/// Where the integration branch is and what it holds.
struct Prefixes<'a> {
    dir: &'a Path,
    joined: &'a [Ready],
    /// `tips[k]` is the integration branch after `k` merges; `tips[0]` is the target's tip.
    tips: &'a [String],
    argv: &'a [String],
    t0: &'a str,
    /// The prefix checked out in `dir`.
    at: usize,
    /// Infra retries spent: from the first on the verifies run in clean target dirs.
    retries: u32,
}

/// What landing the first `k` of a batch needs to know.
struct Landing<'a> {
    joined: &'a [Ready],
    tips: &'a [String],
    k: usize,
    flaky: bool,
    retries: u32,
    target: &'a str,
    t0: &'a str,
}

impl Run<'_, '_, '_> {
    /// Steps 2-4 and the holds of one item, then it waits for the batch.
    fn prepare(&mut self, it: &MergeItem) -> Result<Prepared> {
        let pid = std::process::id();
        let mine = self.svc.tx(|tx| queue::mark_running(tx, &it.id, pid))?;
        let task = self.svc.read(|c| must_task(c, &it.task_id))?;
        if !mine {
            let now = self.svc.read(|c| queue::must(c, &it.id))?;
            return Ok(Prepared::Ended(report(&now, &task, None), Step::Next));
        }
        self.prepare_only = true;
        let end = match self.steps(it, &task) {
            Ok(e) => e,
            Err(e) => End::Held(format!("merge failed: {e}")),
        };
        self.prepare_only = false;
        match end {
            // The rebase moved the branch and recorded its head: the item says so too.
            End::Ready(rb) => Ok(Prepared::Ready(Box::new(Ready {
                it: MergeItem {
                    head_sha: rb.head.clone(),
                    ..it.clone()
                },
                task,
                rb,
            }))),
            end => {
                let (rep, step) = self.finish(it, &task, end)?;
                Ok(Prepared::Ended(rep, step))
            }
        }
    }

    /// Back to the queue, as they were: the gate has not decided on them.
    fn requeue(&self, items: &[Ready]) -> Result<()> {
        self.svc.tx(|tx| {
            for r in items {
                queue::requeue(tx, &r.it.id, r.it.reason.as_deref(), false)?;
            }
            Ok(())
        })
    }

    /// Verifies and lands `group` (two or more queued items of one board) together.
    pub(super) fn batch(&mut self, group: &[MergeItem]) -> Result<Batched> {
        let mut out = Batched::default();
        let mut ready: Vec<Ready> = Vec::new();
        for it in group {
            match self.prepare(it)? {
                Prepared::Ready(r) => ready.push(*r),
                Prepared::Ended(rep, step) => {
                    let halt = !matches!(step, Step::Next);
                    out.items.push((rep, step));
                    if halt {
                        break;
                    }
                }
            }
        }
        let halted = out.items.iter().any(|(_, s)| !matches!(s, Step::Next));
        if halted || self.stopped() {
            self.requeue(&ready)?;
            if !halted {
                out.stop = Some("stopped".into());
            }
            return Ok(out);
        }
        // Only items rebased onto the same target tip belong together.
        let Some(t0) = ready.first().map(|r| r.rb.t0.clone()) else {
            return Ok(out);
        };
        let (mut ready, other): (Vec<Ready>, Vec<Ready>) =
            ready.into_iter().partition(|r| r.rb.t0 == t0);
        self.requeue(&other)?;
        if ready.len() < 2 {
            if let Some(r) = ready.pop() {
                out.items.push(self.gate_marked(&r.it, &r.task)?);
            }
            return Ok(out);
        }
        let (Some(target), Some(argv)) =
            (self.board.target_ref.clone(), self.board.verify_run_argv())
        else {
            self.requeue(&ready)?;
            out.off = true;
            return Ok(out);
        };
        let ran = Cell::new(false);
        let ids: Vec<(String, Option<String>)> = ready
            .iter()
            .map(|r| (r.it.id.clone(), r.it.reason.clone()))
            .collect();
        let repo = Git::new(self.repo.cwd());
        let solo = at_commit(&repo, &t0, Slot::Batch, |dir| {
            ran.set(true);
            self.integrate(dir, ready, &target, &argv, &t0, &mut out)
        });
        self.drop_fresh();
        match solo {
            Ok((Some(r), _)) => out.items.push(self.gate_marked(&r.it, &r.task)?),
            Ok((None, _)) => {}
            // The integration worktree could not be made: no batch, every item alone.
            Err(e) if !ran.get() => {
                crate::hooks::log_error(
                    self.svc.store().path(),
                    "merge",
                    &format!("batch: no integration worktree: {e}"),
                );
                self.svc.tx(|tx| {
                    for (id, reason) in &ids {
                        queue::requeue(tx, id, reason.as_deref(), false)?;
                    }
                    Ok(())
                })?;
                out.off = true;
            }
            Err(e) => return Err(e),
        }
        Ok(out)
    }

    /// Builds the integration branch in `dir`, verifies it and lands what is green. `Some` is the
    /// one item left to gate alone.
    fn integrate(
        &mut self,
        dir: &Path,
        ready: Vec<Ready>,
        target: &str,
        argv: &[String],
        t0: &str,
        out: &mut Batched,
    ) -> Result<Option<Ready>> {
        let dg = Git::new(dir);
        let mut tips = vec![t0.to_owned()];
        let mut joined: Vec<Ready> = Vec::new();
        let mut apart: Vec<Ready> = Vec::new();
        for r in ready {
            self.lock.beat();
            let msg = format!("thrust: merge {}", r.task.key);
            match run_ident(&dg, &["merge", "--no-ff", "-q", "-m", &msg, &r.rb.head]) {
                Ok(_) => {
                    tips.push(commit_of(&dg, "HEAD")?);
                    joined.push(r);
                }
                Err(_) => {
                    // It overlaps what is already merged: it takes the gate alone, once those
                    // have landed and it is rebased onto them.
                    let _ = dg.run(&["merge", "--abort"]);
                    let last = tips.last().map_or(t0, String::as_str);
                    let _ = dg.run(&["reset", "-q", "--hard", last]);
                    apart.push(r);
                }
            }
        }
        self.requeue(&apart)?;
        if joined.len() < 2 {
            if joined.is_empty() {
                out.off = true;
            }
            return Ok(joined.pop());
        }
        let n = joined.len();
        let mut p = Prefixes {
            dir,
            joined: &joined,
            tips: &tips,
            argv,
            t0,
            at: n,
            retries: 0,
        };
        let split = match self.probe(&mut p, n)? {
            Probe::Green { flaky } => Split { green: n, flaky },
            Probe::Abort(a) => {
                self.abort(&joined, t0, a, out)?;
                return Ok(None);
            }
            Probe::Red => match bisect(n, &mut |k| self.probe(&mut p, k))? {
                Ok(s) => s,
                Err(a) => {
                    self.abort(&joined, t0, a, out)?;
                    return Ok(None);
                }
            },
        };
        let retries = p.retries;
        if split.green > 0 {
            let l = Landing {
                joined: &joined,
                tips: &tips,
                k: split.green,
                flaky: split.flaky,
                retries,
                target,
                t0,
            };
            if !self.land(&l, out)? {
                self.requeue(&joined[split.green..])?;
                return Ok(None);
            }
        }
        if split.green < n {
            // Those behind the culprit start over; it gates alone on the target as it now is.
            self.requeue(&joined[split.green + 1..])?;
            let c = &joined[split.green];
            out.items.push(self.gate_marked(&c.it, &c.task)?);
        }
        Ok(None)
    }

    /// Verifies the integration branch's first `k` merges.
    fn probe(&mut self, p: &mut Prefixes<'_>, k: usize) -> Result<Probe> {
        if p.at != k {
            let g = Git::new(p.dir);
            g.run(&["checkout", "-f", "-q", "--detach", &p.tips[k]])
                .map_err(git_err)?;
            g.run(&["clean", "-fdq"]).map_err(git_err)?;
            p.at = k;
        }
        let it = &p.joined[k - 1].it;
        Ok(
            match self.verify(it, p.argv, p.dir, p.t0, &mut p.retries)? {
                Gate::Ran(GateOutcome::Green { flaky, .. }) => Probe::Green { flaky },
                Gate::Ran(GateOutcome::OwnedRed { .. }) => Probe::Red,
                Gate::Ran(GateOutcome::BaseRed { tail }) => Probe::Abort(Abort::BaseRed(tail)),
                Gate::Ran(GateOutcome::Env { exit }) => Probe::Abort(Abort::Env(exit)),
                Gate::Infra(infra, used) => Probe::Abort(Abort::Infra(infra, used)),
                Gate::Stopped => Probe::Abort(Abort::Stopped),
            },
        )
    }

    /// A verify that could not decide ends the batch without landing: the first item takes the
    /// blame a lone item would, the rest wait.
    fn abort(&mut self, joined: &[Ready], t0: &str, a: Abort, out: &mut Batched) -> Result<()> {
        let first = &joined[0];
        let end = match a {
            // Nothing is recorded: the items stay running and the next drain recovers them.
            Abort::Stopped => {
                out.stop = Some("stopped".into());
                return Ok(());
            }
            Abort::BaseRed(tail) => End::Paused(t0.to_owned(), tail),
            Abort::Env(exit) => End::Held(env_hold(exit, &first.task.id)),
            Abort::Infra(infra, used) => End::Held(infra_hold(&infra, used, &first.task.id)),
        };
        out.items.push(self.finish(&first.it, &first.task, end)?);
        self.requeue(&joined[1..])
    }

    /// Moves the target to the first `l.k` merges and lands those items. `false` when nothing
    /// landed: every one of the `k` items is then settled (stale, waiting for a person, held) or
    /// back in the queue.
    fn land(&mut self, l: &Landing<'_>, out: &mut Batched) -> Result<bool> {
        let items = &l.joined[..l.k];
        // What was tested holds every one of them: one that went stale cannot be left out now.
        for (i, r) in items.iter().enumerate() {
            let why = match self.claim_check(&r.it)? {
                Some(why) => Some(why),
                None if !Self::holds(&Git::new(&r.rb.wt), &r.it.branch, &r.rb.head)? => Some(
                    "the branch was rewritten after the gate: what was tested is not its work"
                        .to_owned(),
                ),
                None => None,
            };
            if let Some(why) = why {
                out.items
                    .push(self.finish(&r.it, &r.task, End::Stale(why))?);
                self.requeue(&items[..i])?;
                self.requeue(&items[i + 1..])?;
                return Ok(false);
            }
        }
        let ids: Vec<&str> = items.iter().map(|r| r.it.id.as_str()).collect();
        self.svc.tx(|tx| {
            for (i, r) in items.iter().enumerate() {
                queue::set_sha(tx, &r.it.id, "gate_sha", &l.tips[i + 1])?;
                record_gate_step(
                    tx,
                    &r.it.id,
                    &GateStep {
                        step: "batch",
                        ok: true,
                        ms: 0,
                        cached: false,
                        detail: json!({
                            "sha": l.tips[l.k],
                            "gate": l.tips[i + 1],
                            "size": l.k,
                            "of": l.joined.len(),
                            "items": ids,
                        }),
                    },
                )?;
            }
            Ok(())
        })?;
        if let Some(f) = self.o.after_gate.as_mut() {
            for (i, r) in items.iter().enumerate() {
                f(&r.it, &l.tips[i + 1]);
            }
        }
        let mut quality = crate::service::merge::quality::warnings(&self.repo, l.t0, &l.tips[l.k]);
        let adv = match advance(&self.repo, l.target, l.t0, &l.tips[l.k]) {
            Ok(a) => a,
            Err(AdvanceError::Moved) => {
                // The target moved under a verify: every item starts over, each on its own.
                self.requeue(items)?;
                out.off = true;
                return Ok(false);
            }
            Err(e @ (AdvanceError::TargetDirty(_) | AdvanceError::TargetMovedInWorktree)) => {
                let first = &items[0];
                let end = requeue_waiting(&first.it, e.to_string());
                out.items.push(self.finish(&first.it, &first.task, end)?);
                self.requeue(&items[1..])?;
                return Ok(false);
            }
            Err(AdvanceError::Git(e)) => {
                let first = &items[0];
                let why = format!("advancing {} failed: {e}", l.target);
                out.items
                    .push(self.finish(&first.it, &first.task, End::Held(why))?);
                self.requeue(&items[1..])?;
                out.off = true;
                return Ok(false);
            }
        };
        for (i, r) in items.iter().enumerate() {
            let tip = branch_sha(&Git::new(&r.rb.wt), &r.it.branch)?.unwrap_or_default();
            let mut note = landed_note(&adv, &tip, &r.rb.head, &r.it.branch);
            note.push(format!(
                "batch: {} verified together at {}",
                l.k,
                short(&l.tips[l.k])
            ));
            if l.flaky {
                note.push("flaky: verify was green only on the rerun".into());
            }
            note.extend(r.rb.notes.iter().cloned());
            if i + 1 == l.k {
                note.append(&mut quality);
            }
            if l.retries > 0 {
                note.push(INFRA_GREEN_NOTE.into());
            }
            out.items
                .push(self.finish(&r.it, &r.task, End::Landed(note, l.tips[i].clone()))?);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Prefixes of `culprit` items or more are red; returns the prefixes probed, in order.
    fn find(n: usize, culprit: usize) -> (Split, Vec<usize>) {
        let mut probed = Vec::new();
        let split = bisect(n, &mut |k| {
            probed.push(k);
            Ok(if k >= culprit {
                Probe::Red
            } else {
                Probe::Green { flaky: false }
            })
        })
        .unwrap()
        .unwrap();
        (split, probed)
    }

    #[test]
    fn bisect_finds_the_first_red_prefix() {
        // Items are 1-based: `culprit` is the item whose merge turns the prefix red.
        for n in 2..=8 {
            for culprit in 1..=n {
                let (split, _) = find(n, culprit);
                assert_eq!(split.green, culprit - 1, "n={n} culprit={culprit}");
            }
        }
    }

    #[test]
    fn bisect_probes_few_prefixes() {
        // One red of four: the whole is red, then the halves and the prefix before the culprit.
        assert_eq!(find(4, 3).1, [2, 3]);
        assert_eq!(find(4, 1).1, [2, 1]);
        assert_eq!(find(4, 4).1, [2, 3]);
        assert_eq!(find(2, 2).1, [1]);
        assert_eq!(find(2, 1).1, [1]);
        assert_eq!(find(1, 1).1, Vec::<usize>::new());
    }

    #[test]
    fn bisect_keeps_the_flaky_flag_of_the_green_prefix_it_lands() {
        let split = bisect(4, &mut |k| {
            Ok(if k >= 4 {
                Probe::Red
            } else {
                Probe::Green { flaky: k == 2 }
            })
        })
        .unwrap()
        .unwrap();
        assert_eq!(
            split,
            Split {
                green: 3,
                flaky: false
            }
        );
        let split = bisect(4, &mut |k| {
            Ok(if k >= 3 {
                Probe::Red
            } else {
                Probe::Green { flaky: k == 2 }
            })
        })
        .unwrap()
        .unwrap();
        assert_eq!(
            split,
            Split {
                green: 2,
                flaky: true
            }
        );
    }

    #[test]
    fn bisect_hands_back_a_probe_that_cannot_decide() {
        let r = bisect(4, &mut |_| Ok(Probe::Abort(Abort::Stopped))).unwrap();
        assert!(matches!(r, Err(Abort::Stopped)));
    }
}
