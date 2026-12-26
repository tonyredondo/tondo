//! The processor's counts of what the program runs outside the kernel, on
//! every thread it has and starts, which `tondo test --bench` reads over the
//! samples of a benchmark (testing 10.4): instructions and cycles, and the
//! branches it mispredicts and the reads that miss the first caches of data and of
//! instructions, which explain a time that moves while the instructions do
//! not, as where the code lies moves it. Linux's `perf_event_open`, where
//! the system lets a program count itself; none elsewhere.

/// What the counters count, in the order `Counted` holds them.
pub(crate) const EVENTS: usize = 5;

/// What was counted of each event, scaled to the time it counted; `None`
/// for an event the processor does not count.
pub(crate) type Counted = [Option<f64>; EVENTS];

/// The counters of each thread, by event.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) struct Counters {
    files: [Vec<i32>; EVENTS],
    /// The threads the program had as they opened.
    threads: Vec<i32>,
    /// Whether they count the threads that those start, too.
    inherit: bool,
}

/// How many times at most the counters open, and a benchmark counts, when a
/// thread that may be left out started meanwhile.
pub(crate) const AGAIN: usize = 5;

#[cfg(target_os = "linux")]
mod linux {
    /// `perf_event_attr` as its first version lays it out, which every
    /// kernel takes.
    #[repr(C)]
    #[derive(Default)]
    struct Attr {
        kind: u32,
        size: u32,
        config: u64,
        sample_period: u64,
        sample_type: u64,
        read_format: u64,
        flags: u64,
        wakeup_events: u32,
        bp_type: u32,
        config1: u64,
    }

    const HARDWARE: u32 = 0;
    const CACHE: u32 = 3;
    /// Instructions, cycles, mispredicted branches, and reads that miss the
    /// first cache of data and of instructions, by their kind and number.
    pub(super) const EVENTS: [(u32, u64); super::EVENTS] =
        [(HARDWARE, 1), (HARDWARE, 0), (HARDWARE, 5), (CACHE, 1 << 16), (CACHE, 1 | 1 << 16)];
    /// The time the counter was on, and the time it counted, which a
    /// processor with more counters asked than it has shares.
    const TIMES: u64 = 1 | 2;
    /// The threads that the thread starts count with it, once they end too,
    /// and the processes it starts do not: Linux 5.13.
    const INHERIT: u64 = 1 << 1 | 1 << 35;
    const EXCLUDE_KERNEL: u64 = 1 << 5;
    const EXCLUDE_HYPERVISOR: u64 = 1 << 6;
    const CLOSE_ON_EXEC: u64 = 8;

    /// A counter of `event` on the thread `tid`, and with `inherit` on those
    /// it starts, counting from now, or the system's error.
    pub(super) fn open(tid: i32, (kind, config): (u32, u64), inherit: bool) -> Result<i32, i32> {
        let attr = Attr {
            kind,
            size: size_of::<Attr>() as u32,
            config,
            read_format: TIMES,
            flags: EXCLUDE_KERNEL | EXCLUDE_HYPERVISOR | if inherit { INHERIT } else { 0 },
            ..Attr::default()
        };
        let file =
            unsafe { libc::syscall(libc::SYS_perf_event_open, &attr as *const Attr, tid, -1i32, -1i32, CLOSE_ON_EXEC) };
        match file >= 0 {
            true => Ok(file as i32),
            false => Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0)),
        }
    }

    /// A counter of the instructions the thread `tid` runs that raises
    /// `SIGPROF` on that thread every `period` of them, which samples it as
    /// the processor's time does; or the system's error.
    pub(super) fn sampling(tid: i32, period: u64) -> Result<i32, i32> {
        const F_SETSIG: i32 = 10;
        const F_SETOWN_EX: i32 = 15;
        const F_OWNER_TID: i32 = 0;
        #[repr(C)]
        struct Owner {
            kind: i32,
            pid: i32,
        }
        let attr = Attr {
            kind: HARDWARE,
            size: size_of::<Attr>() as u32,
            config: EVENTS[0].1,
            sample_period: period,
            flags: EXCLUDE_KERNEL | EXCLUDE_HYPERVISOR,
            wakeup_events: 1,
            ..Attr::default()
        };
        let file =
            unsafe { libc::syscall(libc::SYS_perf_event_open, &attr as *const Attr, tid, -1i32, -1i32, CLOSE_ON_EXEC) };
        if file < 0 {
            return Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0));
        }
        let file = file as i32;
        let owner = Owner { kind: F_OWNER_TID, pid: tid };
        let set = unsafe {
            libc::fcntl(file, libc::F_SETFL, libc::O_ASYNC | libc::O_NONBLOCK) == 0
                && libc::fcntl(file, F_SETSIG, libc::SIGPROF) == 0
                && libc::fcntl(file, F_SETOWN_EX, &owner as *const Owner) == 0
        };
        if !set {
            let error = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            unsafe { libc::close(file) };
            return Err(error);
        }
        Ok(file)
    }

    /// What a counter counted, scaled to the time it was on.
    pub(super) fn read(file: i32) -> Option<f64> {
        let mut values = [0u64; 3];
        let read = unsafe { libc::read(file, values.as_mut_ptr().cast(), size_of_val(&values)) };
        if read != size_of_val(&values) as isize {
            return None;
        }
        let [count, enabled, running] = values;
        Some(match running {
            0 => 0.0,
            _ => count as f64 * enabled as f64 / running as f64,
        })
    }
}

