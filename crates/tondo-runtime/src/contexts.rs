//! The contexts of the tasks (language 11.16). A task holds a table with a
//! `Ref` of each context's value; a `with` gives the task a new table for
//! the rest of its block and restores the old one at its end, and a task
//! shares the table of the one that spawns it. Tables never change once
//! made, so tasks share them without locks.

use super::{RefHeader, Release, Str};
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering, fence};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// What gives a context's initial value: a function of the program. In a
/// live build, a function takes the state of a frame that moves to new
/// code, null in an ordinary call; another ignores it.
type Maker = super::compiled::Make;
/// What shows the fields of a context marked `@log` or `@label`: names
/// and texts, each followed by a zero character.
type Shown = super::compiled::Shown;

/// What writes a value as the debugger shows it.
type View = super::compiled::View;

#[derive(Clone)]
struct Entry {
    maker: Maker,
    release: Option<Release>,
    log: Option<Shown>,
    label: Option<Shown>,
    name: String,
    show: Option<View>,
    computed: Vec<Arc<Computed>>,
    /// For a context with computed fields, or in a live build, each field's
    /// number, name, offset and show, for the tools.
    fields: Vec<(usize, String, usize, Option<View>)>,
}

/// A field whose initial value is computed (language 11.16): the function
/// that computes it, in a `Ref` of a record that holds only it, its name,
/// `Context.field`, and how far it got.
struct Computed {
    field: usize,
    maker: Maker,
    name: String,
    /// Shared with that of the same field as a patch registers it again.
    state: Arc<Mutex<State>>,
}

enum State {
    Pending,
    /// A task computes it; those that read it meanwhile wait.
    Computing {
        task: u64,
        waiting: Vec<Arc<crate::tasks::Wait>>,
    },
    /// It lives as long as the program.
    Done(*mut RefHeader),
}

// The `Ref` it holds is shared, and never changes.
unsafe impl Send for State {}

impl Computed {
    /// The `Ref` that holds the value, if a task computed it.
    fn done(&self) -> Option<*mut RefHeader> {
        match *self.state.lock().unwrap_or_else(|e| e.into_inner()) {
            State::Done(made) => Some(made),
            _ => None,
        }
    }

    /// What the orders of a test know it by, the same after a patch.
    fn shared(&self) -> usize {
        Arc::as_ptr(&self.state) as usize
    }

    /// For the orders of a test, before it is read: once it is computed, two
    /// reads of it come to the same.
    #[cold]
    #[inline(never)]
    fn told(&self) {
        crate::tasks::apart();
        match self.done() {
            Some(_) => crate::tasks::reads_here(self.shared()),
            None => crate::tasks::touch(self.shared()),
        }
    }

    /// The `Ref` that holds the value, which the first read computes while
    /// the others wait; none if computing it failed, panicked or was
    /// cancelled, which the next read tries again. `Err` once the wait for
    /// another task ends: a patch may have registered the field again
    /// meanwhile, with another maker.
    fn value(&self, location: *const Str) -> Result<Option<*mut RefHeader>, Waited> {
        use crate::tasks::{CANCELLED, INITIAL, Wait, blocked_in, current_id, deliver_all};
        if crate::race::on() {
            self.told();
        }
        let me = current_id();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *state {
            State::Done(made) => Ok(Some(*made)),
            State::Computing { task, .. } if *task == me => {
                drop(state);
                let message = format!("the initial value of `{}` reads itself while it is computed", self.name);
                super::raise(8, &message, location);
                Ok(None)
            }
            State::Computing { waiting, .. } => {
                let wait = Wait::new();
                waiting.push(wait.clone());
                drop(state);
                let field = self as *const Computed as usize;
                if blocked_in(INITIAL, field, || wait.block_on_task()) != CANCELLED {
                    return Err(Waited);
                }
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if let State::Computing { waiting, .. } = &mut *state {
                    waiting.retain(|other| !Arc::ptr_eq(other, &wait));
                }
                drop(state);
                super::panics::start_noted();
                Ok(None)
            }
            State::Pending => {
                *state = State::Computing { task: me, waiting: Vec::new() };
                drop(state);
                let made = unsafe { self.maker.call(std::ptr::null()) };
                given(made, || FieldSet::of(self.field), true);
                crate::tasks::uses(self.shared());
                let after = if made.is_null() { State::Pending } else { State::Done(made) };
                let before = std::mem::replace(&mut *self.state.lock().unwrap_or_else(|e| e.into_inner()), after);
                if let State::Computing { waiting, .. } = before {
                    deliver_all(waiting.iter().filter_map(|wait| wait.claim(0)));
                }
                Ok((!made.is_null()).then_some(made))
            }
        }
    }
}

