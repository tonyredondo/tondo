//! Joins: the handle `spawn` gives, which keeps a task's result until `wait`
//! moves it out, and wakes the tasks that wait for it (docs/refactor.md,
//! phase 2).

use super::*;

/// The waits for a task's end: most often one, kept in place, and the rest
/// beside it, so that a join waited for once allocates nothing for it.
#[derive(Default)]
pub(super) struct Waiters {
    first: Option<(*const Wait, usize)>,
    rest: Vec<(*const Wait, usize)>,
}

impl Waiters {
    pub(super) fn push(&mut self, waiter: (*const Wait, usize)) {
        match self.first {
            None => self.first = Some(waiter),
            Some(_) => self.rest.push(waiter),
        }
    }

    /// Every entry of a wait, as `select` makes one for each case.
    pub(super) fn remove(&mut self, wait: *const Wait) {
        self.rest.retain(|&(w, _)| w != wait);
        if self.first.is_some_and(|(w, _)| w == wait) {
            self.first = self.rest.pop();
        }
    }

    pub(super) fn take(&mut self) -> impl Iterator<Item = (*const Wait, usize)> {
        self.first.take().into_iter().chain(std::mem::take(&mut self.rest))
    }
}

/// The handle `spawn` returns (11.11). `rc` counts the program's references;
/// the task itself only touches the object until it marks it done, and the
/// last reference waits for that before freeing it. The result lives here
/// until `wait` moves it out.
#[repr(C)]
pub struct JoinObject {
    pub(super) rc: AtomicUsize,
    pub(super) lock: AtomicBool,
    pub(super) done: bool,
    pub(super) taken: bool,
    /// The tag of a result that failed, when the result is `T ! E`, or -1;
    /// and whether it is among `UNREAD`. In what would be padding.
    pub(super) failed: i8,
    pub(super) unread: bool,
    pub(super) waiters: Waiters,
    pub(super) result: *mut u8,
    pub(super) size: usize,
    pub(super) align: usize,
    pub(super) release: Option<Release>,
    /// The group that observes the task's end, and its index there.
    pub(super) group: *mut GroupObject,
    pub(super) index: usize,
    /// The task, alive while it is not done.
    pub(super) task: *mut Task,
    /// Let go with `detach()`, or by a collection (`leave_to_task`): the task
    /// holds a reference until it ends.
    pub(super) detached: bool,
    /// The task ended in a panic that went to the `recover` it belongs to:
    /// `panic` is a copy, for whoever waits for the task all the same.
    pub(super) delivered: bool,
    /// The task ended with no value: a cancellation ended it, or the end of
    /// the program. `result` holds zeros, which are no value of its type;
    /// a `Unit`, of no bytes, lacks nothing, and its wait says that the task
    /// ended, as it did.
    pub(super) empty: bool,
    /// Visits the result for the cycle collector, when it may refer back
    /// to the join, which is then registered with it.
    pub(super) visit: Option<Visit>,
    /// Who holds the block: the program, until its references are gone
    /// and the task is done, and the task, until it is freed.
    pub(super) holders: AtomicU8,
    /// The panic the task ended with, which goes on in whoever waits for
    /// it (language 15.9).
    pub(super) panic: Option<Box<crate::panics::Record>>,
    /// How a dump shows a result that failed.
    pub(super) show: Option<View>,
}

/// How many joins hold a panic that went to no `recover` and that nobody
/// took: more than none as `main` ends, a dead cycle may hold one, and a
/// collection then looks (`tell_untaken`). One that is told as nobody's
/// counts until the program ends with it.
static UNTAKEN: AtomicUsize = AtomicUsize::new(0);

impl JoinObject {
    /// The panic its task ended with, `delivered` when its `recover` has it.
    pub(super) fn keep_panic(&mut self, panic: Box<crate::panics::Record>, delivered: bool) {
        if !delivered {
            UNTAKEN.fetch_add(1, Ordering::SeqCst);
        }
        self.panic = Some(panic);
        self.delivered = delivered;
    }

    pub(super) fn take_panic(&mut self) -> Option<Box<crate::panics::Record>> {
        let panic = self.panic.take()?;
        if !self.delivered {
            UNTAKEN.fetch_sub(1, Ordering::SeqCst);
        }
        Some(panic)
    }

