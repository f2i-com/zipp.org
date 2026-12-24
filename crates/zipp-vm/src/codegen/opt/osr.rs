//! Bodies for one loop.
//!
//! A loop that runs long in one call never enters the optimized body of its
//! function: that is entered at the top. A memory region running such a loop
//! counts its back-edges (`Vm::osr_poll`), and once there have been enough of
//! them Tier O makes a body for the loop alone (`build::OsrEntry`). It is
//! entered at the loop's head over the frame's window, as the region is, and
//! leaves for the interpreter where the loop does.
//!
//! The outermost loop the region has seen come round is asked for first; an
//! inner one when it runs long without the outer coming round.

use super::super::JitFn;
use super::{build, emit, worker, Env, Job, Made, MAX_KIND_ROUNDS, MAX_PRIV_ROUNDS, MAX_ROUNDS};
use rustc_hash::FxHashSet;

env_off_switch! {
    /// Leave a running loop in its memory region.
    fn opt_osr_enabled() = "ZIPP_NO_OPT_OSR"
}

/// Looks at a loop's back-edge (`Vm::osr_poll`) before its body is asked for.
const ASKS: u32 = 2;

/// How long after the first look, in clock ticks: about what a body takes to
/// make, which a loop near its end would not earn back.
const ASK_CYCLES: u64 = 2_000_000;

/// A run shorter than this that ends inside the loop did not earn its entry,
/// and how many of them in a row a body is allowed.
const SHORT_RUN_CYCLES: u64 = 4_000;
const SHORT_RUNS: u32 = 32;

/// Times a loop's body may be made again for a callee's new entry.
const CROSS_RETRIES: u32 = 2;

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum OsrState {
    #[default]
    Idle,
    /// To be planned at the loop's next back-edge (`Vm::osr_plan`).
    Wanted,
    /// Being made.
    Pending,
    Ready,
    /// Not again.
    Off,
}

#[derive(Default)]
pub(crate) struct OsrLoop {
    state: OsrState,
    asks: u32,
    asked_first: u64,
    /// Its last back-edge.
    end: u32,
    /// Taken with no region first (`Vm::osr_direct_loop`).
    direct: bool,
    body_gen: u32,
    body: Option<OsrBody>,
    deopts: u32,
    /// The sites the present body deopted at, and those earlier ones did,
    /// built without their speculation (`OptFeedback`).
    sites: FxHashSet<u32>,
    generic: FxHashSet<u32>,
    rounds: u32,
    kind_rounds: u32,
    priv_rounds: u32,
    short_runs: u32,
    /// The runs of its body, and the cycles they took.
    runs: u32,
    ticks: u64,
    cross_retries: u32,
    /// What the body being made assumes of the function's global slots.
    slow_global_loads: FxHashSet<u32>,
    /// The global-route epoch it was planned in.
    route_epoch: u32,
}

pub(crate) struct OsrBody {
    f: JitFn,
    inlined_callees: Vec<u32>,
    handlers: Vec<(u64, bool)>,
    /// The global-route epoch its slots were last checked at, and the answer.
    routes: (u32, bool),
}

/// What `Vm::try_run_opt_osr` needs to run a body.
pub(crate) struct OsrRun {
    pub(crate) entry: usize,
    pub(crate) body_gen: u32,
    /// Its last back-edge.
    pub(crate) end: u32,
    pub(crate) handlers: Vec<(u64, bool)>,
}

impl super::super::Jit {
    pub(crate) fn osr_state(&self, func_id: u32, head: u32) -> OsrState {
        self.osr_loops.get(&(func_id, head)).map_or(OsrState::Idle, |l| l.state)
    }

    /// Whether any loop has a body (`try_run_opt_osr` looks for one then).
    #[inline]
    pub(crate) fn has_osr_bodies(&self) -> bool {
        !self.osr_gens.is_empty()
    }

    /// Another look at the loop headed at `head`: whether its body is wanted
    /// now.
    pub(crate) fn osr_ask(&mut self, func_id: u32, head: u32) -> bool {
        let l = self.osr_loops.entry((func_id, head)).or_default();
        let now = super::super::cycle_stamp();
        if l.asks == 0 {
            l.asked_first = now;
        }
        l.asks += 1;
        if l.asks < ASKS || now.wrapping_sub(l.asked_first) < ASK_CYCLES {
            return false;
        }
        l.state = OsrState::Wanted;
        true
    }