/// The name of the field whose initial value a task waits for, by the object
/// it is blocked on (`INITIAL`), and the task that computes it, where its
/// state is free to read: a dump of a crash waits for no lock.
pub(crate) fn computing(object: usize) -> (&'static str, Option<u64>) {
    // The fields of a program's contexts live as long as it does, those that
    // a patch registered again too.
    let computed = unsafe { &*(object as *const Computed) };
    let task = computed.state.try_lock().ok().and_then(|state| match &*state {
        State::Computing { task, .. } => Some(*task),
        _ => None,
    });
    (&computed.name, task)
}

/// A read of a computed field waited for the task that computed it.
struct Waited;

/// Fields of a context, by their numbers: a bit each for the first 64, and
/// the numbers of the others, which few contexts have.
#[derive(Default)]
struct FieldSet {
    near: u64,
    far: Vec<usize>,
}

impl FieldSet {
    /// As compiled code gives them: the others, in a text with a comma between
    /// two.
    fn read(near: u64, far: &[u8]) -> FieldSet {
        if far.is_empty() {
            return FieldSet { near, far: Vec::new() };
        }
        let number = |digits: &[u8]| digits.iter().fold(0, |number, digit| number * 10 + usize::from(digit - b'0'));
        FieldSet { near, far: far.split(|&byte| byte == b',').map(number).collect() }
    }

    fn of(field: usize) -> FieldSet {
        match field {
            0..64 => FieldSet { near: 1 << field, far: Vec::new() },
            _ => FieldSet { near: 0, far: vec![field] },
        }
    }

    fn has(&self, field: usize) -> bool {
        match field {
            0..64 => self.near & 1 << field != 0,
            _ => self.far.contains(&field),
        }
    }
}

/// In a live build, which fields of the record of a context hold a value of
/// theirs: a computed one that no `with` set has zeros there, and the record
/// of a computed value (`alone`) has them for every other.
struct Given {
    fields: FieldSet,
    alone: bool,
}

/// Those of each record of a live build, by its `Ref`.
static GIVEN: Mutex<std::collections::BTreeMap<usize, Given>> = Mutex::new(std::collections::BTreeMap::new());
/// The record that a reload converts, if it is one, while every task waits.
static CONVERTED: AtomicUsize = AtomicUsize::new(0);

fn given(record: *mut RefHeader, fields: impl FnOnce() -> FieldSet, alone: bool) {
    if super::live::on() && !record.is_null() {
        GIVEN.lock().unwrap_or_else(|e| e.into_inner()).insert(record as usize, Given { fields: fields(), alone });
    }
}

/// A `Ref` of a live build is gone.
pub(crate) fn forget(object: usize) {
    GIVEN.lock().unwrap_or_else(|e| e.into_inner()).remove(&object);
}

/// A reload converts what `object` holds with `convert`.
pub(crate) fn converting<R>(object: usize, convert: impl FnOnce() -> R) -> R {
    CONVERTED.store(object, Ordering::Relaxed);
    let converted = convert();
    CONVERTED.store(0, Ordering::Relaxed);
    converted
}

/// Whether the record of a context that a reload converts has only zeros for
/// `field`, which is `computed` or not. Of a record not known to be one, no.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_context_unread(field: usize, computed: bool) -> bool {
    let given = GIVEN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(record) = given.get(&CONVERTED.load(Ordering::Relaxed)) else { return false };
    (computed || record.alone) && !record.fields.has(field)
}

/// A `with` that changed fields of a context, for the tools (toolchain
/// 7.5, 7.6): where it is, which fields, the task that ran it, and the one
/// before.
pub(crate) struct Origin {
    at: String,
    fields: FieldSet,
    task: u64,
    previous: Option<Arc<Origin>>,
}