    /// Ends the program with the panic its task ended with, which nobody can
    /// wait for any more.
    fn tell_nobodys(&mut self) {
        if !self.delivered
            && let Some(panic) = self.panic.take()
        {
            crate::panics::nobodys(panic);
            // Only now, with the status the program ends with said: `main`,
            // which may end meanwhile, would find neither.
            UNTAKEN.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// Whether the task that ends has what nobody can take from it, as it is
    /// detached: a panic, or a result to let go of.
    fn unheard(&self) -> bool {
        self.detached && (self.panic.is_some() && !self.delivered || self.release.is_some() && !self.taken)
    }
}

/// Once `main` ended, on its thread: a panic that only the `Join` of a dead
/// cycle holds ends the program as it would had a collection come before
/// (16.7). A collection that is telling one has the lock that this one waits
/// for. With no panic left in a join, which is nearly always, it is a read.
#[cfg_attr(not(tondo_staticlib), allow(dead_code))]
#[inline(never)]
pub(super) fn tell_untaken() {
    if UNTAKEN.load(Ordering::SeqCst) > 0 {
        cycles::collect_all();
    }
}

/// How the program shows a value, appended to a builder.
pub(crate) type View = crate::compiled::View;

/// A task that ended with an error its handle holds and nobody read yet,
/// which a dump tells: as a program that waits for what the task would
/// have given, its cause.
pub(crate) struct Unread {
    pub(crate) join: usize,
    pub(crate) task: u64,
    pub(crate) spawned: Vec<usize>,
}

pub(crate) static UNREAD: Mutex<Vec<Unread>> = Mutex::new(Vec::new());

/// As a task whose result can fail ends, before anyone hears: whether it
/// failed, in which case it is unread until taken.
#[cold]
pub(super) unsafe fn note_failure(join: *mut JoinObject, task: &Task) {
    unsafe {
        let j = &mut *join;
        if j.result.is_null() || j.panic.is_some() || j.detached || !j.group.is_null() {
            return;
        }
        if *j.result as i8 != j.failed {
            return;
        }
        j.unread = true;
        let spawned = task.origin.as_ref().map_or(Vec::new(), |origin| origin.frames().to_vec());
        UNREAD.lock().unwrap_or_else(|e| e.into_inner()).push(Unread { join: join as usize, task: task.id, spawned });
    }
}

/// A result read, or its handle gone: no longer unread.
#[inline]
unsafe fn read(join: *mut JoinObject) {
    unsafe {
        if (*join).unread {
            forget(join);
        }
    }
}

#[cold]
unsafe fn forget(join: *mut JoinObject) {
    unsafe { (*join).unread = false };
    UNREAD.lock().unwrap_or_else(|e| e.into_inner()).retain(|unread| unread.join != join as usize);
}

impl Unread {
    /// The result, as the program's own code shows it: with `UNREAD` held, so
    /// that nobody frees it meanwhile.
    pub(crate) fn result(&self) -> String {
        let join = self.join as *const JoinObject;
        match unsafe { (*join).show } {
            Some(show) => unsafe { crate::debugger::viewed(show, (*join).result) },
            None => String::new(),
        }
    }
}

/// Each unread failure as the dump shows it: its task, where it was
/// spawned, and the result.
pub(crate) fn unread_failures() -> Vec<(u64, Vec<usize>, String)> {
    let unread = UNREAD.lock().unwrap_or_else(|e| e.into_inner());
    unread.iter().map(|unread| (unread.task, unread.spawned.clone(), unread.result())).collect()
}

/// A spawned task's join, the task itself while it is alive, and a result
/// of up to 16 bytes, in one allocation, which the thread that spawned the
/// task usually frees too.
#[repr(C)]
pub(super) struct Spawned {
    pub(super) join: JoinObject,
    pub(super) task: std::mem::MaybeUninit<Task>,
    pub(super) result: [u64; 2],
}

const _: () = assert!(
    size_of::<Spawned>() <= 640,
    "a spawn's block no longer fits the allocator's size class of 640 bytes, and takes one of 768: \
     lay the task's fields out so that they leave less padding, or put the new one behind a pointer"
);

thread_local! {
    /// The blocks of tasks that ended, which this thread's next spawns take,
    /// as Go keeps a goroutine that ended for the next: every block has the
    /// same size, and making one was an allocation of every spawn. Made when
    /// the thread first keeps one; what the runtime keeps for the thread frees
    /// them as it ends (`Kept`).
    static SPARE_BLOCKS: Cell<*mut Vec<*mut Spawned>> = const { Cell::new(std::ptr::null_mut()) };
}

/// This thread's spare blocks; none where it has kept none and collects.
fn spare_blocks() -> Option<&'static mut Vec<*mut Spawned>> {
    let mut blocks = SPARE_BLOCKS.with(Cell::get);
    if blocks.is_null() {
        blocks = first_spare_blocks();
    }
    // Nothing that holds them calls back here.
    unsafe { blocks.as_mut() }
}

/// Makes this thread's vector of spare blocks, with the room a first push
/// would give it, which grows as the thread keeps more; none under the
/// heap's check, which a block's stale use is to fault for. Apart, as it is
/// once a thread; but none while it collects, which may be for a shortage of memory,
/// on a thread that starts no tasks.
#[cold]
#[inline(never)]
fn first_spare_blocks() -> *mut Vec<*mut Spawned> {
    if cycles::collecting_here() {
        return std::ptr::null_mut();
    }
    let room = if crate::heap::checked::on() { 0 } else { FIRST_SPARE_BLOCKS };
    let blocks = Box::into_raw(Box::new(Vec::with_capacity(room)));
    kept().blocks.set(blocks);
    SPARE_BLOCKS.with(|cell| cell.set(blocks));
    blocks
}

/// Frees spare blocks: a thread's as it ends, and the vector with them
/// unless another thread may still read it.
pub(super) fn free_blocks(blocks: *mut Vec<*mut Spawned>, own: bool) {
    if blocks.is_null() {
        return;
    }
    for block in unsafe { (*blocks).drain(..) } {
        unsafe { std::alloc::dealloc(block.cast(), std::alloc::Layout::new::<Spawned>()) };
    }
    if own {
        SPARE_BLOCKS.with(|cell| {
            if cell.get() == blocks {
                cell.set(std::ptr::null_mut());
            }
        });
        drop(unsafe { Box::from_raw(blocks) });
    }
}

/// How many blocks a thread keeps, and the room it first makes for them.
const SPARE_BLOCK_LIMIT: usize = 64;
const FIRST_SPARE_BLOCKS: usize = 4;

/// Lets go of a spawned task's block for the program or for the task; the
/// last frees it, or keeps it for the next spawn.
pub(super) unsafe fn let_go(join: *mut JoinObject) {
    unsafe {
        if (*join).holders.fetch_sub(1, Ordering::AcqRel) != 1 {
            return;
        }
        let block = join as *mut Spawned;
        let result = (*join).result;
        if !result.is_null() && result != (&raw mut (*block).result).cast() {
            std::alloc::dealloc(result, std::alloc::Layout::from_size_align((*join).size, (*join).align).unwrap());
        }
        std::ptr::drop_in_place(block);
        // In its room, or in more up to the bound; a vector made with none,
        // under the heap's check, keeps none.
        if let Some(spare) = spare_blocks()
            && (spare.len() < spare.capacity() || (1..SPARE_BLOCK_LIMIT).contains(&spare.capacity()) && grows(spare))
        {
            spare.push(block);
        } else {
            std::alloc::dealloc(block.cast(), std::alloc::Layout::new::<Spawned>());
        }
    }
}

/// Makes more room for the thread's spare blocks, where there is memory for it: apart,
/// as it is a few times a thread, so that the usual keep tests only the room.
#[cold]
#[inline(never)]
fn grows(spare: &mut Vec<*mut Spawned>) -> bool {
    spare.try_reserve(1).is_ok()
}

/// Starts a task that calls the closure `body`, a `fn` object it takes,
/// and returns its `Join`. `kind`, `size` and `align` describe the result;
/// `release` frees one that is never taken.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_spawn(
    body: *mut u8,
    kind: u8,
    size: usize,
    align: usize,
    release: Option<Release>,
    visit: Option<Visit>,
    failed: i8,
    show: Option<View>,
) -> *mut JoinObject {
    start_workers();
    if crate::panics::alone_cannot("starts a task") {
        return unsafe { never_started(body, size, align, release, visit, failed, show) };
    }
    // A place of every limit around it, which may wait (11.17), in a
    // program that made one.
    let places = if limits::USED.load(Ordering::Relaxed) {
        let Some(places) = take_places() else {
            // Nothing was published. Let go of the body here, where
            // the task's trampoline would otherwise have done it.
            crate::panics::start_noted();
            unsafe { crate::tondo_rt_fn_release(body.cast()) };
            return std::ptr::null_mut();
        };
        places
    } else {
        std::ptr::null_mut()
    };
    let block = new_join(size, align, release, visit, failed, show);
    let join = block as *mut JoinObject;
    if visit.is_some() {
        cycles::remember(join as *const u8, Kind::Join);
    }
    let code = unsafe { *(body.add(16) as *const *const u8) };
    let kind = match kind {
        0 => ResultKind::Nothing,
        1 => ResultKind::Integer,
        2 => ResultKind::Float64,
        3 => ResultKind::Float32,
        5 => ResultKind::Vector128,
        6 => ResultKind::Vector256,
        7 => ResultKind::Integer128,
        _ => ResultKind::Memory,
    };
    let task = new_task(current(), None, body, code, kind, join, unsafe { (&raw mut (*block).task).cast() }, None);
    unsafe {
        (*join).task = task;
        (*task).limits = places;
        let spawned = crate::trace::spawned(origin());
        tools::spawned(task, code, spawned);
        if let Some(parent) = current().as_ref().filter(|parent| parent.flight != 0) {
            (*task).flight = parent.flight;
            let did = crate::diagnostics::Did::Spawned((*task).id);
            crate::diagnostics::step(parent.flight, parent.id, did, crate::diagnostics::At::Spawn(spawned.frames()));
        }
        (*task).origin = Some(spawned);
        // Before it runs: the end finds it wherever it finds what it detached,
        // which is cancelled after it (`end_detached`).
        if (*task).free.load(Ordering::Relaxed) {
            let mut detached = DETACHED.lock().unwrap_or_else(|e| e.into_inner());
            lock_unseen(&(*join).lock);
            detached.list(&mut *join);
            (*join).rc.fetch_add(1, Ordering::Relaxed);
            unlock(&(*join).lock);
        }
    }
    enqueue(task);
    may_switch();
    join
}