/// The program's threads.
#[cfg(target_os = "linux")]
fn threads() -> Option<Vec<i32>> {
    let tasks = std::fs::read_dir("/proc/self/task").ok()?;
    Some(tasks.flatten().filter_map(|task| task.file_name().to_str()?.parse().ok()).collect())
}

impl Counters {
    /// Counters of every thread the program has and of those that these
    /// start, counting from now; none when the system does not let it
    /// count its instructions. An event the processor does not count is
    /// left out. A kernel that does not give a thread's counters to those
    /// it starts counts without them, which `missed` tells.
    #[cfg(target_os = "linux")]
    pub(crate) fn start() -> Option<Counters> {
        Self::opened(true).or_else(|| Self::opened(false))
    }

    /// `start`, with or without the threads started from now on. When a
    /// thread started as they opened, which may be counted or not, it opens
    /// them again, once those are closed: both at once are more than a
    /// processor has, which then shares its time among them.
    #[cfg(target_os = "linux")]
    pub(crate) fn opened(inherit: bool) -> Option<Counters> {
        for _ in 1..AGAIN {
            let counters = Self::open(inherit)?;
            if !counters.others() {
                return Some(counters);
            }
        }
        Self::open(inherit)
    }

    #[cfg(target_os = "linux")]
    fn open(inherit: bool) -> Option<Counters> {
        let mut counters = Counters { files: Default::default(), threads: threads()?, inherit };
        let mut counts = [true; EVENTS];
        for &tid in &counters.threads {
            for (at, &event) in linux::EVENTS.iter().enumerate() {
                if !counts[at] {
                    continue;
                }
                match linux::open(tid, event, inherit) {
                    Ok(file) => counters.files[at].push(file),
                    // A thread that ended meanwhile, or ends, counts nothing.
                    Err(libc::ESRCH) => {}
                    Err(_) if !std::path::Path::new(&format!("/proc/self/task/{tid}")).exists() => {}
                    Err(_) if at == 0 => {
                        counters.files.iter_mut().flat_map(|files| files.drain(..)).for_each(|file| unsafe {
                            libc::close(file);
                        });
                        return None;
                    }
                    Err(_) => counts[at] = false,
                }
            }
        }
        for (files, counts) in counters.files.iter_mut().zip(counts) {
            if !counts {
                files.drain(..).for_each(|file| unsafe {
                    libc::close(file);
                });
            }
        }
        Some(counters)
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn start() -> Option<Counters> {
        None
    }

    /// Whether the program has a thread that it did not have as they opened.
    #[cfg(target_os = "linux")]
    fn others(&self) -> bool {
        threads().is_some_and(|now| now.iter().any(|tid| !self.threads.contains(tid)))
    }

    /// Whether the program has a thread that started since and they do not
    /// count.
    #[cfg(target_os = "linux")]
    pub(crate) fn missed(&self) -> bool {
        !self.inherit && self.others()
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn missed(&self) -> bool {
        false
    }

    /// What each event counted since the start, on every thread.
    #[cfg(target_os = "linux")]
    pub(crate) fn read(&self) -> Counted {
        self.files.each_ref().map(|files| match files.is_empty() {
            true => None,
            false => files.iter().map(|&file| linux::read(file)).sum(),
        })
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn read(&self) -> Counted {
        [None; EVENTS]
    }
}

/// The counters that sample the program's threads by instructions, by
/// thread, while a profile of instructions runs.
static SAMPLERS: std::sync::Mutex<Vec<(i32, i32)>> = std::sync::Mutex::new(Vec::new());

/// Samples by the instructions they run, every `period`, the threads the
/// program has that are not sampled yet: at the start and again as a
/// profile goes, for the threads it started meanwhile. Whether any is.
#[cfg(target_os = "linux")]
pub(crate) fn sample_instructions(period: u64) -> bool {
    let mut samplers = SAMPLERS.lock().unwrap_or_else(|e| e.into_inner());
    for tid in threads().unwrap_or_default() {
        if samplers.iter().any(|&(sampled, _)| sampled == tid) {
            continue;
        }
        if let Ok(file) = linux::sampling(tid, period) {
            samplers.push((tid, file));
        }
    }
    !samplers.is_empty()
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn sample_instructions(_period: u64) -> bool {
    false
}

/// Stops sampling by instructions.
pub(crate) fn stop_sampling_instructions() {
    for (_, file) in SAMPLERS.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
        #[cfg(target_os = "linux")]
        unsafe {
            libc::close(file)
        };
        #[cfg(not(target_os = "linux"))]
        let _ = file;
    }
}

impl Drop for Counters {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        for &file in self.files.iter().flatten() {
            unsafe { libc::close(file) };
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// Where the system lets a program count itself, work counts: where a
    /// counter of this thread opens, as a container's filter of system
    /// calls may refuse whatever `perf_event_paranoid` says.
    #[test]
    fn counts_the_instructions_of_work() {
        let allowed = linux::open(0, linux::EVENTS[0], false).map(|file| unsafe { libc::close(file) }).is_ok();
        let Some(counters) = Counters::start() else {
            assert!(!allowed, "the system lets the program count itself");
            return;
        };
        let work = || {
            for i in 0..1_000_000u64 {
                std::hint::black_box(i * i);
            }
        };
        work();
        let [instructions, cycles, ..] = counters.read();
        drop(counters);
        assert!(instructions.unwrap() > 1_000_000.0 && cycles.unwrap() > 0.0, "{instructions:?} {cycles:?}");
        // Those are of every thread, and so of the tests that run meanwhile, which
        // only add to them: what bounds a count from above counts this one alone.
        let branches = counted(linux::EVENTS[2], false, work);
        assert!(branches.is_none_or(|branches| branches < 1_000_000.0), "{branches:?}");
    }

    /// What this thread's counter of `event` counts of `work`, or nothing where
    /// the system does not open it.
    fn counted(event: (u32, u64), inherit: bool, work: impl FnOnce()) -> Option<f64> {
        let file = linux::open(0, event, inherit).ok()?;
        work();
        let count = linux::read(file);
        unsafe { libc::close(file) };
        count
    }

    /// A counter that passes to the threads its thread starts counts one
    /// that ended before it is read, and no process.
    #[test]
    fn counts_the_threads_a_thread_starts_and_no_process() {
        let thread = || {
            let work = || (0..1_000_000u64).fold(0, |sum: u64, i| std::hint::black_box(sum.wrapping_add(i)));
            std::thread::spawn(work).join().unwrap();
        };
        let process = || {
            let count = "i=0; while [ $i -lt 100000 ]; do i=$((i+1)); done";
            assert!(std::process::Command::new("sh").args(["-c", count]).status().unwrap().success());
        };
        let counted = |inherit, work: &dyn Fn()| counted(linux::EVENTS[0], inherit, work);
        // Before Linux 5.13 there is no such counter.
        let Some(with) = counted(true, &thread) else { return };
        assert!(with > 1_000_000.0, "{with}");
        let without = counted(false, &thread).unwrap();
        assert!(without < 1_000_000.0, "{without}");
        let started = counted(true, &process).unwrap();
        assert!(started < 1_000_000.0, "{started}");
    }
}