/// The contexts the program registers as it starts, and each patch of a live
/// build again, by index.
static REGISTERED: Mutex<Vec<Option<Entry>>> = Mutex::new(Vec::new());
/// What tasks read of them, made once they are all registered. A patch puts
/// another in its place, and leaves the one before to those that read it.
static REGISTRY: AtomicPtr<Registry> = AtomicPtr::new(std::ptr::null_mut());

struct Registry {
    entries: Vec<Entry>,
    /// Whether a context has fields marked `@label`, or had before a patch:
    /// a task may be in a `with` that gave it one.
    labelled: bool,
}

/// The table of the initial values, made when a task first reads one;
/// it lives as long as the program. Once a patch adds contexts, the first
/// that reads one of them puts another in its place, with theirs too.
static ROOT: AtomicPtr<Table> = AtomicPtr::new(std::ptr::null_mut());

pub(crate) struct Table {
    count: AtomicUsize,
    slots: Vec<*mut RefHeader>,
    /// The first 64 fields of each context that a `with` set, a bit each, and
    /// the others by their context and their number: those that are computed
    /// and are in neither are read where they are computed.
    set: Vec<u64>,
    far: Vec<(usize, usize)>,
    /// The fields marked `@label` its values give, for the task's labels.
    labels: Vec<(String, String)>,
    /// The last `with` that changed each context, none for an initial value.
    origins: Vec<Option<Arc<Origin>>>,
}

/// A task's table; none until a `with` changes it, which is the initial
/// values'.
pub(crate) struct Held(*mut Table);

impl Held {
    pub(crate) const NONE: Held = Held(std::ptr::null_mut());

    #[cfg(any(debug_assertions, feature = "heap-checks"))]
    pub(crate) fn is_none(&self) -> bool {
        self.0.is_null()
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        unsafe { release(self.0) };
    }
}

/// None until the program registered them all, as a tool may look before.
fn registry() -> &'static Registry {
    static NONE: Registry = Registry { entries: Vec::new(), labelled: false };
    unsafe { REGISTRY.load(Ordering::Acquire).as_ref() }.unwrap_or(&NONE)
}

/// The program registered every context it has, before any of its code reads
/// one.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_contexts_registered() {
    // A library registers them again as it starts again: the first stay. A
    // patch's are put in their place by `renew`.
    if REGISTRY.load(Ordering::Acquire).is_null() {
        REGISTRY.store(gathered(), Ordering::Release);
    }
}

fn gathered() -> *mut Registry {
    let registered = REGISTERED.lock().unwrap_or_else(|e| e.into_inner());
    let entries: Vec<Entry> =
        registered.iter().map(|entry| entry.clone().expect("every context is registered")).collect();
    let labelled = registry().labelled || entries.iter().any(|entry| entry.label.is_some());
    Box::into_raw(Box::new(Registry { entries, labelled }))
}

fn entries() -> &'static [Entry] {
    &registry().entries
}

/// Whether the program has contexts.
pub(crate) fn any() -> bool {
    !entries().is_empty()
}

/// The contexts before a patch registered its own, for one that is not
/// applied.
pub(crate) struct Before(&'static Registry);

/// A patch registers the contexts of the new code (toolchain 7.10), with the
/// program stopped: the initial values not made yet are the new code's to
/// make, and those made stay. None is made here, where the code that makes
/// one would stop at its first statement as any other.
pub(crate) fn renew(register: super::compiled::Register) -> Before {
    let before = Before(registry());
    // One that the new code has not shows nothing: its values stay for the
    // code that has it.
    for entry in REGISTERED.lock().unwrap_or_else(|e| e.into_inner()).iter_mut().flatten() {
        (entry.log, entry.label, entry.show) = (None, None, None);
    }
    unsafe { register.call() };
    REGISTRY.store(gathered(), Ordering::Release);
    before
}

/// The patch is not applied: its contexts are not the program's.
pub(crate) fn go_back(Before(registry): Before) {
    *REGISTERED.lock().unwrap_or_else(|e| e.into_inner()) = registry.entries.iter().cloned().map(Some).collect();
    REGISTRY.store(std::ptr::from_ref(registry).cast_mut(), Ordering::Release);
}

/// Each context's maker and the release of its record, as the program
/// starts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_context_register(
    index: usize,
    maker: Maker,
    release: Option<Release>,
    log: Option<Shown>,
    label: Option<Shown>,
    name: *const Str,
    show: Option<View>,
) {
    crate::tasks::stalls::here(crate::tasks::stalls::Point::Contexts);
    let name = String::from_utf8_lossy(unsafe { super::str_bytes(&name) }).into_owned();
    let mut registered = REGISTERED.lock().unwrap_or_else(|e| e.into_inner());
    if registered.len() <= index {
        registered.resize(index + 1, None);
    }
    registered[index] =
        Some(Entry { maker, release, log, label, name, show, computed: Vec::new(), fields: Vec::new() });
}

