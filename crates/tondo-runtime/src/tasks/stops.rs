//! Why a task stops, and up to where (language 11.15, 11.17 and 15.9).
//!
//! A task is inside of blocks, one within another. Each reason to stop comes from a
//! place among them, and unwinds the task to it: a cancel from outside of them all,
//! the panic of a task of a `recover` from that `recover`, and a deadline that
//! passed from the `within` that set it. Whoever may stop a task asks `stop_for`,
//! with the reasons that there are and the place that asks, and nobody else decides.

use super::*;
use crate::panics::panics;

/// What a task is inside of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Block {
    /// A `within` with a deadline.
    Within,
    Recover,
    /// A `defer` that runs, and whether the cancel ended a wait of it: its code
    /// unwinds to it.
    Defer(bool),
    /// The cleanups of a frame that something unwinds, which waits in `paused`.
    Unwinding,
    /// A function that C called.
    C,
    /// Passing on a write to a child's pipe (11.15).
    ChildInput,
}

impl Block {
    /// Whether a cleanup runs in it.
    fn cleans(self) -> bool {
        matches!(self, Block::Defer(_) | Block::Unwinding)
    }
}

/// The blocks a task is inside of, the innermost last. Only the task changes them,
/// and only while it runs: whoever holds `waiting_lock` and sees that it waits may
/// read them.
pub(crate) struct Blocks(Vec<Block>);

impl Blocks {
    pub(super) const NONE: Blocks = Blocks(Vec::new());

    #[inline]
    pub(crate) fn enter(&mut self, block: Block) {
        self.0.push(block);
    }

    /// The same with a function that C called inside of them all, in `room`: no
    /// allocation while they fit there.
    pub(super) fn with_c(&self, mut room: Vec<Block>) -> Blocks {
        room.extend_from_slice(&self.0);
        room.push(Block::C);
        Blocks(room)
    }

    /// The room of `with_c`, for the next.
    pub(super) fn into_room(mut self) -> Vec<Block> {
        self.0.clear();
        self.0
    }

    /// The innermost of its kind ends, which may leave one inside it: the panic
    /// that a `recover` stops waits in `paused` as the `recover` goes.
    #[inline]
    pub(crate) fn leave(&mut self, block: Block) {
        if self.0.last() == Some(&block) {
            self.0.pop();
        } else {
            self.leave_from_inside(block);
        }
    }

    #[cold]
    #[inline(never)]
    fn leave_from_inside(&mut self, block: Block) {
        if let Some(at) = self.0.iter().rposition(|&other| other == block) {
            self.0.remove(at);
        }
    }

    fn innermost_defer(&self) -> Option<usize> {
        self.0.iter().rposition(|block| matches!(block, Block::Defer(_)))
    }

    /// The innermost `defer` ended: whether it was cut short, if one ran.
    #[inline]
    pub(super) fn leave_defer(&mut self) -> Option<bool> {
        if let Some(&Block::Defer(cut)) = self.0.last() {
            self.0.pop();
            return Some(cut);
        }
        self.leave_defer_from_inside()
    }

    #[cold]
    #[inline(never)]
    fn leave_defer_from_inside(&mut self) -> Option<bool> {
        let cut = self.is_cut();
        if let Some(at) = self.innermost_defer() {
            self.0.remove(at);
        }
        cut
    }

    /// Whether the innermost `defer` is cut short, if one runs.
    pub(super) fn is_cut(&self) -> Option<bool> {
        self.innermost_defer().map(|at| self.0[at] == Block::Defer(true))
    }

    /// Says so of it, or not; false when none runs.
    pub(super) fn cuts(&mut self, short: bool) -> bool {
        let at = self.innermost_defer();
        if let Some(at) = at {
            self.0[at] = Block::Defer(short);
        }
        at.is_some()
    }

    /// Whether a `defer` runs.
    #[inline]
    pub(crate) fn runs_defer(&self) -> bool {
        !self.0.is_empty() && self.innermost_defer().is_some()
    }

