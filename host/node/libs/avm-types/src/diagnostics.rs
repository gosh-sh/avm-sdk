//! Bounded runtime delivery for the typed AVM diagnostic stream.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::format;
use std::fs::File;
use std::fs::{self};
use std::io::BufWriter;
use std::io::Write;
use std::io::{self};
use std::num::NonZeroU64;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::mpsc::SyncSender;
use std::sync::mpsc::TrySendError;
use std::sync::mpsc::{self};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use crate::DiagRecord;

// Reuse the producer summary transport's record capacity. The same bound
// limits active artifact owners and therefore open provisional files.
const CAPACITY: usize = 256;
const SUCCESS: u8 = 1;
const FAILED: u8 = 2;
static LEVEL: AtomicU8 = AtomicU8::new(0);
static RUNTIME: OnceLock<Runtime> = OnceLock::new();

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
pub enum DiagnosticLevel {
    #[default]
    Error = 1,
    Warn,
    Info,
    Debug,
    Trace,
}

impl DiagnosticLevel {
    pub const fn for_failure(failed: bool) -> Self {
        if failed {
            Self::Error
        } else {
            Self::Trace
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DiagnosticRetention {
    #[default]
    RetentionPerBlock,
    RetentionFailedOnly,
    RetentionSampled {
        sample_every: NonZeroU64,
    },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DiagnosticProfile {
    pub level: DiagnosticLevel,
    pub retention: DiagnosticRetention,
}

#[derive(Default)]
struct Counters {
    dropped: AtomicU64,
    writer_failures: AtomicU64,
    unavailable: AtomicBool,
    active_attempts: AtomicUsize,
}

impl Counters {
    fn lose(&self, count: u64) {
        self.dropped.fetch_add(count, Ordering::Relaxed);
    }

    fn writer_failed(&self) {
        if !self.unavailable.swap(true, Ordering::Relaxed) {
            self.writer_failures.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct Runtime {
    profile: DiagnosticProfile,
    max_wait: Duration,
    records: SyncSender<Message>,
    writer: Arc<WriterState>,
    counters: Arc<Counters>,
    next_attempt: AtomicU64,
    ingress_depth: Option<IngressDepthRecorder>,
}

type IngressDepthWriter = fn([u8; 32], u64) -> io::Result<()>;

struct IngressDepth {
    block_id: [u8; 32],
    pending: u64,
}

/// A fixed-width input to the process-local diagnostic writer.
pub struct IngressDepthRecorder {
    records: SyncSender<IngressDepth>,
    control: SyncSender<Message>,
    writer: Arc<WriterState>,
    counters: Arc<Counters>,
    max_wait: Duration,
}

impl IngressDepthRecorder {
    #[inline]
    pub fn record(&self, block_id: [u8; 32], pending: u64) {
        if self.counters.unavailable.load(Ordering::Relaxed) {
            self.counters.lose(1);
            return;
        }
        match self.records.try_send(IngressDepth { block_id, pending }) {
            Ok(()) => {
                if self.max_wait.is_zero() {
                    let _ = self.control.try_send(Message::IngressDepthReady);
                }
            }
            Err(error) => self.record_slow(error),
        }
    }

    #[cold]
    fn record_slow(&self, error: TrySendError<IngressDepth>) {
        if let TrySendError::Full(record) = error {
            let started = Instant::now();
            let deadline = CURRENT.with_borrow(|context| match context {
                Context::Attempt(attempt) => attempt.deadline,
                _ => None,
            });
            // A full control queue is already waking the writer.
            let _ = self.control.try_send(Message::IngressDepthReady);
            let budget = wait_budget(self.max_wait.saturating_sub(started.elapsed()), deadline);
            if self.writer.enqueue_trace(&self.counters, &self.records, record, budget) {
                return;
            }
        }
        self.counters.writer_failed();
        self.counters.lose(1);
    }
}

struct IngressDepthConsumer {
    records: Receiver<IngressDepth>,
    write: IngressDepthWriter,
    poll_interval: Option<Duration>,
}

impl IngressDepthConsumer {
    fn drain(&self, writer: &WriterState, counters: &Counters) {
        for record in self.records.try_iter().take(CAPACITY) {
            writer.freed_slot();
            if counters.unavailable.load(Ordering::Relaxed) {
                counters.lose(1);
            } else if (self.write)(record.block_id, record.pending).is_err() {
                counters.writer_failed();
                counters.lose(1);
            }
        }
    }
}

fn wait_budget(max_wait: Duration, deadline: Option<Instant>) -> Duration {
    deadline.map_or(max_wait, |deadline| {
        max_wait.min(deadline.saturating_duration_since(Instant::now()))
    })
}

pub fn ingress_depth_recorder() -> Option<&'static IngressDepthRecorder> {
    RUNTIME.get()?.ingress_depth.as_ref()
}

/// Flush observations already submitted, using the existing recorder wait bound.
pub fn flush_ingress_depth() -> bool {
    let Some(recorder) = ingress_depth_recorder() else { return true };
    let started = Instant::now();
    let (done, receive) = mpsc::sync_channel(1);
    let submitted = match recorder.control.try_send(Message::FlushIngressDepth(done)) {
        Ok(()) => true,
        Err(TrySendError::Full(message)) => recorder.writer.enqueue_trace(
            &recorder.counters,
            &recorder.control,
            message,
            recorder.max_wait.saturating_sub(started.elapsed()),
        ),
        Err(TrySendError::Disconnected(_)) => false,
    };
    let flushed = submitted
        && receive.recv_timeout(recorder.max_wait.saturating_sub(started.elapsed())).is_ok();
    if !flushed {
        recorder.counters.writer_failed();
    }
    flushed
}

struct Attempt {
    id: u64,
    parent_block_id: [u8; 32],
    deadline: Option<Instant>,
    outcome: AtomicU8,
    pending: AtomicUsize,
    has_records: AtomicBool,
    counters: Arc<Counters>,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        self.counters.active_attempts.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Clone, Default)]
pub struct DiagnosticContext(Context);

#[derive(Clone, Default)]
enum Context {
    #[default]
    Inactive,
    Overflow,
    Attempt(Arc<Attempt>),
}

std::thread_local! {
    static CURRENT: RefCell<Context> = const { RefCell::new(Context::Inactive) };
}

impl DiagnosticContext {
    pub fn run<T>(&self, work: impl FnOnce() -> T) -> T {
        if !enabled(DiagnosticLevel::Error) {
            return work();
        }
        struct Restore(Option<Context>);
        impl Drop for Restore {
            fn drop(&mut self) {
                if let Some(previous) = self.0.take() {
                    CURRENT.replace(previous);
                }
            }
        }
        let _restore = Restore(Some(CURRENT.replace(self.0.clone())));
        work()
    }
}

pub fn capture_context() -> DiagnosticContext {
    if !enabled(DiagnosticLevel::Error) {
        return DiagnosticContext::default();
    }
    DiagnosticContext(CURRENT.with_borrow(Clone::clone))
}

/// Initialize the process-local recorder once, before any AVM attempts.
/// Directory creation is deferred to the writer's first event.
pub fn install(profile: DiagnosticProfile, root: PathBuf, max_wait: Duration) -> bool {
    install_with_ingress_depth(profile, root, max_wait, None)
}

/// Enable the promotion record independently of attempt retention and filtering.
pub fn install_with_ingress_depth(
    profile: DiagnosticProfile,
    root: PathBuf,
    max_wait: Duration,
    emit_ingress_depth: Option<IngressDepthWriter>,
) -> bool {
    let mut initialized = false;
    let runtime = RUNTIME.get_or_init(|| {
        initialized = true;
        let (records, receive) = mpsc::sync_channel(CAPACITY);
        let counters = Arc::new(Counters::default());
        let writer = Arc::new(WriterState::default());
        let writer_counters = counters.clone();
        let shared_writer = writer.clone();
        // The writer uses the same bounds and loss counters for both inputs.
        // The writer polls the fixed-width promotion lane on the configured
        // block-production interval. A full lane wakes it directly.
        let (ingress_depth, ingress_consumer) = match emit_ingress_depth {
            Some(write) => {
                let (send, receive) = mpsc::sync_channel(CAPACITY);
                (
                    Some(IngressDepthRecorder {
                        records: send,
                        control: records.clone(),
                        writer: writer.clone(),
                        counters: counters.clone(),
                        max_wait,
                    }),
                    Some(IngressDepthConsumer {
                        records: receive,
                        write,
                        poll_interval: (!max_wait.is_zero()).then_some(max_wait),
                    }),
                )
            }
            None => (None, None),
        };
        if thread::Builder::new()
            .name("avm-diagnostic-writer".into())
            .spawn(move || {
                drain(profile, root, &writer_counters, &shared_writer, receive, ingress_consumer)
            })
            .is_err()
        {
            counters.writer_failed();
        }
        Runtime {
            profile,
            max_wait,
            records,
            writer,
            counters,
            next_attempt: AtomicU64::new(0),
            ingress_depth,
        }
    });
    LEVEL.store(runtime.profile.level as u8, Ordering::Relaxed);
    initialized
}

#[inline]
pub fn enabled(level: DiagnosticLevel) -> bool {
    LEVEL.load(Ordering::Relaxed) >= level as u8
}

#[inline]
pub(crate) fn wants_record(level: DiagnosticLevel) -> bool {
    enabled(level) && CURRENT.with_borrow(|context| !matches!(context, Context::Inactive))
}

pub fn loss_counts() -> (u64, u64) {
    RUNTIME.get().map_or((0, 0), |runtime| {
        (
            runtime.counters.dropped.load(Ordering::Relaxed),
            runtime.counters.writer_failures.load(Ordering::Relaxed),
        )
    })
}

/// Start exactly one attempt. The only use of the result is to select retention.
pub fn with_attempt<T, E>(
    parent_block_id: [u8; 32],
    deadline: Option<Instant>,
    work: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    let Some(runtime) = RUNTIME.get() else { return work() };
    let context = DiagnosticContext(runtime.begin(parent_block_id, deadline));
    let result = context.run(work);
    if let Context::Attempt(attempt) = &context.0 {
        attempt.outcome.store(if result.is_ok() { SUCCESS } else { FAILED }, Ordering::Release);
        if attempt.has_records.load(Ordering::Relaxed) {
            runtime.writer.completion_epoch.fetch_add(1, Ordering::Release);
            // A full queue already has a message that will wake the writer.
            let _ = runtime.records.try_send(Message::Completed);
        }
    }
    result
}

impl Runtime {
    fn begin(&self, parent_block_id: [u8; 32], deadline: Option<Instant>) -> Context {
        let Ok(previous) =
            self.next_attempt
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        else {
            return Context::Overflow;
        };
        let id = previous + 1;
        if let DiagnosticRetention::RetentionSampled { sample_every } = self.profile.retention {
            if !id.is_multiple_of(sample_every.get()) {
                return Context::Inactive;
            }
        }
        if self
            .counters
            .active_attempts
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < CAPACITY).then_some(count + 1)
            })
            .is_err()
        {
            return Context::Overflow;
        }
        Context::Attempt(Arc::new(Attempt {
            id,
            parent_block_id,
            deadline,
            outcome: AtomicU8::new(0),
            pending: AtomicUsize::new(0),
            has_records: AtomicBool::new(false),
            counters: self.counters.clone(),
        }))
    }

    fn enqueue(&self, attempt: Arc<Attempt>, level: DiagnosticLevel, record: OwnedRecord) {
        if self.counters.unavailable.load(Ordering::Relaxed) {
            self.counters.lose(1);
            return;
        }
        if attempt.pending.fetch_add(1, Ordering::Relaxed) == 0 {
            attempt.has_records.store(true, Ordering::Relaxed);
        }
        let queued = Message::Record(Queued { attempt: attempt.clone(), level, record });
        let writer_failed = match self.records.try_send(queued) {
            Ok(()) => return,
            Err(TrySendError::Disconnected(_)) => true,
            Err(TrySendError::Full(queued)) if self.profile.level == DiagnosticLevel::Trace => {
                let wait = wait_budget(self.max_wait, attempt.deadline);
                if self.writer.enqueue_trace(&self.counters, &self.records, queued, wait) {
                    return;
                }
                true
            }
            Err(TrySendError::Full(_)) => false,
        };
        attempt.pending.fetch_sub(1, Ordering::AcqRel);
        if writer_failed {
            self.counters.writer_failed();
        }
        self.counters.lose(1);
    }
}

impl WriterState {
    fn enqueue_trace<T>(
        &self,
        counters: &Counters,
        records: &SyncSender<T>,
        mut message: T,
        budget: Duration,
    ) -> bool {
        struct Waiting<'a>(&'a AtomicUsize);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let started = Instant::now();
        let waiting = &self.waiting;
        waiting.fetch_add(1, Ordering::AcqRel);
        let _waiting = Waiting(waiting);
        let mut guard = self.space.lock().unwrap_or_else(|error| error.into_inner());
        loop {
            if counters.unavailable.load(Ordering::Relaxed) {
                return false;
            }
            match records.try_send(message) {
                Ok(()) => return true,
                Err(TrySendError::Disconnected(_)) => return false,
                Err(TrySendError::Full(unsent)) => message = unsent,
            }
            let remaining = budget.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return false;
            }
            let (next, _) = self
                .space_available
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|error| error.into_inner());
            guard = next;
        }
    }
}