/// A field of a context with computed fields, or in a live build, as the
/// tools show it: its number, its offset in the record, how it shows, and its
/// name.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_context_shows(
    index: usize,
    field: usize,
    offset: usize,
    show: Option<View>,
    name: *const Str,
) {
    let name = String::from_utf8_lossy(unsafe { super::str_bytes(&name) }).into_owned();
    let mut registered = REGISTERED.lock().unwrap_or_else(|e| e.into_inner());
    let entry = registered[index].as_mut().expect("the context is registered first");
    entry.fields.push((field, name, offset, show));
}

/// A field of the context at `index` whose initial value is computed, and
/// the function that computes it, as the program starts. One a patch
/// registers again has the value it had, if a task computed it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_context_computed(index: usize, field: usize, maker: Maker, name: *const Str) {
    let name = String::from_utf8_lossy(unsafe { super::str_bytes(&name) }).into_owned();
    let mut registered = REGISTERED.lock().unwrap_or_else(|e| e.into_inner());
    let entry = registered[index].as_mut().expect("the context is registered first");
    let before = unsafe { REGISTRY.load(Ordering::Acquire).as_ref() };
    let before = before.and_then(|registry| registry.entries.get(index)?.computed.iter().find(|c| c.field == field));
    let state = before.map_or_else(|| Arc::new(Mutex::new(State::Pending)), |computed| computed.state.clone());
    entry.computed.push(Arc::new(Computed { field, maker, name, state }));
}

/// A context of a task, as the tools show it.
pub(crate) struct Described {
    pub name: String,
    pub fields: Vec<Field>,
}

/// A field of a context: its text, how many parts it has, and the `with`
/// that gave it its value, with whether another task ran it, none for its
/// initial value.
pub(crate) struct Field {
    pub name: String,
    pub value: String,
    pub parts: usize,
    pub set: Option<(String, bool)>,
}

/// The contexts of `task`, which runs no Tondo code meanwhile.
pub(crate) unsafe fn described(task: *mut crate::tasks::Task) -> Vec<Described> {
    let Some(task) = (unsafe { task.as_ref() }) else { return Vec::new() };
    // Before the program registered them, a table made here would lack them,
    // and be the one its tasks read from then on.
    if entries().is_empty() {
        return Vec::new();
    }
    // Even looking up the table can run the program's code: the first
    // look makes the initial records. Its probes must not park the very
    // thread that answers the debugger and lets the tasks go on.
    let _showing = crate::debugger::Showing::enter();
    let table = table(Some(&task.context));
    let mut out = Vec::new();
    for (index, entry) in entries().iter().enumerate() {
        let Some(show) = entry.show else { continue };
        let slot = unsafe { slot(table, index) };
        if !entry.fields.is_empty() {
            let origin = unsafe { &*table }.origins.get(index).cloned().flatten();
            let set = |field: usize| unsafe { sets(table, index, field) };
            out.push(Described {
                name: entry.name.clone(),
                fields: unsafe { fields(entry, slot, &set, origin, task.id) },
            });
            continue;
        }
        let whole = unsafe { crate::debugger::viewed(show, super::ref_payload(slot as *mut u8)) };
        let parsed = super::shown::parse(&whole);
        let origin = unsafe { &*table }.origins.get(index).cloned().flatten();
        let fields = parsed
            .parts
            .iter()
            .enumerate()
            .map(|(at, (name, part))| {
                let mut node = origin.as_deref();
                while let Some(found) = node.filter(|o| !o.fields.has(at)) {
                    node = found.previous.as_deref();
                }
                let set = node.map(|o| (o.at.clone(), o.task != task.id));
                let name = name.trim_start_matches('.').to_string();
                let parts = super::shown::parse(part.text).parts.len();
                Field { name, value: part.text.to_string(), parts, set }
            })
            .collect();
        out.push(Described { name: entry.name.clone(), fields });
    }
    out
}