    /// The loop at `head` is planned with no region having run it.
    pub(crate) fn osr_mark_direct(&mut self, func_id: u32, head: u32) {
        self.osr_loops.entry((func_id, head)).or_default().direct = true;
    }

    /// Whether a loop inside `start..=end` has such a body, or is to have one.
    pub(crate) fn osr_encloses_direct(&self, func_id: u32, start: u32, end: u32) -> bool {
        self.osr_loops.iter().any(|(&(f, head), l)| {
            f == func_id
                && l.direct
                && matches!(l.state, OsrState::Pending | OsrState::Ready)
                && start <= head
                && l.end <= end
                && (head, l.end) != (start, end)
        })
    }

    /// Whether a loop inside `start..=end` has a body in `state`.
    pub(crate) fn osr_encloses(&self, func_id: u32, start: u32, end: u32, state: OsrState) -> bool {
        self.osr_loops
            .iter()
            .any(|(&(f, head), l)| f == func_id && l.state == state && start <= head && l.end <= end && (head, l.end) != (start, end))
    }

    /// Tier O does not take the loop `start..=end`: bodies of loops inside it
    /// that no region ran first, and that run for a few turns at a time, make
    /// way for a region over the whole. With one of them in it the loop would
    /// have none, and the interpreter's turns of it cost more than they save.
    pub(crate) fn osr_yield_short(&mut self, func_id: u32, start: u32, end: u32) {
        let short = |l: &OsrLoop| l.runs > 0 && l.ticks / u64::from(l.runs) < SHORT_RUN_CYCLES;
        let heads: Vec<u32> = self
            .osr_loops
            .iter()
            .filter(|(&(f, head), l)| {
                f == func_id && l.direct && l.state == OsrState::Ready && start <= head && l.end <= end && (head, l.end) != (start, end) && short(l)
            })
            .map(|(k, _)| k.1)
            .collect();
        for head in heads {
            if crate::jitlog_enabled() {
                eprintln!("[jit] Tier O fn{func_id} loop at {head} OFF (short, in the loop at {start})");
            }
            self.osr_off(func_id, head);
        }
    }

    pub(crate) fn osr_off(&mut self, func_id: u32, head: u32) {
        self.osr_drop(func_id, head, OsrState::Off);
    }

    /// Plans of a loop of `func_id` are being built: for Tier O.
    pub(crate) fn osr_planning(&mut self, func_id: Option<u32>) {
        self.osr_planning = func_id;
    }

    /// The sites the next body of the loop builds without speculation, and
    /// how many bodies it has had.
    pub(crate) fn osr_learned(&self, func_id: u32, head: u32) -> (bool, u32) {
        self.osr_loops
            .get(&(func_id, head))
            .map_or((false, 0), |l| (l.generic.contains(&build::ENTRY_SITE), l.rounds))
    }

    /// Take the loop's body out of use. It may be running.
    fn osr_drop(&mut self, func_id: u32, head: u32, to: OsrState) {
        let l = self.osr_loops.entry((func_id, head)).or_default();
        if l.state == OsrState::Pending {
            self.osr_pending -= 1;
            self.opt_worker.cancel(l.body_gen);
        }
        l.state = to;
        l.asks = 0;
        l.deopts = 0;
        l.short_runs = 0;
        self.osr_gens.remove(&l.body_gen);
        if let Some(b) = l.body.take() {
            self.retired_fns.push(b.f);
        }
    }

    /// Make the body of a loop from its plans, here or on the helper thread.
    pub(crate) fn osr_compile(
        &mut self,
        func_id: u32,
        head: u32,
        env: Env,
        plans: Box<super::super::CompilePlans>,
    ) {
        let body_gen = env.body_gen;
        let l = self.osr_loops.entry((func_id, head)).or_default();
        l.state = OsrState::Pending;
        l.end = env.osr.as_ref().map_or(head, |o| o.end);
        l.body_gen = body_gen;
        l.route_epoch = env.route_epoch;
        l.slow_global_loads.clone_from(&plans.slow_global_loads);
        self.osr_pending += 1;
        self.osr_gens.insert(body_gen, (func_id, head));
        if super::opt_thread_enabled() {
            self.opt_worker.submit(func_id, body_gen, worker::Work::Opt(Job::new(env, plans)));
        } else {
            let made = super::make(&env, &plans);
            self.osr_install(body_gen, made);
        }
    }