pub fn record_attempt_summary(
    level: DiagnosticLevel,
    stage_id: &'static str,
    error_code: Option<&'static str>,
    commitment: Option<[u8; 32]>,
) {
    const TARGET: &str = "avm.block_pipeline";
    const FUNCTION: &str = "avm-block-pipeline.produce_avm_block_part";
    if wants_record(level) {
        let record = DiagRecord {
            target: TARGET,
            function_id: FUNCTION,
            stage_id: Some(stage_id),
            error_code,
            ..crate::empty_diag_record()
        };
        capture_with_commitment(level, &record, commitment);
    }
}

/// Bridge the canonical and ABI metadata observers into the typed recorder.
/// Their production records supply only these optional fields at this boundary.
#[inline]
pub fn capture_canonical(
    level: DiagnosticLevel,
    target: &'static str,
    function_id: &'static str,
    run_id: Option<&str>,
    error_code: Option<&'static str>,
    counter_id: Option<&'static str>,
    counter_value: Option<u64>,
) {
    if wants_record(level) {
        capture(
            level,
            &DiagRecord {
                target,
                function_id,
                run_id,
                error_code,
                counter_id,
                counter_value,
                ..crate::empty_diag_record()
            },
        );
    }
}

pub(crate) fn capture(level: DiagnosticLevel, record: &DiagRecord<'_>) {
    capture_with_commitment(level, record, None);
}