/// The fields of a context with computed fields, one by one: each from the
/// task's record, or, for a computed one no `with` set, from where it was
/// computed, if it was.
unsafe fn fields(
    entry: &Entry,
    slot: *mut RefHeader,
    set: &dyn Fn(usize) -> bool,
    origin: Option<Arc<Origin>>,
    task: u64,
) -> Vec<Field> {
    let mut out = Vec::new();
    for (at, name, offset, show) in &entry.fields {
        let holder = match entry.computed.iter().find(|c| c.field == *at) {
            Some(computed) if !set(*at) => computed.done(),
            _ => Some(slot),
        };
        let value = match (holder, show) {
            (None, _) => "(computed when first read)".to_string(),
            (Some(_), None) => "()".to_string(),
            (Some(holder), Some(show)) => unsafe {
                crate::debugger::viewed(*show, (super::ref_payload(holder as *mut u8) as *const u8).add(*offset))
            },
        };
        let mut node = origin.as_deref();
        while let Some(found) = node.filter(|o| !o.fields.has(*at)) {
            node = found.previous.as_deref();
        }
        let set = node.map(|o| (o.at.clone(), o.task != task));
        let parts = super::shown::parse(&value).parts.len();
        out.push(Field { name: name.clone(), value, parts, set });
    }
    out
}

/// The names and texts of the fields of the running task's contexts marked
/// `@log`, or `@label`, that do not have their initial values: none when a
/// `Display` of theirs panicked, from which the task then unwinds.
pub(crate) fn shown(label: bool) -> Vec<(String, String)> {
    thread_local! {
        static SHOWING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    // A task says it shows them, not the thread: a `Display` that waits may
    // resume it on another thread.
    let showing = |now: bool| match unsafe { super::tasks::current().as_mut() } {
        Some(task) => task.shows(super::tasks::ITS_CONTEXTS, now),
        None => SHOWING.with(|showing| showing.replace(now)),
    };
    if showing(true) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for entry in entries() {
        let Some(show) = (if label { entry.label } else { entry.log }) else { continue };
        let text = unsafe { show.call(std::ptr::null()) };
        if text.is_null() {
            out.clear();
            break;
        }
        let mut parts = unsafe { super::str_bytes(&text) }.split(|&b| b == 0);
        while let (Some(name), Some(value)) = (parts.next(), parts.next()) {
            out.push((String::from_utf8_lossy(name).into_owned(), String::from_utf8_lossy(value).into_owned()));
        }
        unsafe { super::tondo_rt_str_release(text) };
    }
    showing(false);
    out
}

/// `std.log`'s fields of the contexts: those marked `@log`, each name and
/// text followed by a zero character.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_context_logged(region: *mut crate::regions::Region) -> *mut Str {
    let mut text = Vec::new();
    for (name, value) in shown(false) {
        text.extend_from_slice(name.as_bytes());
        text.push(0);
        text.extend_from_slice(value.as_bytes());
        text.push(0);
    }
    crate::strings::str_in(region, &text)
}

/// The labels the running task's contexts give (`std.profile`).
pub(crate) fn labels() -> Vec<(String, String)> {
    let Some(held) = current() else { return Vec::new() };
    match held.0.is_null() {
        true => Vec::new(),
        false => unsafe { (*held.0).labels.clone() },
    }
}

fn root() -> *mut Table {
    let root = ROOT.load(Ordering::Acquire);
    if !root.is_null() {
        return root;
    }
    with_all(std::ptr::null_mut())
}

