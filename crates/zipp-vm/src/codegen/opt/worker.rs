//! The helper thread that finishes compiles.
//!
//! The VM's thread plans a function, which reads the caches and the heap. The
//! rest ([`super::make`], [`proto_mem::make`]) reads only the job, and is most
//! of the work: it runs here while the function's Tier C body, or before that
//! is made the interpreter, runs on. The VM's thread asks for
//! finished code at points where it may change its tables (`Jit::opt_poll`),
//! so to the program a body only seems to have been compiled a little later.
//!
//! One or two threads per VM, started by its jobs.

use super::{outlive_vm, Job, Made};
use crate::codegen::proto_mem::{self, MemCode, MemEnv, SharedStubAddrs, StubSource};
use crate::codegen::CompilePlans;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// A second thread starts once a job would wait for the first.
const MAX_THREADS: usize = 2;

/// A thread with nothing to do for this long ends; the next job starts one.
const IDLE_FOR: Duration = Duration::from_secs(2);

/// The threads this machine has processors for beside the VM's.
fn max_threads() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
        if cpus >= 4 {
            MAX_THREADS
        } else {
            1
        }
    })
}

/// A Tier C compile for the helper thread.
pub(crate) struct MemJob {
    env: MemEnv,
    stubs: SharedStubAddrs,
    /// `native_call_cap` of the VM's thread.
    call_cap: u32,
    plans: Box<CompilePlans<'static>>,
}

// SAFETY: as for `Job`.
unsafe impl Send for MemJob {}

impl MemJob {
    pub(crate) fn new(env: MemEnv, stubs: SharedStubAddrs, plans: Box<CompilePlans<'_>>) -> MemJob {
        MemJob {
            env,
            stubs,
            call_cap: crate::vm::native_call_cap(),
            plans: outlive_vm(plans),
        }
    }

    fn run(&self) -> Option<MemCode> {
        crate::vm::set_native_call_cap(self.call_cap);
        proto_mem::make(&self.env, &self.plans, &mut StubSource::Made(self.stubs))
    }
}

pub(crate) enum Work {
    Opt(Job),
    Mem(MemJob),
}

/// A finished job's code, `None` when the tier declined.
pub(crate) enum Code {
    Opt(Option<Made>),
    Mem(Option<MemCode>),
}

impl Work {
    fn run(&self) -> Code {
        match self {
            Work::Opt(job) => Code::Opt(job.run()),
            Work::Mem(job) => Code::Mem(job.run()),
        }
    }

    fn declined(&self) -> Code {
        match self {
            Work::Opt(_) => Code::Opt(None),
            Work::Mem(_) => Code::Mem(None),
        }
    }
}

