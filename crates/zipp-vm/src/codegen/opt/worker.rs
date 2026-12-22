//! The helper thread that finishes Tier O compiles.
//!
//! The VM's thread plans a function, which reads the caches and the heap. The
//! rest ([`super::make`]) reads only the job, and is most of the work: it runs
//! here while the function's Tier C body runs on. The VM's thread asks for
//! finished code at points where it may change its tables (`Jit::opt_poll`),
//! so to the program a body only seems to have been compiled a little later.
//!
//! One thread per VM, started by its first job.

use super::{Job, Made};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

#[derive(Default)]
struct State {
    /// The jobs not begun, by the number of the body each makes.
    queue: VecDeque<(u32, u32, Job)>,
    /// The number of the body being made (0: none).
    running: u32,
    /// `(function, body number, code)`; no code when the emitter declined.
    made: Vec<(u32, u32, Option<Made>)>,
    started: bool,
    idle: bool,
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
        while s.running != 0 {
            s = shared.done.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Worker {
    pub(crate) fn guard(&self) -> Guard {
        Guard(self.clone())
    }

    /// Queue `job`, which makes body `body_gen` of `func_id`; without a
    /// thread to take it, do it now.
    pub(crate) fn submit(&self, func_id: u32, body_gen: u32, job: Job) {
        let mut s = self.0.lock();
        if !s.started {
            let shared = self.0.clone();
            s.started = std::thread::Builder::new()
                .name("zipp-jit".into())
                .stack_size(8 << 20)
                .spawn(move || run(&shared))
                .is_ok();
        }
        if !s.started {
            let made = job.run();
            self.put(&mut s, func_id, body_gen, made);
            return;
        }
        s.queue.push_back((func_id, body_gen, job));
        let wake = std::mem::take(&mut s.idle);
        drop(s);
        if wake {
            self.0.work.notify_one();
        }
    }

    fn put(&self, s: &mut State, func_id: u32, body_gen: u32, made: Option<Made>) {
        s.made.push((func_id, body_gen, made));
        self.0.ready.store(s.made.len() as u32, Ordering::Relaxed);
    }

    /// Whether `take` has something to give.
    #[inline]
    pub(crate) fn ready(&self) -> bool {
        self.0.ready.load(Ordering::Relaxed) != 0
    }

    /// The code finished since the last call, in the order it was asked for.
    pub(crate) fn take(&self) -> Vec<(u32, u32, Option<Made>)> {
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
        while s.running == body_gen {
            s = self.0.done.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }
}

fn run(shared: &Shared) {
    let mut s = shared.lock();
    loop {
        if s.stop {
            return;
        }
        let Some((func_id, body_gen, job)) = s.queue.pop_front() else {
            s.idle = true;
            s = shared.work.wait(s).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        s.running = body_gen;
        drop(s);
        // Without this a panic here would leave the VM waiting for ever. (The
        // release build aborts on any panic.)
        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.run()));
        s = shared.lock();
        s.running = 0;
        match made {
            Ok(made) => s.made.push((func_id, body_gen, made)),
            Err(_) => s.made.push((func_id, body_gen, None)),
        }
        shared.ready.store(s.made.len() as u32, Ordering::Relaxed);
        shared.done.notify_all();
    }
}