/// The table of the initial values, with that of the context at `index`,
/// which a patch may have added once the table was made.
fn root_with(index: usize) -> *mut Table {
    let mut table = root();
    while index >= unsafe { (*table).slots.len() } {
        table = with_all(table);
    }
    table
}

/// Puts in the place of the initial values' table `from`, or of none, one
/// with the same values and those of the contexts it has not.
#[cold]
fn with_all(from: *mut Table) -> *mut Table {
    let had = unsafe { from.as_ref() }.map_or(&[][..], |table| &table.slots);
    loop {
        let registry = registry();
        let added = registry.entries[had.len()..].iter().map(|entry| {
            let made = unsafe { entry.maker.call(std::ptr::null()) };
            given(made, FieldSet::default, false);
            made
        });
        let slots: Vec<*mut RefHeader> = had.iter().copied().chain(added).collect();
        // A reload meanwhile, as the code that makes a value stops for one:
        // the new code makes them all, and what the old one made stays, as
        // which of its layouts each has is not known.
        if !std::ptr::eq(registry, self::registry()) {
            continue;
        }
        let made = initial(slots);
        return match ROOT.compare_exchange(from, made, Ordering::AcqRel, Ordering::Acquire) {
            // The table before stays too: other tasks may be reading it.
            Ok(_) => made,
            Err(other) => {
                let lost = unsafe { Box::from_raw(made) };
                for (slot, entry) in lost.slots.iter().zip(&registry.entries).skip(had.len()) {
                    unsafe { super::tondo_rt_ref_release(*slot, entry.release) };
                }
                other
            }
        };
    }
}

/// A table of initial values, which no `with` changed.
fn initial(slots: Vec<*mut RefHeader>) -> *mut Table {
    let (set, origins) = (vec![0; slots.len()], vec![None; slots.len()]);
    Box::into_raw(Box::new(Table {
        count: AtomicUsize::new(1),
        slots,
        set,
        far: Vec::new(),
        labels: Vec::new(),
        origins,
    }))
}

/// The `Ref` of a context's value in a table: the initial one for a context
/// that a patch added once the table was made.
unsafe fn slot(table: *mut Table, index: usize) -> *mut RefHeader {
    match unsafe { &*table }.slots.get(index) {
        Some(&slot) => slot,
        None => unsafe { (&(*root_with(index)).slots)[index] },
    }
}

/// Whether a `with` set a field of a context in a table.
unsafe fn sets(table: *mut Table, index: usize, field: usize) -> bool {
    let table = unsafe { &*table };
    match field {
        0..64 => table.set.get(index).is_some_and(|set| set & 1 << field != 0),
        _ => table.far.contains(&(index, field)),
    }
}

fn current<'a>() -> Option<&'a mut Held> {
    unsafe { crate::tasks::current().as_mut() }.map(|task| &mut task.context)
}

/// The table a task reads: its own, or the initial values'.
fn table(held: Option<&Held>) -> *mut Table {
    match held {
        Some(held) if !held.0.is_null() => held.0,
        _ => root(),
    }
}

/// What a task it spawns starts with: a share of the running task's table.
pub(crate) fn inherited() -> Held {
    let Some(held) = current() else { return Held::NONE };
    if !held.0.is_null() {
        unsafe { (*held.0).count.fetch_add(1, Ordering::Relaxed) };
    }
    Held(held.0)
}

/// The `Ref` of a context's value where the task runs, which its table
/// holds while it runs.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_context_get(index: usize) -> *mut RefHeader {
    unsafe { slot(table(current().map(|held| &*held)), index) }
}

/// The `Ref` that holds `field` of a context where the task runs, a field
/// whose initial value is computed: the task's, if a `with` set it, or the
/// one its first read computes, at `location`. If computing it failed, the
/// task's, whose zeros the code does not use: it unwinds.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_context_field(index: usize, field: usize, location: *const Str) -> *mut RefHeader {
    let table = table(current().map(|held| &*held));
    let slot = unsafe { slot(table, index) };
    if unsafe { sets(table, index, field) } {
        return slot;
    }
    loop {
        let Some(computed) = entries()[index].computed.iter().find(|c| c.field == field) else { return slot };
        if let Ok(made) = computed.value(location) {
            return made.unwrap_or(slot);
        }
    }
}

