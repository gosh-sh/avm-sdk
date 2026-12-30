//! Work that is too long for one call, done in slices: one slice per block.
//!
//! `slices.start` (body: `total` and `per_slice`, u64 LE each) begins a checksum
//! over `total` rounds and sends the account the first `slices.run` as a deferred
//! message. Each `slices.run` executes in a later block than the message that
//! sent it, does at most `per_slice` rounds and sends the next one, until the work
//! is done. Between two slices the account serves its other messages.
//!
//! One deferred message of an account waits at a time, and no input tells a
//! contract that one waits. The contract keeps its own mark in its data: while
//! `waiting` is set, `slices.start` and `slices.resume` fail with `BUSY`.
//!
//! A failed slice commits nothing. Its mark stays set, no next slice exists, and
//! only its callback tells the contract: `slices.result` clears the mark. The
//! rounds of the finished slices are kept, and `slices.resume` (body: `per_slice`)
//! goes on from there, with smaller slices when the failed one ran out of FUEL.
#![forbid(unsafe_code)]

use avm_contract_sdk::set_owner_key;
use avm_contract_sdk::CanonicalMessage;
use avm_contract_sdk::DeferredMessage;
use avm_contract_sdk::DeferringContract;
use avm_contract_sdk::InternalMessage;
use avm_contract_sdk::MaybeDeferred;
use avm_contract_sdk::MessageInput;
use avm_contract_sdk::MessageOutput;
use avm_contract_sdk::StateUpdate;
use avm_contract_sdk::OWNER_KEY_BYTES;

/// The first eight bytes of the BLAKE3 hash of each method name, little endian.
const START_METHOD_ID: u64 = 0x8e75_28f4_0e8f_7cc7;
const RESUME_METHOD_ID: u64 = 0x1016_103c_418c_4233;
const RUN_METHOD_ID: u64 = 0x260d_bb3c_0888_45cc;
const RESULT_METHOD_ID: u64 = 0xf676_f5d2_320a_1365;

const OWNER_KEY_OFFSET: u32 = 0;
const STATE_BYTES: usize = OWNER_KEY_BYTES + 4 * 8 + 1;

const INVALID_INIT: u32 = 1400;
const INVALID_STATE: u32 = 1401;
const INVALID_INPUT: u32 = 1402;
const BUSY: u32 = 1403;
const NOTHING_TO_RESUME: u32 = 1404;

/// The account data: the owner key, four u64 LE and the mark.
struct Work {
    owner_key: [u8; OWNER_KEY_BYTES],
    total: u64,
    per_slice: u64,
    done: u64,
    checksum: u64,
    /// A `slices.run` waits.
    waiting: bool,
}

impl Work {
    fn load(state: &[u8]) -> Option<Self> {
        let state: &[u8; STATE_BYTES] = state.try_into().ok()?;
        let (owner_key, rest) = state.split_first_chunk()?;
        let word = |index: usize| {
            Some(u64::from_le_bytes(rest.get(index * 8..index * 8 + 8)?.try_into().ok()?))
        };
        Some(Self {
            owner_key: *owner_key,
            total: word(0)?,
            per_slice: word(1)?,
            done: word(2)?,
            checksum: word(3)?,
            waiting: rest[32] != 0,
        })
    }

    fn store(&self) -> MessageOutput {
        let mut state = self.owner_key.to_vec();
        for word in [self.total, self.per_slice, self.done, self.checksum] {
            state.extend_from_slice(&word.to_le_bytes());
        }
        state.push(u8::from(self.waiting));
        MessageOutput::success(StateUpdate::FullReplace(state))
    }

    /// Commits the work and sends the next slice, if rounds are left.
    fn go_on(mut self, input: &MessageInput<'_>) -> MaybeDeferred<MessageOutput> {
        self.waiting = self.done < self.total;
        if !self.waiting {
            return self.store().into();
        }
        let next = DeferredMessage {
            fuel_fee_shells: 0, // execution inside the own DApp is free
            extra: Vec::new(),
            method_id: RUN_METHOD_ID,
            body: Vec::new(),
        };
        self.store().defer_to_self(input, next, Some(RESULT_METHOD_ID))
    }

    fn run_slice(&mut self) {
        let end = self.done.saturating_add(self.per_slice).min(self.total);
        for round in self.done..end {
            self.checksum = (self.checksum ^ round).wrapping_mul(0x0100_0000_01b3).rotate_left(17);
        }
        self.done = end;
    }
}

pub struct DeferredSlices;

impl DeferringContract for DeferredSlices {
    fn init(input: MessageInput<'_>) -> MaybeDeferred<MessageOutput> {
        let Ok(deploy) = input.deploy() else {
            return MessageOutput::failure(INVALID_INIT).into();
        };
        let mut state = vec![0; STATE_BYTES];
        if !input.state.is_empty()
            || set_owner_key(&mut state, OWNER_KEY_OFFSET, deploy.owner_id()).is_err()
        {
            return MessageOutput::failure(INVALID_INIT).into();
        }
        MessageOutput::success(StateUpdate::FullReplace(state)).into()
    }

    fn process_message(input: MessageInput<'_>) -> MaybeDeferred<MessageOutput> {
        let Some(work) = Work::load(input.state) else {
            return MessageOutput::failure(INVALID_STATE).into();
        };
        let result = match input.message {
            // The node admits an external message only with the owner's signature.
            CanonicalMessage::External(message) => {
                owner_call(work, &input, message.method_id, message.body)
            }
            CanonicalMessage::Internal(message) => own_message(work, &input, message),
        };
        result.unwrap_or_else(|status| MessageOutput::failure(status).into())
    }
}

fn owner_call(
    mut work: Work,
    input: &MessageInput<'_>,
    method_id: u64,
    body: &[u8],
) -> Result<MaybeDeferred<MessageOutput>, u32> {
    let mut words = body.chunks(8).map(|word| word.try_into().map(u64::from_le_bytes));
    let arguments = (words.next(), words.next(), words.next());
    match (method_id, arguments) {
        (START_METHOD_ID, (Some(Ok(total)), Some(Ok(per_slice)), None)) if per_slice != 0 => {
            if work.waiting {
                return Err(BUSY);
            }
            work = Work { total, per_slice, done: 0, checksum: 0, ..work };
        }
        (RESUME_METHOD_ID, (Some(Ok(per_slice)), None, None)) if per_slice != 0 => {
            if work.waiting {
                return Err(BUSY);
            }
            if work.done == work.total {
                return Err(NOTHING_TO_RESUME);
            }
            work.per_slice = per_slice;
        }
        _ => return Err(INVALID_INPUT),
    }
    Ok(work.go_on(input))
}

fn own_message(
    mut work: Work,
    input: &MessageInput<'_>,
    message: InternalMessage<'_>,
) -> Result<MaybeDeferred<MessageOutput>, u32> {
    match (message.method_id, message.callback) {
        // Only the account itself sends a message with this mark.
        (RUN_METHOD_ID, None) if message.is_deferred() => {
            work.run_slice();
            Ok(work.go_on(input))
        }
        // The callback of a slice: a failed one has left the mark set and sent no
        // next slice, a successful one has already stored the right mark.
        (RESULT_METHOD_ID, Some(callback)) => {
            if callback.status_code != 0 {
                work.waiting = false;
            }
            Ok(work.store().into())
        }
        _ => Err(INVALID_INPUT),
    }
}

avm_contract_sdk::export_deferring_contract!(DeferredSlices, arena_bytes = 65_536);