/// The `Join` of a task that is not started, as one that ended without having
/// run: nothing waits for it, nor has a value of it.
#[cold]
unsafe fn never_started(
    body: *mut u8,
    size: usize,
    align: usize,
    release: Option<Release>,
    visit: Option<Visit>,
    failed: i8,
    show: Option<View>,
) -> *mut JoinObject {
    unsafe {
        (*current()).detaching = false;
        crate::tondo_rt_fn_release(body.cast());
        let join = new_join(size, align, release, visit, failed, show) as *mut JoinObject;
        left_out(&mut *join);
        (*join).done = true;
        *(*join).holders.get_mut() = 1;
        if visit.is_some() {
            cycles::remember(join as *const u8, Kind::Join);
        }
        join
    }
}

/// The block of a new task, with its join and no task in it yet, held once
/// by the program and once by the task. Inlined, as every spawn makes one.
#[inline(always)]
fn new_join(
    size: usize,
    align: usize,
    release: Option<Release>,
    visit: Option<Visit>,
    failed: i8,
    show: Option<View>,
) -> *mut Spawned {
    let align = align.max(8);
    LIVE_OBJECTS.made();
    let spawned = Spawned {
        join: JoinObject {
            rc: AtomicUsize::new(1),
            lock: AtomicBool::new(false),
            done: false,
            taken: false,
            failed,
            unread: false,
            waiters: Waiters::default(),
            result: std::ptr::null_mut(),
            size,
            align,
            release,
            group: std::ptr::null_mut(),
            index: 0,
            task: std::ptr::null_mut(),
            detached: false,
            delivered: false,
            empty: false,
            visit,
            holders: AtomicU8::new(2),
            panic: None,
            show,
        },
        task: std::mem::MaybeUninit::uninit(),
        result: [0; 2],
    };
    let spare = SPARE_BLOCKS.with(Cell::get);
    let block = match unsafe { spare.as_mut() }.and_then(Vec::pop) {
        Some(block) => unsafe {
            block.write(spawned);
            block
        },
        None => Box::into_raw(Box::new(spawned)),
    };
    let join = block as *mut JoinObject;
    unsafe {
        (*join).result = match size {
            0 => std::ptr::null_mut(),
            _ if size <= 16 && align <= 8 => (&raw mut (*block).result).cast(),
            _ => std::alloc::alloc(std::alloc::Layout::from_size_align(size, align).unwrap()),
        };
    }
    block
}