/// A `with` at `at`, which changes the fields `near` and `far` (`FieldSet`):
/// the task's table becomes a new one with `value` for the context; the old
/// one, which the block restores, is given back.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_context_set(
    index: usize,
    value: *mut RefHeader,
    near: u64,
    far: *const Str,
    at: *const Str,
) -> *mut Table {
    let Some(held) = current() else { return std::ptr::null_mut() };
    let base = table(Some(held));
    let mut slots = unsafe { (*base).slots.clone() };
    let (mut set, mut far_set, mut origins) =
        unsafe { ((*base).set.clone(), (*base).far.clone(), (*base).origins.clone()) };
    // The contexts a patch added once the table was made.
    if index >= slots.len() {
        slots.extend_from_slice(unsafe { &(&(*root_with(index)).slots)[slots.len()..] });
        set.resize(slots.len(), 0);
        origins.resize(slots.len(), None);
    }
    slots[index] = value;
    for &slot in &slots {
        unsafe { (*slot).rc.fetch_add(1, Ordering::Relaxed) };
    }
    let fields = FieldSet::read(near, unsafe { super::str_bytes(&far) });
    set[index] |= fields.near;
    for &field in &fields.far {
        if !far_set.contains(&(index, field)) {
            far_set.push((index, field));
        }
    }
    let of_it = far_set.iter().filter(|(context, _)| *context == index).map(|&(_, field)| field);
    given(value, || FieldSet { near: set[index], far: of_it.collect() }, false);
    let at = unsafe { super::strings::str_text(&at) }.to_string();
    let previous = origins[index].take();
    origins[index] = Some(Arc::new(Origin { at, fields, task: super::tasks::current_id(), previous }));
    let table = Table { count: AtomicUsize::new(1), slots, set, far: far_set, labels: Vec::new(), origins };
    let made = Box::into_raw(Box::new(table));
    let saved = std::mem::replace(&mut held.0, made);
    // Its labels, which the new values give.
    if registry().labelled {
        let labels = shown(true);
        // The `with` does not begin: the contexts are again what they were, and
        // the panic goes on from there.
        if super::panics::unwinds() {
            held.0 = saved;
            unsafe { release(made) };
            return std::ptr::null_mut();
        }
        unsafe { (*made).labels = labels };
        super::labels::refresh();
    }
    saved
}

/// The end of a `with`'s block: the table before it comes back.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_context_restore(saved: *mut Table) {
    let Some(held) = current() else { return };
    let ended = std::mem::replace(&mut held.0, saved);
    unsafe { release(ended) };
    if registry().labelled {
        super::labels::refresh();
    }
}

/// The contexts of a task as they were where `Contexts.current()` read
/// them (11.16): a share of its table, which never changes.
struct Captured(Held);

// A table never changes once made, and its count is atomic.
unsafe impl Send for Captured {}
unsafe impl Sync for Captured {}

/// The running task's contexts, for `with` to give them back elsewhere,
/// in this task or another.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_contexts_capture() -> *mut super::native::NativeObject {
    super::native::new(Captured(inherited()))
}

/// `with captured`: the running task has the captured contexts until the
/// block ends, which gives `tondo_rt_context_restore` the table returned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_contexts_activate(object: *mut super::native::NativeObject) -> *mut Table {
    let Some(held) = current() else { return std::ptr::null_mut() };
    let table = super::native::get::<Captured>(object).map_or(std::ptr::null_mut(), |captured| captured.0.0);
    if !table.is_null() {
        unsafe { (*table).count.fetch_add(1, Ordering::Relaxed) };
    }
    let saved = std::mem::replace(&mut held.0, table);
    if registry().labelled {
        super::labels::refresh();
    }
    saved
}

/// The instant deadlines count from, which a task's inherited one is kept
/// as nanoseconds since, `u64::MAX` for none.
pub(crate) fn base() -> Instant {
    static BASE: OnceLock<Instant> = OnceLock::new();
    *BASE.get_or_init(Instant::now)
}

