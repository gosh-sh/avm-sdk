//! Feature-only receive-path wall-clock observations. No state or error decision
//! reads these values. One bounded collector per operation; no per-item logging.
//! Samples are [summed_ns, count, first_start_ns, last_end_ns]. Worker intervals
//! can overlap. Sum-only item clocks have zero start/end; they are nested work.

use core::marker::PhantomData;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

pub const PHASE_NAMES: [&str; 48] = [
    "import_prepare",
    "import_topology",
    "import_accounts",
    "import_queue_owner",
    "import_bundles",
    "import_sources",
    "import_occupancy",
    "import_scan",
    "import_successor_index",
    "import_install",
    "import_publish",
    "import_message_parse",
    "import_retain",
    "literal_setup",
    "literal_join",
    "literal_queue_branch",
    "literal_accounts_branch",
    "literal_queue_setup",
    "literal_queue_apply",
    "literal_accounts_split",
    "literal_accounts_index",
    "literal_accounts_merge",
    "literal_index_new",
    "literal_index_join",
    "literal_index_merge",
    "literal_account_loop",
    "literal_body_callback",
    "literal_root_finish",
    "literal_index_publish",
    "literal_accounts_finish",
    "literal_snapshot_clone",
    "literal_queue_drop",
    "literal_index_drop",
    "literal_images_drop",
    "literal_side_publish",
    "literal_queue_consume",
    "literal_queue_commit",
    "literal_queue_import",
    "literal_nonce",
    "literal_boundary_body",
    "literal_index_split",
    "literal_queue_decode_fill",
    "literal_queue_admit_bind",
    "literal_queue_occupancy",
    "literal_queue_publish",
    "literal_record_finish",
    "literal_consume_retain",
    "import_source_parse",
];
const N: usize = PHASE_NAMES.len();

struct Collector {
    started: Instant,
    slots: [[AtomicU64; 4]; N],
}

#[derive(Clone, Default)]
pub struct Context(Option<Arc<Collector>>);

std::thread_local! {
    static CURRENT: RefCell<Context> = const { RefCell::new(Context(None)) };
}

impl Context {
    pub fn new(enabled: bool) -> Self {
        Self(enabled.then(|| {
            Arc::new(Collector {
                started: Instant::now(),
                slots: std::array::from_fn(|_| {
                    [
                        AtomicU64::new(0),
                        AtomicU64::new(0),
                        AtomicU64::new(u64::MAX),
                        AtomicU64::new(0),
                    ]
                }),
            })
        }))
    }

    /// Explicitly propagate to a Rayon task; thread-local state is never implicit.
    pub fn current() -> Self {
        CURRENT.with(|slot| slot.borrow().clone())
    }

    pub fn enabled(&self) -> bool {
        self.0.is_some()
    }

    pub fn enter(&self) -> Guard {
        let previous = CURRENT.with(|slot| slot.replace(self.clone()));
        Guard { previous, not_send: PhantomData }
    }

    pub fn samples(&self) -> [[u64; 4]; N] {
        std::array::from_fn(|i| match &self.0 {
            Some(inner) => {
                let row = &inner.slots[i];
                let first = row[2].load(Ordering::Relaxed);
                [
                    row[0].load(Ordering::Relaxed),
                    row[1].load(Ordering::Relaxed),
                    if first == u64::MAX { 0 } else { first },
                    row[3].load(Ordering::Relaxed),
                ]
            }
            None => [0; 4],
        })
    }

    /// Aggregate item clocks locally, then publish once per batch/partition.
    pub fn add_sum(&self, phase: usize, ns: u64, count: u64) {
        if let Some(inner) = &self.0 {
            inner.slots[phase][0].fetch_add(ns, Ordering::Relaxed);
            inner.slots[phase][1].fetch_add(count, Ordering::Relaxed);
        }
    }
}

pub struct Guard {
    previous: Context,
    // A thread-local scope must leave on the thread that entered it.
    not_send: PhantomData<Rc<()>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        CURRENT.with(|slot| {
            slot.replace(self.previous.clone());
        });
    }
}

pub struct Clock {
    context: Context,
    phase: usize,
    started: Option<Instant>,
}

impl Clock {
    pub fn start(phase: usize) -> Self {
        let context = Context::current();
        let started = context.enabled().then(Instant::now);
        Self { context, phase, started }
    }

    pub fn finish(self) {}
}

impl Drop for Clock {
    fn drop(&mut self) {
        if let (Some(inner), Some(started)) = (&self.context.0, self.started) {
            let end = inner.started.elapsed().as_nanos() as u64;
            let begin = started.duration_since(inner.started).as_nanos() as u64;
            let row = &inner.slots[self.phase];
            row[0].fetch_add(end - begin, Ordering::Relaxed);
            row[1].fetch_add(1, Ordering::Relaxed);
            row[2].fetch_min(begin, Ordering::Relaxed);
            row[3].fetch_max(end, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_thread_context_and_nested_scope_are_isolated() {
        assert!(!Context::current().enabled());
        let outer = Context::new(true);
        let inner = Context::new(true);
        let scope = outer.enter();
        {
            let _scope = inner.enter();
            Clock::start(0).finish();
        }
        Clock::start(1).finish();
        let child = Context::current();
        std::thread::spawn(move || {
            assert!(!Context::current().enabled());
            let _scope = child.enter();
            Clock::start(2).finish();
        })
        .join()
        .unwrap();
        drop(scope);
        Clock::start(3).finish();
        assert_eq!(inner.samples()[0][1], 1);
        let samples = outer.samples();
        assert_eq!([samples[0][1], samples[1][1], samples[2][1], samples[3][1]], [0, 1, 1, 0]);
        assert!(!Context::current().enabled());
        for sample in samples {
            if sample[1] != 0 {
                assert!(sample[3] >= sample[2] + sample[0]);
            }
        }
    }
}