/// Starts a task of the runtime's own that does `work`, what a collection
/// left where one worker runs the program: it inherits nothing of the task
/// it starts in, which has nothing to do with it, and nobody waits for it,
/// nor does the end of `main`, as nothing would where no collection came.
/// Never inlined: the collection that calls it may have switched its task,
/// for the thread-locals' check, and this takes one's address.
#[inline(never)]
pub(crate) fn start_apart(work: Box<dyn FnOnce() + Send>) {
    let code = run_apart as *const u8;
    let body = crate::tondo_rt_fn_new(code, size_of::<*mut Box<dyn FnOnce() + Send>>(), None, None) as *mut u8;
    let block = new_join(0, 8, None, None, -1, None);
    let join = block as *mut JoinObject;
    unsafe {
        body.add(crate::FN_HEADER).cast::<*mut Box<dyn FnOnce() + Send>>().write(Box::into_raw(Box::new(work)));
        let place = (&raw mut (*block).task).cast();
        let task = new_task(std::ptr::null_mut(), None, body, code, ResultKind::Nothing, join, place, None);
        (*join).task = task;
        // The only count is the task's, which lets go of it as it ends.
        (*join).detached = true;
        (*task).service = true;
        // Also in the round of the program's end where no other starts: what
        // it does is of values that the program had before.
        (*task).late.fetch_and(!ending::NEVER, Ordering::SeqCst);
        enqueue(task);
    }
}

/// The body of such a task, called as a program's is.
unsafe extern "C" fn run_apart(captures: *mut u8) {
    let work = unsafe { Box::from_raw(*captures.cast::<*mut Box<dyn FnOnce() + Send>>()) };
    crate::indirect::run(*work);
}

/// Lets go of what a detached task ended with, which nobody can take from it:
/// a panic ends the program, and a result is garbage, let go of as a
/// collection does: a panic in a join it holds is then nobody's too, and a
/// task it holds goes on as a detached one, not waited for here, where the end
/// of `main` waits for this one. What it wrote to a file is in it once this
/// task is done.
#[cold]
#[inline(never)]
unsafe fn let_go_unheard(join: *mut JoinObject) {
    unsafe {
        let j = &mut *join;
        j.tell_nobodys();
        if std::mem::replace(&mut j.taken, true) {
            return;
        }
        read(join);
        if let Some(release) = j.release {
            cycles::let_go_here(|| release.call(j.result));
        }
    }
}

/// Marks the task done and notifies whoever waits for it. The group hears
/// of it under the join's lock, so nobody sees the task done, and frees the
/// group, before that. True when the task was detached.
pub(super) unsafe fn complete(join: *mut JoinObject) -> bool {
    unsafe {
        tools::ended(join as usize);
        let j = &mut *join;
        lock_alone(&j.lock);
        // Before it is done, as the program may end once it is. Asked again
        // under the lock: a collection may leave it its join meanwhile.
        while j.unheard() {
            unlock(&j.lock);
            let_go_unheard(join);
            lock(&j.lock);
        }
        j.done = true;
        let detached = j.detached;
        // Most often one task to wake, kept in place.
        let (mut first, mut rest): (Option<Claim>, Vec<Claim>) = (None, Vec::new());
        let mut woken = |claim: Claim| match first {
            None => first = Some(claim),
            Some(_) => rest.push(claim),
        };
        for (wait, index) in j.waiters.take() {
            if graces::unwinds(&*j.task) {
                graces::leave(&*j.task, (*wait).task);
            }
            if let Some(claim) = (*wait).claim(index) {
                woken(claim);
            }
        }
        if !j.group.is_null()
            && let Some(claim) = group_completed(j.group, j.index)
        {
            woken(claim);
        }
        unlock(&j.lock);
        deliver_all(first.into_iter().chain(rest));
        detached
    }
}

/// The task of `join` ends without having run (`ending::NEVER`). Whoever waits
/// for it gets no value, also where it had none to give: the wait ends as one
/// that a cancellation ended, and does not say that the work was done.
pub(super) unsafe fn left_out(join: &mut JoinObject) {
    if !join.result.is_null() {
        unsafe { std::ptr::write_bytes(join.result, 0, join.size) };
    }
    join.taken = true;
    join.empty = true;
}

/// The joins of detached tasks that are still running.
pub(super) static DETACHED: Mutex<Detached> = Mutex::new(Detached { joins: Vec::new(), listed: 0, owed: 0 });

pub(super) struct Detached {
    joins: Vec<usize>,
    /// How many were ever put here, and how many of them as a task that the
    /// round of the end there was then cancels: what tells that one came and
    /// went (`end_detached`).
    listed: u64,
    owed: u64,
}

impl Detached {
    /// The task of `join`, which runs, is detached, and has a count of its join
    /// until it ends. Under the join's lock.
    fn list(&mut self, join: &mut JoinObject) {
        join.detached = true;
        self.joins.push(std::ptr::from_mut(join) as usize);
        self.listed += 1;
        self.owed += u64::from(unsafe { join.task.as_ref() }.is_none_or(ending::owes));
    }