fn capture_with_commitment(
    level: DiagnosticLevel,
    record: &DiagRecord<'_>,
    commitment: Option<[u8; 32]>,
) {
    let Some(runtime) = RUNTIME.get() else { return };
    let context = CURRENT.with_borrow(Clone::clone);
    match context {
        Context::Attempt(attempt) => match OwnedRecord::copy_from(record, commitment) {
            Some(record) => runtime.enqueue(attempt, level, record),
            None => runtime.counters.lose(1),
        },
        Context::Overflow => runtime.counters.lose(1),
        Context::Inactive => {}
    }
}

// Existing run identities are at most a 32-byte digest rendered in hex.
// Treat an unrepresentable observer value as a lost diagnostic.
struct RunId {
    bytes: [u8; 64],
    len: u8,
}

struct OwnedRecord {
    fields: DiagRecord<'static>,
    run_id: Option<RunId>,
    commitment: Option<[u8; 32]>,
}

impl OwnedRecord {
    fn copy_from(record: &DiagRecord<'_>, commitment: Option<[u8; 32]>) -> Option<Self> {
        let run_id = if let Some(id) = record.run_id {
            let mut bytes = [0; 64];
            bytes.get_mut(..id.len())?.copy_from_slice(id.as_bytes());
            Some(RunId { bytes, len: id.len() as u8 })
        } else {
            None
        };
        Some(Self { fields: DiagRecord { run_id: None, ..*record }, run_id, commitment })
    }