    /// How many `defer`s run.
    #[inline(never)]
    pub(crate) fn defers(&self) -> usize {
        self.0.iter().filter(|block| matches!(block, Block::Defer(_))).count()
    }

    /// The time that a cleanup gives itself: the place of the outermost `within` of
    /// the innermost cleanup that has one. What comes from outside it waits for it
    /// to end (11.15).
    pub(crate) fn own_time(&self) -> Option<usize> {
        own_time(&self.0)
    }

    /// The innermost block that holds what comes from outside it: the time of a
    /// cleanup, or a call from C or a write to a child until the program ends.
    fn holds(&self, over: bool) -> Option<usize> {
        let held = if over { None } else { self.0.iter().rposition(|b| matches!(b, Block::C | Block::ChildInput)) };
        self.own_time().max(held)
    }

    /// Whether the program's end releases a deadline.
    pub(super) fn held_until_end(&self) -> bool {
        self.holds(false) != self.holds(true)
    }

    /// A `within` starts: whether a `defer` enters it, which so has its time.
    #[inline]
    pub(super) fn enter_within(&mut self) -> bool {
        let gives = self.gives_time();
        self.enter(Block::Within);
        gives
    }

    /// The innermost `within` ends: whether a `defer` had entered it.
    #[inline]
    pub(super) fn leave_within(&mut self) -> bool {
        if self.0.last() == Some(&Block::Within) {
            self.0.pop();
            return self.gives_time();
        }
        self.leave_within_from_inside()
    }

    #[cold]
    #[inline(never)]
    fn leave_within_from_inside(&mut self) -> bool {
        let gave = self.of_cleanups().last() == Some(true);
        self.leave(Block::Within);
        gave
    }

    /// Whether a `within` that starts here gives its time to a cleanup: a `defer`
    /// runs with no `within` of its.
    #[inline]
    fn gives_time(&self) -> bool {
        !matches!(self.0.last(), None | Some(Block::Within)) && self.runs_defer_without_time()
    }

    #[inline(never)]
    fn runs_defer_without_time(&self) -> bool {
        let last = self.0.iter().rev().find(|block| matches!(block, Block::Defer(_) | Block::Within));
        last.is_some_and(|&block| block != Block::Within)
    }

    /// Of each `within`, whether a `defer` entered it and so has its time, which
    /// one inside it does not give again.
    pub(super) fn of_cleanups(&self) -> impl Iterator<Item = bool> {
        let mut fresh = false;
        self.0.iter().filter_map(move |block| match block {
            Block::Defer(_) => {
                fresh = true;
                None
            }
            Block::Within => Some(std::mem::take(&mut fresh)),
            _ => None,
        })
    }

    /// Whether the task is in a function that C called since it entered its
    /// innermost `recover`, or since it started if it runs none.
    pub(crate) fn below_c(&self) -> bool {
        self.0.iter().rev().take_while(|&&block| block != Block::Recover).any(|&block| block == Block::C)
    }

    /// How many frames' cleanups run, or panics wait for their `recover` to read them.
    pub(crate) fn unwindings(&self) -> usize {
        self.0.iter().filter(|&&block| block == Block::Unwinding).count()
    }

    /// Whether no `defer` runs inside of its innermost `recover`; false with none.
    pub(crate) fn innermost_recover_runs(&self) -> bool {
        let inner = self.0.iter().rev().find(|block| matches!(block, Block::Recover | Block::Defer(_)));
        inner == Some(&Block::Recover)
    }

    /// What is around the innermost of its `recover`s that has no more than
    /// `unwindings` around it.
    pub(crate) fn recover_in(&self, unwindings: usize) -> Option<&[Block]> {
        let around = |at: usize| self.0[..at].iter().filter(|&&block| block == Block::Unwinding).count();
        let at = (0..self.0.len()).rev().find(|&at| self.0[at] == Block::Recover && around(at) <= unwindings)?;
        Some(&self.0[..at])
    }

    /// Those of a kind are over, all of them.
    pub(crate) fn leave_all(&mut self, block: Block) {
        self.0.retain(|&other| other != block);
    }