    /// The task of `join` is done.
    pub(super) fn ended(&mut self, join: *mut JoinObject) {
        self.joins.retain(|&listed| listed != join as usize);
    }
}

/// `spawn detached`: the task the next spawn starts is detached from its
/// start (11.11).
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_spawn_detached() {
    if let Some(task) = unsafe { current().as_mut() } {
        task.detaching = true;
    }
}

/// `job.detach()`: the task runs on without anyone waiting for it, and
/// holds its join until it ends. One that started detached does already.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_join_detach(join: *mut JoinObject) {
    unsafe {
        let j = &mut *join;
        if j.detached {
            return;
        }
        apart();
        let mut detached = DETACHED.lock().unwrap_or_else(|e| e.into_inner());
        lock(&j.lock);
        if !j.done {
            detached.list(j);
            j.rc.fetch_add(1, Ordering::Relaxed);
            // A detached task belongs to no `recover` but its own, and to
            // no deadline.
            if !j.task.is_null() {
                (*j.task).free.store(true, Ordering::Release);
                (*j.task).inherited.store(u64::MAX, Ordering::Release);
                ending::detaches(&*j.task);
            }
        }
        unlock(&j.lock);
    }
}

/// When `main` returns, or ends by its panic: cancels the detached tasks still
/// running and waits for their cleanup (11.11), round after round (`ending`).
/// One after another, in the order they started, so that a cleanup still has
/// the tasks that its own one detached, unless the end hurries. `main`'s own
/// task does it, in its turns, so that a replay has the same rounds.
///
/// A round is over, and with no task listed the end, by what holds at one
/// instant, that of the last collection here, or of `any_held` with none:
/// 1. No dead cycle held a task: the collection would have listed it (16.7).
/// 2. No task was listed: none was before it nor is after it, and the count of
///    those ever listed says that none came and went between.
/// 3. So one not done then is a call from C, or has its own `Join`, or is a job
///    of these: nothing is left, nor to come, that this end owes a cleanup.
/// 4. And a task lets go of what it gives before it is done (`complete`).
pub(super) fn end_detached() {
    ending::WAITS_FOR_THE_REST.store(true, Ordering::SeqCst);
    let mut round = ending::begins();
    ending::frees_from_c(&tasks());
    loop {
        let before = look(round, false);
        if any_held() {
            cycles::collect_here(true);
            #[cfg(test)]
            tests::between_the_looks();
        }
        let now = look(round, true);
        if now.of_round.is_empty() {
            if !before.of_round.is_empty() || now.owed != before.owed {
                continue;
            }
            if before.none && now.none && now.listed == before.listed {
                write_files();
                return;
            }
            round = ending::goes_on(round);
            continue;
        }
        let joins = now.of_round;
        if ending::hurries() {
            for &join in &joins {
                let j = unsafe { &mut *(join as *mut JoinObject) };
                lock(&j.lock);
                if !j.done {
                    unsafe { cancel_task(j.task) };
                }
                unlock(&j.lock);
            }
        }
        for join in joins {
            unsafe {
                cancel_join(join as *mut JoinObject);
                tondo_rt_join_release(join as *mut JoinObject);
            }
        }
    }
}

/// Once `main` returned and no task is left, a file that still is open is one
/// that a dead cycle holds, or that a collection found and another thread is
/// closing: what the program wrote to it is in it before the program ends,
/// whether a collection came or not. With none, which is nearly always, it is a
/// read. A program that a panic or a signal ends leaves them as they are;
/// `process.exit` and a deadlock write them, whoever holds them
/// (`io::write_open_files`).
#[inline(never)]
fn write_files() {
    if crate::io::files_left() && ENDING.load(Ordering::SeqCst) == usize::MAX {
        cycles::collect_here(false);
        crate::io::wait_for_closes();
    }
}

/// What the list of the detached holds now.
struct Look {
    /// The joins of those that this round cancels, in the order they started: a
    /// job may be detached long after what it did.
    of_round: Vec<usize>,
    /// Whether it holds none, of any round.
    none: bool,
    listed: u64,
    owed: u64,
}

/// With `counts`, each of `of_round` has one more, for whoever cancels it.
fn look(round: u8, counts: bool) -> Look {
    let detached = DETACHED.lock().unwrap_or_else(|e| e.into_inner());
    // One listed here has its task: it is taken out before that goes.
    let of = |&join: &usize| unsafe { ending::cancels(round, &*(*(join as *mut JoinObject)).task) };
    let mut of_round: Vec<usize> = detached.joins.iter().copied().filter(of).collect();
    of_round.sort_unstable_by_key(|&join| unsafe { (*(*(join as *mut JoinObject)).task).id });
    if counts {
        for &join in &of_round {
            unsafe { (*(join as *mut JoinObject)).rc.fetch_add(1, Ordering::Relaxed) };
        }
    }
    Look { of_round, none: detached.joins.is_empty(), listed: detached.listed, owed: detached.owed }
}

/// Whether a task runs whose `Join` something holds, which may be a dead
/// cycle: with none, which is nearly always, the end of `main` collects
/// nothing.
fn any_held() -> bool {
    // While the set is locked no task in it is freed, nor its join.
    tasks().iter().any(|&task| unsafe {
        let join = (*(task as *mut Task)).join;
        // `main`, or a call from C.
        if join.is_null() {
            return false;
        }
        lock_unseen(&(*join).lock);
        let held = !(*join).done && !(*join).detached;
        unlock(&(*join).lock);
        held
    })
}