    fn write(&self, writer: &mut impl Write, level: DiagnosticLevel) -> io::Result<()> {
        let record = &self.fields;
        writer.write_all(&[level as u8])?;
        field(writer, 1, record.target.as_bytes())?;
        field(writer, 2, record.function_id.as_bytes())?;
        if let Some(id) = &self.run_id {
            field(writer, 3, &id.bytes[..usize::from(id.len)])?;
        }
        if let Some(value) = record.block_id {
            field(writer, 4, &value)?;
        }
        if let Some(value) = record.stage_id {
            field(writer, 5, value.as_bytes())?;
        }
        if let Some(value) = record.worker_id {
            field(writer, 6, &value.to_le_bytes())?;
        }
        if let Some(value) = record.account_address {
            field(writer, 7, &value)?;
        }
        if let Some(value) = record.message_hash {
            field(writer, 8, &value)?;
        }
        if let Some(value) = record.queue_seq {
            field(writer, 9, &value.to_le_bytes())?;
        }
        if let Some(value) = record.code_hash {
            field(writer, 10, &value)?;
        }
        if let Some(value) = record.error_code {
            field(writer, 11, value.as_bytes())?;
        }
        if let Some(value) = record.counter_id {
            field(writer, 12, value.as_bytes())?;
        }
        if let Some(value) = record.counter_value {
            field(writer, 13, &value.to_le_bytes())?;
        }
        if let Some(value) = self.commitment {
            field(writer, 14, &value)?;
        }
        writer.write_all(&[0])
    }
}