#[derive(Default)]
struct State {
    /// The jobs not begun, by the number of the body each makes.
    queue: VecDeque<(u32, u32, Work)>,
    /// The numbers of the bodies being made, by thread (0: none).
    running: [u32; MAX_THREADS],
    /// `(function, body number, code)`.
    made: Vec<(u32, u32, Code)>,
    /// The threads there are, and how many of them wait for work.
    threads: [bool; MAX_THREADS],
    idle: usize,
    /// No thread can be started.
    alone: bool,
    stop: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    work: Condvar,
    done: Condvar,
    /// `State::made`'s length, for a look without the lock.
    ready: AtomicU32,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The VM's end of the thread.
#[derive(Default, Clone)]
pub(crate) struct Worker(Arc<Shared>);

/// Declared as the VM's first field, so dropped before anything a job points
/// at: forgets the jobs not begun and waits for the one that is.
pub(crate) struct Guard(Worker);

impl Drop for Guard {
    fn drop(&mut self) {
        let shared = &*self.0 .0;
        let mut s = shared.lock();
        s.stop = true;
        s.queue.clear();
        shared.work.notify_all();
        while s.running != [0; MAX_THREADS] {
            s = shared.done.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Worker {
    pub(crate) fn guard(&self) -> Guard {
        Guard(self.clone())
    }

    /// Start no thread, so that each job is done as it is submitted: for a
    /// test of what a compiled body does, which on a busy machine could end
    /// before the thread had run.
    #[cfg(all(test, jit_native))]
    pub(crate) fn work_alone(&self) {
        self.0.lock().alone = true;
    }

    /// Queue `job`, which makes body `body_gen` of `func_id`; without a
    /// thread to take it, do it now. A function with no body yet comes
    /// before those that have one.
    pub(crate) fn submit(&self, func_id: u32, body_gen: u32, job: Work) {
        let mut s = self.0.lock();
        // (One already woken for a job still counts as idle.)
        if s.idle <= s.queue.len() && !s.alone {
            if let Some(slot) = s.threads[..max_threads()].iter().position(|&on| !on) {
                let shared = self.0.clone();
                s.threads[slot] = std::thread::Builder::new()
                    .name("zipp-jit".into())
                    .stack_size(8 << 20)
                    .spawn(move || run(&shared, slot))
                    .is_ok();
                s.alone = !s.threads[slot];
            }
        }
        if s.threads == [false; MAX_THREADS] {
            let made = job.run();
            self.put(&mut s, func_id, body_gen, made);
            return;
        }
        let at = match job {
            Work::Opt(_) => s.queue.len(),
            Work::Mem(_) => s.queue.iter().take_while(|j| matches!(j.2, Work::Mem(_))).count(),
        };
        s.queue.insert(at, (func_id, body_gen, job));
        let wake = s.idle != 0;
        drop(s);
        if wake {
            self.0.work.notify_one();
        }
    }

    fn put(&self, s: &mut State, func_id: u32, body_gen: u32, made: Code) {
        s.made.push((func_id, body_gen, made));
        self.0.ready.store(s.made.len() as u32, Ordering::Relaxed);
    }

    /// Whether `take` has something to give.
    #[inline]
    pub(crate) fn ready(&self) -> bool {
        self.0.ready.load(Ordering::Relaxed) != 0
    }

    /// The code finished since the last call, in the order it was asked for.
    pub(crate) fn take(&self) -> Vec<(u32, u32, Code)> {
        let mut s = self.0.lock();
        self.0.ready.store(0, Ordering::Relaxed);
        std::mem::take(&mut s.made)
    }

    /// Forget the job for body `body_gen` if it has not begun.
    pub(crate) fn cancel(&self, body_gen: u32) {
        self.0.lock().queue.retain(|j| j.1 != body_gen);
    }

    /// Wait until body `body_gen` has been made; a job not begun is done here.
    pub(crate) fn wait(&self, body_gen: u32) {
        let mut s = self.0.lock();
        if let Some(i) = s.queue.iter().position(|j| j.1 == body_gen) {
            let (func_id, _, job) = s.queue.remove(i).expect("just found");
            drop(s);
            let made = job.run();
            self.put(&mut self.0.lock(), func_id, body_gen, made);
            return;
        }
        while s.running.contains(&body_gen) {
            s = self.0.done.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }
}

fn run(shared: &Shared, slot: usize) {
    let mut s = shared.lock();
    loop {
        if s.stop {
            return;
        }
        let Some((func_id, body_gen, job)) = s.queue.pop_front() else {
            s.idle += 1;
            let (state, wait) = shared.work.wait_timeout(s, IDLE_FOR).unwrap_or_else(|e| e.into_inner());
            s = state;
            s.idle -= 1;
            if wait.timed_out() && s.queue.is_empty() {
                s.threads[slot] = false;
                return;
            }
            continue;
        };
        s.running[slot] = body_gen;
        drop(s);
        // Without this a panic here would leave the VM waiting for ever. (The
        // release build aborts on any panic.)
        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.run()));
        s = shared.lock();
        s.running[slot] = 0;
        match made {
            Ok(made) => s.made.push((func_id, body_gen, made)),
            Err(_) => s.made.push((func_id, body_gen, job.declined())),
        }
        shared.ready.store(s.made.len() as u32, Ordering::Relaxed);
        shared.done.notify_all();
    }
}