/// Waits until the task is done; false if the waiting task is cancelled
/// first, unless `fully`.
pub(super) unsafe fn finish(join: *mut JoinObject, fully: bool) -> bool {
    unsafe {
        let j = &mut *join;
        let ended = &raw const j.lock as usize;
        // What a task that ended did comes before the step that waits for it,
        // and not before what this one did until now.
        apart();
        if fully {
            tools::note(|| format!("h {}\n", named(ended)));
        } else {
            follows(ended);
        }
        lock_unseen(&j.lock);
        if j.done {
            unlock(&j.lock);
            return true;
        }
        let wait = Wait::new();
        j.waiters.push((Arc::as_ptr(&wait), 0));
        unlock(&j.lock);
        if fully {
            blocked_in(JOIN, join as usize, || wait.block_fully());
            return true;
        }
        if blocked_in(JOIN, join as usize, || wait.block_on_task()) != CANCELLED {
            return true;
        }
        lock_unseen(&j.lock);
        j.waiters.remove(Arc::as_ptr(&wait));
        unlock(&j.lock);
        false
    }
}

/// Cancels the task of a join and waits until it is done (11.15), with the
/// time of its cleanups meanwhile. It waits for it from under the lock that it
/// cancels it with, so that the task finds whoever follows it as it ends.
pub(super) unsafe fn cancel_join(join: *mut JoinObject) {
    unsafe {
        let j = &mut *join;
        lock_alone(&j.lock);
        // As `finish` does, in the step that takes the lock.
        tools::note(|| format!("h {}\n", named(&raw const j.lock as usize)));
        let wait = (!j.done).then(|| {
            cancel_task(j.task);
            graces::follow(&*j.task);
            let wait = Wait::new();
            j.waiters.push((Arc::as_ptr(&wait), 0));
            wait
        });
        unlock(&j.lock);
        if let Some(wait) = wait {
            blocked_in(JOIN, join as usize, || wait.block_fully());
        }
    }
}

/// Waits until the task of a join that its owner lets go of is done. A
/// cancelled task cancels the tasks it still owns (11.15), and so does one
/// that unwinds from a panic (language 15.9), also in a cleanup of that but
/// for the time that the cleanup gives itself, and also when it already waits
/// here: what ends the wait cancels the task, and the owner stops there, as
/// after a write whose wait was cut. A panic that waits until C has returned
/// stops neither (`Place::Release`): the owner waits on, until the task is done or
/// something else ends the wait.
pub(super) unsafe fn finish_owned(join: *mut JoinObject) {
    unsafe {
        let task = current();
        if crate::panics::unwinds() || task.as_ref().is_some_and(Task::drops) {
            return cancel_join(join);
        }
        let lets_go = |on| {
            if let Some(task) = task.as_mut() {
                task.lets_go = on;
            }
        };
        lets_go(true);
        let mut done = finish(join, false);
        // A live build's reload ends the wait too, which starts again.
        while !done && reload_ended_it() {
            done = finish(join, false);
        }
        if !done {
            crate::panics::start_noted();
        }
        lets_go(false);
        if !done {
            cancel_join(join);
        }
    }
}

/// What a finished task gives the task that waits for it, and what else a `select`
/// leaves to do for when its objects are unlocked.
#[must_use]
pub(super) enum Gave {
    /// Its result.
    Value,
    /// Zeros, and the panic it ended with, taken out of the join so that it
    /// goes on once, in the task that waits (language 15.9).
    Panic(Box<crate::panics::Record>),
    /// Zeros, and a copy of the panic, which went to the `recover` of the
    /// task it ended: the one that waits may run it, or another.
    Delivered(Box<crate::panics::Record>),
    /// Zeros: it ended with no value.
    Nothing,
    /// The value of a send that no `Receiver` is left to take, and what lets go of it:
    /// that runs its code, which may wait, or take the lock of another of the objects,
    /// as the last `Sender` of a channel that the `select` receives from does.
    Unsent(Release, *mut u8),
}

impl Gave {
    /// The panic a task's join holds, `delivered` when its `recover` has it.
    pub(super) fn of(delivered: bool, panic: Box<crate::panics::Record>) -> Gave {
        if delivered { Gave::Delivered(panic) } else { Gave::Panic(panic) }
    }

    /// The panic goes on in the task that waited, once it holds no lock;
    /// in a cleanup, it ends that cleanup (`panics::rethrow`). The wait for
    /// a task that ended with no value ends as one a cancellation ended.
    pub(super) fn go_on(self) {
        match self {
            Gave::Value => {}
            Gave::Panic(panic) => crate::panics::rethrow(panic, true),
            Gave::Delivered(copy) => crate::panics::delivered(copy),
            Gave::Nothing => given_nothing(),
            Gave::Unsent(release, value) => unsafe { release.call(value) },
        }
    }
}

/// Moves the result out of a finished task into `out`, or zeros for one
/// that ended in a panic or with no value.
pub(super) unsafe fn take(join: *mut JoinObject, out: *mut u8) -> Gave {
    unsafe {
        (*join).taken = true;
        if let Some(panic) = (*join).take_panic() {
            std::ptr::write_bytes(out, 0, (*join).size);
            return Gave::of((*join).delivered, panic);
        }
        if (*join).empty {
            std::ptr::write_bytes(out, 0, (*join).size);
            return Gave::Nothing;
        }
        if (*join).size > 0 {
            std::ptr::copy_nonoverlapping((*join).result, out, (*join).size);
        }
        read(join);
        Gave::Value
    }
}