fn field(writer: &mut impl Write, tag: u8, bytes: &[u8]) -> io::Result<()> {
    let len = u16::try_from(bytes.len()).map_err(|_| io::ErrorKind::InvalidData)?;
    writer.write_all(&[tag])?;
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(bytes)
}

#[expect(
    clippy::large_enum_variant,
    reason = "a record moves by value through the bounded queue; boxing would allocate per record"
)]
enum Message {
    Record(Queued),
    Completed,
    IngressDepthReady,
    FlushIngressDepth(SyncSender<()>),
}

#[derive(Default)]
#[expect(
    clippy::disallowed_types,
    reason = "avm-types has no dependencies; parking_lot would change the hash-bound Cargo.lock"
)]
struct WriterState {
    completion_epoch: AtomicU64,
    waiting: AtomicUsize,
    space: Mutex<()>,
    space_available: std::sync::Condvar,
}

impl WriterState {
    fn freed_slot(&self) {
        if self.waiting.load(Ordering::Acquire) != 0 {
            // Pair with the trace sender's retry under the mutex so a wake
            // cannot arrive between detecting a full queue and waiting.
            let _guard = self.space.lock().unwrap_or_else(|error| error.into_inner());
            self.space_available.notify_all();
        }
    }
}

struct Queued {
    attempt: Arc<Attempt>,
    level: DiagnosticLevel,
    record: OwnedRecord,
}

struct PendingFile {
    attempt: Arc<Attempt>,
    file: BufWriter<File>,
    records: u64,
}

impl PendingFile {
    fn open(profile: DiagnosticProfile, root: &Path, attempt: Arc<Attempt>) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        let mut file = BufWriter::new(File::create(root.join(format!("{}.part", attempt.id)))?);
        let (policy, sample_every) = match profile.retention {
            DiagnosticRetention::RetentionPerBlock => (1, 0),
            DiagnosticRetention::RetentionFailedOnly => (2, 0),
            DiagnosticRetention::RetentionSampled { sample_every } => (3, sample_every.get()),
        };
        file.write_all(b"AVMDIAG\x01")?;
        file.write_all(&[profile.level as u8, policy])?;
        file.write_all(&sample_every.to_le_bytes())?;
        file.write_all(&attempt.id.to_le_bytes())?;
        file.write_all(&attempt.parent_block_id)?;
        Ok(Self { attempt, file, records: 0 })
    }

    fn finish(mut self, root: &Path, retain: bool, outcome: u8) -> io::Result<()> {
        let source = root.join(format!("{}.part", self.attempt.id));
        if retain {
            self.file.write_all(&[0, outcome])?;
            self.file.flush()?;
            drop(self.file);
            fs::rename(source, root.join(format!("{}.bin", self.attempt.id)))
        } else {
            // Abandon buffered bytes without asking BufWriter to flush them.
            let _ = self.file.into_parts();
            fs::remove_file(source)
        }
    }
}