/// The deadline of `task`, the running one: the nearest of its `within`s', but in
/// the time that a cleanup gives itself of those from there on, or the one of the
/// block that spawned it (11.17).
#[inline]
fn deadline(task: &crate::tasks::Task) -> Option<Instant> {
    if !task.withins.is_empty()
        && let Some(level) = task.nearest(task.blocks.own_time().unwrap_or(0))
    {
        return Some(task.withins[level].at);
    }
    match task.inherited.load(Ordering::Acquire) {
        u64::MAX => None,
        nanos => Some(base() + Duration::from_nanos(nanos)),
    }
}

/// The running task's deadline for a task it spawns, which reads it.
pub(crate) fn deadline_nanos() -> u64 {
    let at = unsafe { crate::tasks::current().as_ref() }.and_then(deadline);
    at.map_or(u64::MAX, |at| at.saturating_duration_since(base()).as_nanos() as u64)
}

/// `within limit { ... }` starts, and has its own deadline, `limit` from now.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_within_enter(limit: i64) {
    let Some(task) = (unsafe { crate::tasks::current().as_mut() }) else { return };
    crate::tasks::deadline_entered();
    crate::tasks::asks_time();
    let at = crate::tasks::deadline_now(task.clock) + Duration::from_nanos(limit.max(0) as u64);
    crate::tasks::within_starts(task, at);
}

/// The block of a `within` ends: a deadline of its that passed with no
/// check after it is gone with it, also one that a wait took in a `defer`
/// of a cancelled task, whose way out asks nothing after it: a cancellation
/// goes on as one, and no `within` or `recover` further out may take it.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_within_leave() {
    let Some(task) = (unsafe { crate::tasks::current().as_mut() }) else { return };
    let level = task.withins.len().saturating_sub(1);
    if !task.withins.is_empty() {
        task.forgets_deadline();
        crate::tasks::within_ends(task);
    }
    crate::panics::deadline_gone(task, level);
}

/// How long until the running task's deadline, in nanoseconds: zero once it
/// passed, -1 without one.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_deadline_remaining() -> i64 {
    let Some(task) = (unsafe { crate::tasks::current().as_ref() }) else { return -1 };
    match deadline(task) {
        Some(at) => {
            crate::tasks::asks_time();
            at.saturating_duration_since(crate::tasks::deadline_now(task.clock)).as_nanos().min(i64::MAX as u128) as i64
        }
        None => -1,
    }
}

/// The program ends: the initial values go, for the check of leaks.
pub(crate) fn end() {
    let root = ROOT.swap(std::ptr::null_mut(), Ordering::AcqRel);
    if !root.is_null() {
        unsafe { free(root) };
    }
    let Some(registry) = (unsafe { REGISTRY.load(Ordering::Acquire).as_ref() }) else { return };
    for entry in &registry.entries {
        for computed in &entry.computed {
            let mut state = computed.state.lock().unwrap_or_else(|e| e.into_inner());
            if let State::Done(made) = std::mem::replace(&mut *state, State::Pending) {
                unsafe { super::tondo_rt_ref_release(made, entry.release) };
            }
        }
    }
}

unsafe fn release(table: *mut Table) {
    if table.is_null() || table == ROOT.load(Ordering::Relaxed) {
        return;
    }
    if unsafe { (*table).count.fetch_sub(1, Ordering::Release) } != 1 {
        return;
    }
    fence(Ordering::Acquire);
    unsafe { free(table) };
}

unsafe fn free(table: *mut Table) {
    let table = unsafe { Box::from_raw(table) };
    for (slot, entry) in table.slots.iter().zip(entries()) {
        unsafe { super::tondo_rt_ref_release(*slot, entry.release) };
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The table of the initial values, of a program with no context.
    pub(crate) fn make_the_initial_values() {
        let table = Table {
            count: AtomicUsize::new(1),
            slots: Vec::new(),
            set: Vec::new(),
            far: Vec::new(),
            labels: Vec::new(),
            origins: Vec::new(),
        };
        ROOT.store(Box::into_raw(Box::new(table)), Ordering::Release);
    }

    pub(crate) fn has_initial_values() -> bool {
        !ROOT.load(Ordering::Acquire).is_null()
    }
}