    /// Where the one of a kind that has `level` of its kind around it is.
    pub(crate) fn place(&self, block: Block, level: usize) -> u32 {
        let of_kind = self.0.iter().enumerate().filter(|&(_, &other)| other == block);
        of_kind.map(|(at, _)| at).nth(level).expect("a block that the task is inside of") as u32
    }

    /// How many of its kind are around the block at `at`, if it is of that kind.
    pub(crate) fn level(&self, block: Block, at: u32) -> Option<usize> {
        let at = at as usize;
        (self.0.get(at) == Some(&block)).then(|| self.0[..at].iter().filter(|&&other| other == block).count())
    }
}

/// Why a task would stop, with the place of the block that it comes from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Reason {
    Cancel,
    Panic(u32),
    /// A tool ends what it has the task run, in a `recover` of its own.
    Ended(u32),
    Deadline(u32),
}

/// What asks whether the task stops.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Place {
    /// Before a call that brings something, takes a turn or starts a task under a
    /// limit, which is then not made.
    Before,
    /// After such a call, which did not wait.
    Brought,
    /// After any other call that may panic, and did not wait.
    Other,
    /// `tasks.checkpoint()`, or a turn of a loop that waits.
    Checkpoint,
    /// A wait that is not ready.
    Wait,
    /// The wait for a task that the running one lets go of.
    Release,
}

/// Why a task stops, and the innermost cleanup inside of where that comes from,
/// which is then what ends.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Stop {
    pub(crate) reason: Reason,
    pub(crate) cleanup: Option<usize>,
}

fn own_time(blocks: &[Block]) -> Option<usize> {
    let mut found = None;
    let mut fresh = false;
    for (at, &block) in blocks.iter().enumerate() {
        if matches!(block, Block::Defer(_)) {
            fresh = true;
        } else if block == Block::Within && fresh {
            (found, fresh) = (Some(at), false);
        }
    }
    found
}

/// Whether a task inside of `blocks` stops where `place` asks, for the first of
/// `reasons` that acts there. They come in their order: the cancel, the panics from
/// the innermost, and the deadlines from the first that passed. The program is `over`
/// once its end began.
pub(crate) fn stop_for(
    blocks: &[Block],
    reasons: impl IntoIterator<Item = Reason>,
    place: Place,
    over: bool,
) -> Option<Stop> {
    reasons.into_iter().find_map(|reason| {
        let (from, deadline) = match reason {
            Reason::Cancel => (None, false),
            Reason::Panic(at) | Reason::Ended(at) => (Some(at as usize), false),
            Reason::Deadline(at) => (Some(at as usize), true),
        };
        // The time that a cleanup gives itself holds what comes from outside it, but not
        // a tool, which ends the whole of what it has the task run.
        if !matches!(reason, Reason::Ended(_)) && from < own_time(blocks) {
            return None;
        }
        let first = from.map_or(0, |at| at + 1);
        let inside = &blocks[first..];
        let panic = matches!(reason, Reason::Panic(_) | Reason::Ended(_));
        // Nothing unwinds through C: a function that C called goes on, and its waits,
        // until C has it back (11.15), or until the program ends, which waits for
        // nobody. The panic of another task ends a wait of its own, which has nothing
        // to give it (15.9), and the program, which a tool that goes does not.
        let reaches = match reason {
            Reason::Panic(_) => matches!(place, Place::Wait | Place::Checkpoint),
            _ => over,
        };
        // The handoff to a child's input holds only cancellation and deadlines.
        let held = !over && inside.last() == Some(&Block::ChildInput);
        if held && matches!(reason, Reason::Cancel | Reason::Deadline(_)) {
            return None;
        }
        if inside.contains(&Block::C) && !reaches {
            return None;
        }
        // In a cleanup only a wait stops.
        let cleanup = inside.iter().rposition(|block| block.cleans()).map(|at| first + at);
        let stops = match place {
            Place::Wait | Place::Release => true,
            Place::Before | Place::Checkpoint => cleanup.is_none(),
            Place::Brought => cleanup.is_none() && !deadline,
            Place::Other => cleanup.is_none() && panic,
        };
        stops.then_some(Stop { reason, cleanup })
    })
}