fn drain(
    profile: DiagnosticProfile,
    root: PathBuf,
    counters: &Counters,
    writer: &WriterState,
    records: Receiver<Message>,
    ingress: Option<IngressDepthConsumer>,
) {
    let epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let root = root.join(format!("{}-{epoch}", std::process::id()));
    let mut active = BTreeMap::<u64, PendingFile>::new();
    let mut completed_epoch = 0;
    loop {
        if let Some(ingress) = &ingress {
            ingress.drain(writer, counters);
        }
        let message = match ingress.as_ref().and_then(|ingress| ingress.poll_interval) {
            Some(interval) => match records.recv_timeout(interval) {
                Ok(message) => message,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match records.recv() {
                Ok(message) => message,
                Err(_) => break,
            },
        };
        if profile.level == DiagnosticLevel::Trace || ingress.is_some() {
            writer.freed_slot();
        }
        match message {
            Message::Record(queued) => {
                if counters.unavailable.load(Ordering::Relaxed) {
                    counters.lose(1);
                } else if write_queued(profile, &root, &mut active, &queued).is_err() {
                    counters.writer_failed();
                    counters.lose(1);
                }
                queued.attempt.pending.fetch_sub(1, Ordering::AcqRel);
                finish_ready(profile, &root, counters, &mut active, queued.attempt.id);
            }
            Message::FlushIngressDepth(done) => {
                if let Some(ingress) = &ingress {
                    ingress.drain(writer, counters);
                }
                let _ = done.try_send(());
            }
            Message::Completed | Message::IngressDepthReady => {}
        }
        let epoch = writer.completion_epoch.load(Ordering::Acquire);
        if epoch != completed_epoch {
            completed_epoch = epoch;
            let ids = active.keys().copied().collect::<std::vec::Vec<_>>();
            for id in ids {
                finish_ready(profile, &root, counters, &mut active, id);
            }
        }
    }
}

fn write_queued(
    profile: DiagnosticProfile,
    root: &Path,
    active: &mut BTreeMap<u64, PendingFile>,
    queued: &Queued,
) -> io::Result<()> {
    use std::collections::btree_map::Entry;
    let file = match active.entry(queued.attempt.id) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => {
            entry.insert(PendingFile::open(profile, root, queued.attempt.clone())?)
        }
    };
    queued.record.write(&mut file.file, queued.level)?;
    file.records = file.records.saturating_add(1);
    Ok(())
}