    /// The learned sites of a loop's body and of the function's.
    pub(crate) fn osr_generic(&self, func_id: u32, head: u32) -> Option<FxHashSet<u32>> {
        let mut g = self.osr_loops.get(&(func_id, head)).map(|l| l.generic.clone()).unwrap_or_default();
        if let Some(fb) = self.opt_feedback.get(&func_id) {
            g.extend(fb.generic.iter().copied().filter(|&s| s != build::ENTRY_SITE && s != build::ALL_SITES));
        }
        (!g.is_empty()).then_some(g)
    }

    /// `made` is the loop's body `body_gen`; given back when it is no loop's.
    pub(super) fn osr_install(&mut self, body_gen: u32, made: Option<Made>) -> Option<Option<Made>> {
        let Some(&(func_id, head)) = self.osr_gens.get(&body_gen) else {
            return Some(made);
        };
        let l = self.osr_loops.get_mut(&(func_id, head)).expect("a loop being made is known");
        debug_assert_eq!(l.state, OsrState::Pending);
        self.osr_pending -= 1;
        let published = made.and_then(|m| {
            let Made { code, inlined_callees, osr_handlers, .. } = m;
            emit::publish(code).map(|p| (p.0, inlined_callees, osr_handlers))
        });
        let Some((f, inlined_callees, handlers)) = published else {
            l.state = OsrState::Off;
            self.osr_gens.remove(&body_gen);
            if crate::jitlog_enabled() {
                eprintln!("[jit] Tier O fn{func_id} loop at {head} DECLINED");
            }
            return None;
        };
        let epoch = l.route_epoch;
        let (a, n) = f.code_span();
        crate::vm::prof::pc::register(a, n, || format!("fn{func_id}<loop {head}> tier-o"));
        l.state = OsrState::Ready;
        l.body = Some(OsrBody { f, inlined_callees, handlers, routes: (epoch, true) });
        None
    }

    /// What the loop's body assumes of global slots, when that has not been
    /// looked at since `epoch`: the loop's last position, the slots it reads
    /// through the slow path, and the functions inlined.
    pub(crate) fn osr_routes_unknown(&self, func_id: u32, head: u32, epoch: u32) -> Option<(u32, FxHashSet<u32>, Vec<u32>)> {
        let l = self.osr_loops.get(&(func_id, head))?;
        let b = l.body.as_ref().filter(|b| b.routes.0 != epoch)?;
        Some((l.end, l.slow_global_loads.clone(), b.inlined_callees.clone()))
    }

    pub(crate) fn osr_set_routes(&mut self, func_id: u32, head: u32, epoch: u32, ok: bool) {
        if let Some(b) = self.osr_loops.get_mut(&(func_id, head)).and_then(|l| l.body.as_mut()) {
            b.routes = (epoch, ok);
        }
    }

    /// The loop's body, if it is ready and may run (`osr_set_routes`).
    pub(crate) fn osr_run(&self, func_id: u32, head: u32) -> Option<OsrRun> {
        let l = self.osr_loops.get(&(func_id, head))?;
        let b = l.body.as_ref().filter(|b| b.routes.1)?;
        Some(OsrRun { entry: b.f.entry() as usize, body_gen: l.body_gen, end: l.end, handlers: b.handlers.clone() })
    }

    /// Body `body_gen` left at `ip` after `ticks`: one that keeps leaving
    /// early for an op inside its loop is not used again.
    pub(crate) fn osr_note_exit(&mut self, body_gen: u32, ip: u32, ticks: u64) {
        let Some(&(func_id, head)) = self.osr_gens.get(&body_gen) else {
            return;
        };
        let l = self.osr_loops.get_mut(&(func_id, head)).expect("a loop with a body is known");
        l.runs = l.runs.saturating_add(1);
        l.ticks = l.ticks.saturating_add(ticks);
        if !(head..=l.end).contains(&ip) || ticks >= SHORT_RUN_CYCLES {
            l.short_runs = 0;
            return;
        }
        l.short_runs += 1;
        if l.short_runs >= SHORT_RUNS {
            if crate::jitlog_enabled() {
                eprintln!("[jit] Tier O fn{func_id} loop at {head} OFF ({SHORT_RUNS} short runs, last at {ip})");
            }
            self.osr_drop(func_id, head, OsrState::Off);
        }
    }