/// The check after a call at which a cancelled task that came to no wait stops. Few
/// calls come between one that opens something and the `defer` that closes it, and
/// whoever waits for a loop that never waits has to wait for these turns of it.
const PASSES: u8 = 20;

impl Task {
    /// Whether it stops where `place` asks. `late` is the level of the `within` whose
    /// deadline passed, the nearest of those that may stop it.
    #[inline]
    pub(crate) fn stops_at(&self, place: Place, late: Option<usize>) -> Option<Stop> {
        // Nearly always there is no reason.
        if late.is_some() || self.is_asked() { self.stops_for_one(place, late) } else { None }
    }

    /// Whether it was cancelled, or a task of one of its `recover`s panicked: what
    /// may stop it besides a deadline.
    #[inline]
    pub(super) fn is_asked(&self) -> bool {
        self.cancelled.load(Ordering::Acquire) || self.alarm.load(Ordering::Acquire)
    }

    #[cold]
    #[inline(never)]
    fn stops_for_one(&self, place: Place, late: Option<usize>) -> Option<Stop> {
        let cancel = self.cancelled.load(Ordering::Acquire).then_some(Reason::Cancel);
        let late = late.map(|level| self.deadline(level));
        stop_for(&self.blocks.0, cancel.into_iter().chain(panics(self)).chain(late), place, ending::begun())
    }

    /// Whether one reason alone ends its wait. Another thread that brings one asks
    /// with `waiting_lock` held, and the task waiting.
    pub(super) fn wait_stops(&self, reason: Reason) -> Option<Stop> {
        stop_for(&self.blocks.0, [reason], self.waits_at(), ending::begun())
    }

    /// Whether one of the panics that wait for it stops it where `place` asks.
    #[inline]
    pub(crate) fn panic_stops_at(&self, place: Place) -> Option<Reason> {
        if self.alarm.load(Ordering::Acquire) { self.stops_for_a_panic(place) } else { None }
    }

    #[cold]
    #[inline(never)]
    fn stops_for_a_panic(&self, place: Place) -> Option<Reason> {
        stop_for(&self.blocks.0, panics(self), place, ending::begun()).map(|stop| stop.reason)
    }

    /// Whether its cancel stops it as a call returns: where a wait of it was cut, or
    /// a call that brings something was not made. What a call that ended gave stays
    /// with the task, so that the `defer` that closes it is registered: the task goes
    /// on to its next wait, or for `PASSES` of these checks, as one that computes may
    /// come to none. Not while the program ends, whose cleanups have a time (11.15).
    #[inline]
    pub(super) fn cancel_stops(&mut self) -> bool {
        self.cancelled.load(Ordering::Acquire) && self.cancel_stops_now()
    }

    #[cold]
    #[inline(never)]
    fn cancel_stops_now(&mut self) -> bool {
        let over = ending::begun();
        if !self.is_cut() && stop_for(&self.blocks.0, [Reason::Cancel], Place::Brought, over).is_some() {
            self.passed = self.passed.saturating_add(1);
            if self.passed >= PASSES || over {
                self.is_cut_short();
            }
        }
        self.is_cut()
    }

    #[cold]
    #[inline(never)]
    fn cancel_ends(&self, place: Place) -> bool {
        self.is_cut() || stop_for(&self.blocks.0, [Reason::Cancel], place, ending::begun()).is_some()
    }

    /// Whether its cancel goes on from the `recover` that it has left, which stopped
    /// the panic of a task of its: as after a call, and nothing counts that it asks.
    pub(crate) fn cancel_goes_on(&self) -> bool {
        self.cancelled.load(Ordering::Acquire) && self.cancel_ends(Place::Brought)
    }

    /// Whether the panic of a task of its `recover` that came stops it after what a
    /// `defer` that comes next may undo, as a call of C: the `PASSES`th of these
    /// checks hears it, as a loop may ask nowhere else (15.9), and each panic has its
    /// own count. One that ended a wait below that call, which has nothing to go on
    /// with, is heard at once.
    #[inline]
    pub(crate) fn hears_late(&self) -> bool {
        self.told.is_some() || (self.alarm.load(Ordering::Acquire) && self.puts_off())
    }