/// `job.wait()`: waits for the task and moves its result into `out`. The
/// handle is released as usual by its owner. A cancelled waiter gets zeros,
/// and one whose deadline or alarm ended the wait starts to unwind with
/// them, as the check after a wait with a value in hand would not
/// (`panics::start_noted`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_join_wait(join: *mut JoinObject, out: *mut u8) {
    unsafe {
        if !stops() && finish(join, false) {
            if (*join).panic.is_none() || (*join).delivered {
                tools::joined(join as usize);
            }
            take(join, out).go_on();
        } else {
            std::ptr::write_bytes(out, 0, (*join).size);
            crate::panics::start_noted();
        }
    }
}

/// `job.wait(timeout: delay)`: the result into `out` and 1, or 0 after
/// cancelling the task when it does not finish within `nanos`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_join_wait_timeout(join: *mut JoinObject, out: *mut u8, nanos: i64) -> u8 {
    let mut cases = [
        Case { kind: WAIT, found: 0, handle: join as *mut u8, value: out, nanos: 0 },
        Case { kind: SLEEP, found: 0, handle: std::ptr::null_mut(), value: std::ptr::null_mut(), nanos },
    ];
    match unsafe { select_within(&mut cases) } {
        0 => 1,
        1 => {
            unsafe { cancel_join(join) };
            0
        }
        _ => 0,
    }
}

/// `job.cancel()`: cancels the task and waits until it is done.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_join_cancel(join: *mut JoinObject) {
    if !crate::panics::alone_cannot("cancels a task") {
        unsafe { cancel_join(join) }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_handle_retain(handle: *mut u8) {
    if !handle.is_null() {
        unsafe { (*(handle as *const AtomicUsize)).fetch_add(1, Ordering::Relaxed) };
    }
}

/// Releases a `Join`: the last reference waits for a task nobody waited for
/// (11.11) and frees its result.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_join_release(join: *mut JoinObject) {
    if join.is_null() {
        return;
    }
    unsafe {
        if (*join).rc.fetch_sub(1, Ordering::Release) != 1 {
            return;
        }
        std::sync::atomic::fence(Ordering::Acquire);
        free_join(join);
    }
}

/// Visits a finished task's result for the cycle collector; a task still
/// running holds its join.
pub(crate) unsafe fn visit_join(visitor: &mut Visitor, join: *mut u8) {
    let j = unsafe { &*(join as *const JoinObject) };
    if !j.done {
        visitor.hold();
    } else if !j.taken {
        unsafe { visitor.visit(j.visit, j.result) };
    }
}

/// Lets go of a garbage join's result, where it is.
pub(crate) unsafe fn clear_join(join: *mut u8) {
    let j = unsafe { &mut *(join as *mut JoinObject) };
    if !j.done || j.taken {
        return;
    }
    let (result, Some(release)) = (j.result, j.release) else { return };
    // A dump that shows the errors nobody read holds their list as it reads this
    // one, whose result is whole until then.
    unsafe { read(j) };
    j.taken = true;
    unsafe { release.call(result) };
}

/// Visits a group's joins for the cycle collector; tasks still running
/// hold their group.
pub(crate) unsafe fn visit_group(visitor: &mut Visitor, group: *mut u8) {
    let g = unsafe { &*(group as *const GroupObject) };
    if g.running > 0 {
        visitor.hold();
    }
    for entry in &g.entries {
        visitor.edge(entry.join as *const u8, Kind::Join, 0, 0);
    }
}

/// Gives a task that still runs the join that only a dead cycle held, which
/// a collection let go of the last count of and waits for nothing: the task
/// goes on to its end with its deadline and its `recover`, as nothing in the
/// program asked for less, and frees the join there. False when it is done.
unsafe fn leave_to_task(join: *mut JoinObject) -> bool {
    stalls::here(stalls::Point::Handed);
    unsafe {
        let j = &mut *join;
        let mut detached = DETACHED.lock().unwrap_or_else(|e| e.into_inner());
        lock(&j.lock);
        let running = !j.done;
        if running {
            detached.list(j);
            j.rc.store(1, Ordering::Relaxed);
        }
        unlock(&j.lock);
        running
    }
}

pub(super) unsafe fn free_join(join: *mut JoinObject) {
    unsafe {
        if cycles::collecting_here() {
            if !leave_to_task(join) {
                free_collected(join);
            }
            return;
        }
        if (*join).visit.is_some() {
            cycles::forget(join as *const u8);
        }
        finish_owned(join);
        // One its `recover` has goes on nowhere else unless a wait asks.
        if current().is_null() {
            (*join).tell_nobodys();
        } else if let Some(panic) = (*join).take_panic()
            && !(*join).delivered
        {
            crate::panics::rethrow(panic, false);
        }
        free_with_result(join);
    }
}

/// Lets go of one count of a join that is garbage, whose task has ended
/// (`visit_join`): there is none to wait for.
pub(crate) unsafe fn release_collected(join: *mut JoinObject) {
    unsafe {
        if (*join).rc.fetch_sub(1, Ordering::Release) == 1 {
            std::sync::atomic::fence(Ordering::Acquire);
            free_collected(join);
        }
    }
}

/// Frees a join that a collection let go of, whose task has ended. No task had it,
/// and the one that the collection may run in owns none of them.
unsafe fn free_collected(join: *mut JoinObject) {
    unsafe {
        if (*join).visit.is_some() {
            cycles::forget(join as *const u8);
        }
        (*join).tell_nobodys();
        free_with_result(join);
    }
}

/// Frees a join, with the result that nobody took.
unsafe fn free_with_result(join: *mut JoinObject) {
    unsafe {
        read(join);
        if !(*join).taken
            && let Some(release) = (*join).release
        {
            release.call((*join).result);
        }
        LIVE_OBJECTS.gone_at(join as usize, std::mem::size_of::<JoinObject>());
        let_go(join);
    }
}