    /// `note_opt_deopt` for a loop's body.
    pub(super) fn note_osr_deopt(&mut self, why: u32, body_gen: u32) {
        let Some(&(func_id, head)) = self.osr_gens.get(&body_gen) else {
            return;
        };
        let l = self.osr_loops.get_mut(&(func_id, head)).expect("a loop with a body is known");
        l.deopts += 1;
        l.sites.insert(why);
        // Before that many short runs take the body away with nothing learned.
        let limit = if l.rounds == 0 && l.sites.len() == 1 { 16 } else { SHORT_RUNS - 8 };
        if l.deopts < limit {
            return;
        }
        let sites = std::mem::take(&mut l.sites);
        if sites.iter().all(|&s| build::elem_kind_site(s)) {
            l.kind_rounds += 1;
            if l.kind_rounds >= MAX_KIND_ROUNDS {
                l.generic.insert(build::ALL_ELEM_KINDS);
            }
        } else if sites.iter().all(|&s| build::priv_layout_site(s)) {
            l.priv_rounds += 1;
            if l.priv_rounds >= MAX_PRIV_ROUNDS {
                l.generic.insert(build::ALL_PRIV_LAYOUTS);
            }
        } else {
            l.rounds += 1;
        }
        if crate::jitlog_enabled() {
            let mut s: Vec<u32> = sites.iter().copied().collect();
            s.sort_unstable();
            eprintln!("[jit] Tier O fn{func_id} loop at {head} EVICTED ({} deopts, round {}, sites {s:?})", l.deopts, l.rounds);
        }
        let widened = sites.iter().all(|&s| build::widens(s));
        // The function's body has the same operations at the same places, and
        // finds as much out only once a call.
        let entry = |s: &u32| *s == build::ENTRY_SITE;
        self.opt_feedback.entry(func_id).or_default().generic.extend(sites.iter().copied().filter(|s| !entry(s)));
        l.generic.extend(sites);
        if l.rounds >= 2 && !widened {
            l.generic.insert(build::ALL_SITES);
        }
        let to = if l.rounds >= MAX_ROUNDS { OsrState::Off } else { OsrState::Idle };
        self.osr_drop(func_id, head, to);
    }

    /// `note_opt_route_exit` for a loop's body: a loop that leaves through a
    /// `finally` each time round is better off where it was.
    pub(super) fn note_osr_route_exit(&mut self, body_gen: u32) {
        let Some(&(func_id, head)) = self.osr_gens.get(&body_gen) else {
            return;
        };
        let l = self.osr_loops.get_mut(&(func_id, head)).expect("a loop with a body is known");
        l.short_runs += 1;
        if l.short_runs >= SHORT_RUNS {
            self.osr_drop(func_id, head, OsrState::Off);
        }
    }

    /// A callee of `func_id` has a new entry: the bodies of its loops are
    /// made again, with the call lanes it allows.
    pub(in crate::codegen) fn osr_cross_retry(&mut self, func_id: u32) {
        let heads: Vec<u32> = self
            .osr_gens
            .values()
            .filter(|k| k.0 == func_id)
            .map(|k| k.1)
            .collect();
        for head in heads {
            let l = self.osr_loops.get_mut(&(func_id, head)).expect("a loop with a body is known");
            if l.cross_retries < CROSS_RETRIES {
                l.cross_retries += 1;
                self.osr_drop(func_id, head, OsrState::Idle);
            }
        }
    }

    /// Give up on the loops being made: they were planned from what is no
    /// longer so.
    pub(super) fn osr_forget_pending(&mut self) {
        let keys: Vec<(u32, u32)> = self.osr_gens.values().copied().collect();
        for (func_id, head) in keys {
            if self.osr_state(func_id, head) == OsrState::Pending {
                self.osr_drop(func_id, head, OsrState::Idle);
            }
        }
    }

    /// Take every loop's body out of use.
    pub(super) fn osr_forget_all(&mut self) {
        let keys: Vec<(u32, u32)> = self.osr_gens.values().copied().collect();
        for (func_id, head) in keys {
            self.osr_drop(func_id, head, OsrState::Idle);
        }
    }
}