    #[cold]
    #[inline(never)]
    fn puts_off(&self) -> bool {
        let over = ending::begun();
        let stops = |reason| stop_for(&self.blocks.0, [reason], Place::Other, over).is_some();
        crate::panics::put_off(self, stops) >= PASSES
    }

    /// Whether its cancel takes it out of the block that it leaves: its cleanup has
    /// no time of its own that holds it, or something cut that short.
    pub(crate) fn cancel_leaves(&self) -> bool {
        self.cancelled.load(Ordering::Acquire) && self.cancel_ends(Place::Wait)
    }

    /// What its waits ask as.
    pub(super) fn waits_at(&self) -> Place {
        if self.lets_go { Place::Release } else { Place::Wait }
    }

    /// The reason that the deadline of the `within` at `level` is.
    pub(super) fn deadline(&self, level: usize) -> Reason {
        Reason::Deadline(self.blocks.place(Block::Within, level))
    }

    /// The level of the `within` with the nearest deadline, of those whose place among
    /// the blocks is `first` or further in; of two at once, the outer.
    pub(crate) fn nearest(&self, first: usize) -> Option<usize> {
        if first == 0 {
            let withins = self.withins.iter().enumerate();
            return withins.min_by_key(|(_, within)| within.at).map(|(level, _)| level);
        }
        let blocks = self.blocks.0.iter().enumerate();
        let places = blocks.filter(|&(_, &block)| block == Block::Within).map(|(at, _)| at);
        let withins = places.zip(&self.withins).enumerate().filter(|&(_, (at, _))| at >= first);
        withins.min_by_key(|(_, (_, within))| within.at).map(|(level, _)| level)
    }

    /// The same, of those whose deadline may stop it here: one that something holds
    /// waits for that to end (`stop_for`).
    #[inline]
    pub(super) fn nearest_to_stop(&self) -> Option<usize> {
        match self.blocks.0[..] {
            _ if self.withins.is_empty() => None,
            [Block::Within] => Some(0),
            _ => self.nearest_of_many(),
        }
    }

    #[inline(never)]
    fn nearest_of_many(&self) -> Option<usize> {
        self.nearest(self.blocks.holds(ending::begun()).unwrap_or(0))
    }

    /// Whether what it lets go of here goes with what it unwinds from: in a cleanup
    /// that a panic or a deadline runs, unless something inside of that holds it.
    pub(super) fn drops(&self) -> bool {
        let unwinds = self.blocks.0.iter().rposition(|&block| block == Block::Unwinding);
        unwinds.is_some() && self.blocks.holds(false) < unwinds
    }

    /// Whether it was told to stop and has not left yet what that ends: its waits
    /// end at once until it has.
    pub(super) fn is_told(&self) -> bool {
        self.told.is_some() || (self.cancelled.load(Ordering::Acquire) && self.is_cut())
    }

    /// A wait of it, or what may wait, ends with nothing to give: the check after
    /// the call finds why.
    pub(super) fn is_told_to(&mut self, stop: Stop) {
        if stop.reason == Reason::Cancel {
            // The task itself has its cancel, and here that this ended there
            // (`tondo_rt_cancelled`).
            self.is_cut_short();
        } else if self.told.replace(stop.reason).is_none() {
            attend(true);
        }
    }

    /// Its innermost `within` ends: if it was told the deadline of that one, that goes
    /// with it.
    #[inline]
    pub(crate) fn forgets_deadline(&mut self) {
        if self.told.is_some() {
            self.forgets();
        }
    }

    #[cold]
    #[inline(never)]
    fn forgets(&mut self) {
        if self.told == Some(self.deadline(self.withins.len() - 1)) {
            self.take_told();
        }
    }

    /// What it was told, which it now unwinds for or has left.
    #[inline]
    pub(crate) fn take_told(&mut self) -> Option<Reason> {
        self.told?;
        attend(false);
        self.told.take()
    }
}

#[cfg(test)]
mod table;