/// Whether its task has ended and let go of it.
#[cfg(test)]
pub(crate) unsafe fn is_left(join: *mut JoinObject) -> bool {
    unsafe { (*join).rc.load(Ordering::Acquire) == 1 && (*join).done }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What happens once between a collection of the end and the look after it.
    static BETWEEN: Mutex<Option<fn()>> = Mutex::new(None);

    pub(super) fn between_the_looks() {
        let happens = BETWEEN.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(happens) = happens {
            happens();
        }
    }

    /// What a cell of `ring` holds: itself, and the join of a task.
    type Held = [*mut u8; 2];

    unsafe extern "C" fn visits(held: *mut u8, visitor: *mut Visitor) {
        let [cell, join] = unsafe { *(held as *const Held) };
        unsafe {
            (*visitor).edge(cell, Kind::Sync, 0, 0);
            (*visitor).edge(join, Kind::Join, 0, 0);
        }
    }

    unsafe extern "C" fn releases(held: *mut u8) {
        let [cell, join] = unsafe { *(held as *const Held) };
        unsafe {
            crate::sync::tondo_rt_sync_release(cell.cast());
            tondo_rt_join_release(join.cast());
        }
    }

    /// Starts a task that runs `body`, whose join only a dead cycle holds: a
    /// lock of its own value.
    fn ring(body: unsafe extern "C" fn(*mut u8)) {
        let releases = unsafe { std::mem::transmute::<unsafe extern "C" fn(*mut u8), Release>(releases) };
        let body = crate::tondo_rt_fn_new(body as *const u8, 0, None, None);
        unsafe {
            let join = tondo_rt_spawn(body.cast(), 0, 0, 8, None, None, -1, None);
            let cell: *mut u8 =
                crate::sync::tondo_rt_sync_new(size_of::<Held>(), 8, Some(releases), Some(visits)).cast();
            // Where a cell keeps its value's address.
            (*cell.add(16).cast::<*mut Held>()).write([cell, join.cast()]);
        }
    }

    static LOOKS: AtomicBool = AtomicBool::new(false);
    static LEFT: AtomicBool = AtomicBool::new(false);
    static CLEANED: AtomicBool = AtomicBool::new(false);

    /// Ends once `main` has collected, and starts the last before.
    unsafe extern "C" fn first(_: *mut u8) {
        while !LOOKS.load(Ordering::SeqCst) && !cancelled() {
            waits::tondo_rt_sleep(1_000_000);
        }
        ring(last);
        LEFT.store(true, Ordering::SeqCst);
    }

    unsafe extern "C" fn last(_: *mut u8) {
        waits::tondo_rt_sleep(3_600_000_000_000);
        CLEANED.store(cancelled(), Ordering::SeqCst);
    }

    /// The first starts the last and ends: `main` and the last are left.
    fn first_ends() {
        LOOKS.store(true, Ordering::SeqCst);
        let since = std::time::Instant::now();
        while !LEFT.load(Ordering::SeqCst) || tasks().len() > 2 {
            assert!(since.elapsed() < std::time::Duration::from_secs(60), "the first task did not end");
            std::thread::yield_now();
        }
    }

    unsafe extern "C" fn main() -> i32 {
        *BETWEEN.lock().unwrap() = Some(first_ends);
        ring(first);
        0
    }

    unsafe extern "C" fn fails(_: *mut u8) -> i64 {
        0
    }

    /// The collector takes the error of a task that nobody read off the list a
    /// dump reads before it lets go of the result.
    unsafe extern "C" fn clears() -> i32 {
        let unread = || UNREAD.lock().unwrap().len();
        let release = unsafe { std::mem::transmute::<unsafe extern "C" fn(*mut u8), Release>(let_go) };
        let body = crate::tondo_rt_fn_new(fails as *const u8, 0, None, None);
        unsafe {
            let join = tondo_rt_spawn(body.cast(), 1, 8, 8, Some(release), None, 0, None);
            // The error is on the list before the result is given.
            while unread() == 0 || !(*join).done {
                waits::tondo_rt_sleep(1_000_000);
            }
            clear_join(join.cast());
            tondo_rt_join_release(join);
        }
        0
    }

    unsafe extern "C" fn let_go(_: *mut u8) {
        assert_eq!(UNREAD.lock().unwrap().len(), 0, "a dump would read a result that is let go");
    }

    #[test]
    fn a_dead_cycle_takes_its_unread_error_off_the_list() {
        let path = "tasks::join::tests::a_dead_cycle_takes_its_unread_error_off_the_list";
        if crate::passes_alone(path, Some("it left the list")) {
            assert_eq!(run_main(clears), 0);
            eprintln!("it left the list");
        }
    }

    /// A task that a collection of the end lists, and that ends before the look
    /// after it, may leave another in a dead cycle: the list is empty at both
    /// looks, and that one is still ended with its cleanup.
    #[test]
    fn the_end_finds_what_a_task_that_came_and_went_left() {
        let path = "tasks::join::tests::the_end_finds_what_a_task_that_came_and_went_left";
        if !crate::passes_alone(path, Some("each was ended")) {
            return;
        }
        // One is `main`'s, which holds it between the looks. Read once, by the
        // first that asks for it, which is below.
        unsafe { std::env::set_var("TONDO_WORKERS", "2") };
        assert_eq!(run_main(main), 0);
        assert!(BETWEEN.lock().unwrap().is_none(), "the end collected nothing");
        assert!(CLEANED.load(Ordering::SeqCst), "`main` ended with a task left");
        eprintln!("each was ended");
    }
}