fn finish_ready(
    profile: DiagnosticProfile,
    root: &Path,
    counters: &Counters,
    active: &mut BTreeMap<u64, PendingFile>,
    id: u64,
) {
    let Some(file) = active.get(&id) else { return };
    let outcome = file.attempt.outcome.load(Ordering::Acquire);
    if outcome == 0 || file.attempt.pending.load(Ordering::Acquire) != 0 {
        return;
    }
    if let Some(file) = active.remove(&id) {
        let failed = counters.unavailable.load(Ordering::Relaxed);
        let retain = !failed
            && (profile.retention != DiagnosticRetention::RetentionFailedOnly || outcome == FAILED);
        let records = file.records;
        if file.finish(root, retain, outcome).is_err() {
            counters.writer_failed();
            let _ = fs::remove_file(root.join(format!("{id}.part")));
            counters.lose(records);
        } else if failed {
            counters.lose(records);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transport(level: DiagnosticLevel, wait: Duration) -> (Runtime, Receiver<Message>) {
        let (records, receiver) = mpsc::sync_channel(1);
        (
            Runtime {
                profile: DiagnosticProfile { level, ..Default::default() },
                max_wait: wait,
                records,
                writer: Arc::default(),
                counters: Arc::default(),
                next_attempt: AtomicU64::new(0),
                ingress_depth: None,
            },
            receiver,
        )
    }

    fn submit(runtime: &Runtime, attempt: &Arc<Attempt>) {
        runtime.enqueue(
            attempt.clone(),
            runtime.profile.level,
            OwnedRecord::copy_from(&crate::empty_diag_record(), None).unwrap(),
        );
    }

    static OBSERVED_INGRESS_DEPTH: Mutex<std::vec::Vec<([u8; 32], u64)>> =
        Mutex::new(std::vec::Vec::new());

    fn capture_ingress_depth(block_id: [u8; 32], pending: u64) -> io::Result<()> {
        OBSERVED_INGRESS_DEPTH.lock().unwrap().push((block_id, pending));
        Ok(())
    }

    fn check_fresh_runtime(name: &str, check: impl FnOnce()) {
        const CHILD: &str = "AVM_TYPES_INGRESS_DEPTH_CHILD";
        let completed = format!("{CHILD} completed {name}");
        if std::env::var(CHILD).ok().as_deref() == Some(name) {
            check();
            std::println!("{completed}");
            return;
        }

        // The once-only runtime makes each initialization order process-local.
        let test_name = format!("diagnostics::tests::{name}");
        for _ in 0..2 {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &test_name, "--nocapture"])
                .env(CHILD, name)
                .output()
                .unwrap();
            let stdout = std::string::String::from_utf8_lossy(&result.stdout);
            assert!(
                result.status.success() && stdout.contains(&completed),
                "{test_name} did not complete successfully: {stdout} {}",
                std::string::String::from_utf8_lossy(&result.stderr),
            );
        }
    }

    #[test]
    fn ingress_depth_plain_install_first() {
        check_fresh_runtime("ingress_depth_plain_install_first", || {
            let root = std::env::var_os("AVM_TMPDIR").map(PathBuf::from).unwrap_or_default();
            let profile = DiagnosticProfile::default();
            assert!(ingress_depth_recorder().is_none());
            assert!(flush_ingress_depth());
            assert!(install(profile, root.clone(), Duration::ZERO));
            assert!(ingress_depth_recorder().is_none());
            assert!(!install_with_ingress_depth(
                profile,
                root,
                Duration::ZERO,
                Some(capture_ingress_depth),
            ));
            assert!(ingress_depth_recorder().is_none());
            assert!(flush_ingress_depth());
            assert_eq!(loss_counts(), (0, 0));
        });
    }

    #[test]
    fn ingress_depth_callback_install_first_flushes_observations() {
        check_fresh_runtime("ingress_depth_callback_install_first_flushes_observations", || {
            let root = std::env::var_os("AVM_TMPDIR").map(PathBuf::from).unwrap_or_default();
            let profile = DiagnosticProfile {
                retention: DiagnosticRetention::RetentionFailedOnly,
                ..Default::default()
            };
            assert!(install_with_ingress_depth(
                profile,
                root.clone(),
                Duration::from_secs(10),
                Some(capture_ingress_depth),
            ));
            let recorder = ingress_depth_recorder().unwrap();
            let later_profile = DiagnosticProfile { level: DiagnosticLevel::Trace, ..profile };
            assert!(!install(later_profile, root, Duration::ZERO));
            assert!(core::ptr::eq(recorder, ingress_depth_recorder().unwrap()));
            assert!(!enabled(DiagnosticLevel::Trace));

            recorder.record([1; 32], 41);
            recorder.record([2; 32], 42);
            assert!(flush_ingress_depth());
            assert_eq!(*OBSERVED_INGRESS_DEPTH.lock().unwrap(), [([1; 32], 41), ([2; 32], 42)]);
            assert_eq!(loss_counts(), (0, 0));
        });
    }

    fn install_ingress_depth_transport() -> (Receiver<Message>, Receiver<IngressDepth>) {
        let (mut runtime, control) = transport(DiagnosticLevel::Trace, Duration::ZERO);
        let (records, ingress) = mpsc::sync_channel(1);
        runtime.ingress_depth = Some(IngressDepthRecorder {
            records,
            control: runtime.records.clone(),
            writer: runtime.writer.clone(),
            counters: runtime.counters.clone(),
            max_wait: runtime.max_wait,
        });
        assert!(RUNTIME.set(runtime).is_ok());
        (control, ingress)
    }

    #[test]
    fn ingress_depth_flush_reports_closed_consumer() {
        check_fresh_runtime("ingress_depth_flush_reports_closed_consumer", || {
            let (control, ingress) = install_ingress_depth_transport();
            drop(control);
            drop(ingress);
            assert!(!flush_ingress_depth());
            assert_eq!(loss_counts(), (0, 1));
        });
    }

    #[test]
    fn ingress_depth_flush_reports_expired_acknowledgement() {
        check_fresh_runtime("ingress_depth_flush_reports_expired_acknowledgement", || {
            let (control, _ingress) = install_ingress_depth_transport();
            assert!(!flush_ingress_depth());
            assert!(matches!(control.try_recv().unwrap(), Message::FlushIngressDepth(_)));
            assert_eq!(loss_counts(), (0, 1));
        });
    }

    #[test]
    fn ingress_depth_full_queue_accounts_for_the_existing_cutoff_and_writer_failure() {
        let (runtime, _control) = transport(DiagnosticLevel::Error, Duration::MAX);
        let (records, receive) = mpsc::sync_channel(1);
        let recorder = IngressDepthRecorder {
            records,
            control: runtime.records.clone(),
            writer: runtime.writer.clone(),
            counters: runtime.counters.clone(),
            max_wait: runtime.max_wait,
        };
        recorder.record([1; 32], 41);
        let context = runtime.begin([0; 32], Some(Instant::now()));
        let previous = CURRENT.replace(context);
        recorder.record([2; 32], 42);
        CURRENT.replace(previous);
        let first = receive.try_recv().unwrap();
        assert_eq!((first.block_id, first.pending), ([1; 32], 41));
        assert!(receive.try_recv().is_err());
        recorder.record([3; 32], 43);
        assert_eq!(runtime.counters.dropped.load(Ordering::Relaxed), 2);
        assert_eq!(runtime.counters.writer_failures.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn ingress_depth_writer_errors_count_every_lost_record() {
        let (records, receive) = mpsc::sync_channel(2);
        for value in 1..=2 {
            assert!(records.try_send(IngressDepth { block_id: [value; 32], pending: 41 }).is_ok());
        }
        let consumer = IngressDepthConsumer {
            records: receive,
            write: |_, _| Err(io::ErrorKind::BrokenPipe.into()),
            poll_interval: None,
        };
        let counters = Counters::default();
        consumer.drain(&WriterState::default(), &counters);
        assert_eq!(counters.dropped.load(Ordering::Relaxed), 2);
        assert_eq!(counters.writer_failures.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn low_levels_drop_a_full_queue_and_do_not_mark_the_writer_failed() {
        for level in [
            DiagnosticLevel::Error,
            DiagnosticLevel::Warn,
            DiagnosticLevel::Info,
            DiagnosticLevel::Debug,
        ] {
            let (runtime, receiver) = transport(level, Duration::ZERO);
            let Context::Attempt(attempt) = runtime.begin([0; 32], None) else { panic!() };
            submit(&runtime, &attempt);
            submit(&runtime, &attempt);
            assert!(matches!(receiver.try_recv().unwrap(), Message::Record(_)));
            assert!(receiver.try_recv().is_err());
            assert_eq!(runtime.counters.dropped.load(Ordering::Relaxed), 1);
            assert_eq!(runtime.counters.writer_failures.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn trace_stops_waiting_after_the_existing_attempt_cutoff() {
        let (runtime, receiver) = transport(DiagnosticLevel::Trace, Duration::MAX);
        let Context::Attempt(attempt) = runtime.begin([0; 32], Some(Instant::now())) else {
            panic!()
        };
        submit(&runtime, &attempt);
        submit(&runtime, &attempt);
        assert!(matches!(receiver.try_recv().unwrap(), Message::Record(_)));
        assert!(receiver.try_recv().is_err());
        assert_eq!(runtime.counters.dropped.load(Ordering::Relaxed), 1);
        assert_eq!(runtime.counters.writer_failures.load(Ordering::Relaxed), 1);
        drop(receiver);
        submit(&runtime, &attempt);
        assert_eq!(runtime.counters.dropped.load(Ordering::Relaxed), 2);
        assert_eq!(runtime.counters.writer_failures.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn trace_keeps_delivering_when_the_writer_makes_room() {
        let (runtime, receiver) = transport(DiagnosticLevel::Trace, Duration::from_secs(10));
        let Context::Attempt(attempt) = runtime.begin([0; 32], None) else { panic!() };
        submit(&runtime, &attempt);
        thread::scope(|scope| {
            let writer = &runtime.writer;
            scope.spawn(move || {
                receiver.recv_timeout(Duration::from_secs(10)).unwrap();
                writer.freed_slot();
                receiver.recv_timeout(Duration::from_secs(10)).unwrap();
            });
            submit(&runtime, &attempt);
        });
        assert_eq!(runtime.counters.dropped.load(Ordering::Relaxed), 0);
        assert_eq!(runtime.counters.writer_failures.load(Ordering::Relaxed), 0);
    }
}
