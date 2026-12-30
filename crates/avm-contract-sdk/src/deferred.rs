//! A message of a contract to itself that executes in a later block.
//!
//! An ordinary message of an account to itself may execute in the block that
//! sends it. A deferred one never does, and no later message to the account
//! overtakes it. A contract uses it for work that is too long for one call: one
//! slice per block.
//!
//! [`MessageOutput::defer_to_self`] and [`BatchOutput::defer_to_self`] add the
//! message and turn the output into a [`MaybeDeferred`], which has no such call:
//! an output carries one deferred message at most. The call takes no
//! destination: the message goes to the account that executes the input.
//!
//! ```
//! # use avm_contract_sdk::{DeferredMessage, MaybeDeferred, MessageInput, MessageOutput};
//! fn once(o: MessageOutput, i: MessageInput<'_>, m: DeferredMessage) -> MaybeDeferred<MessageOutput> {
//!     o.defer_to_self(&i, m, None)
//! }
//! ```
//!
//! A second one does not compile:
//!
//! ```compile_fail,E0599
//! # use avm_contract_sdk::{DeferredMessage, MaybeDeferred, MessageInput, MessageOutput};
//! fn twice(o: MessageOutput, i: MessageInput<'_>, m: DeferredMessage) -> MaybeDeferred<MessageOutput> {
//!     o.defer_to_self(&i, m.clone(), None).defer_to_self(&i, m, None)
//! }
//! ```
//!
//! One deferred message of an account waits at a time: an execution that sends
//! another one while the first still waits fails with
//! [`VM_DEFERRED_MESSAGE_WAITS`](crate::VM_DEFERRED_MESSAGE_WAITS). The execution
//! that receives the waiting one may send the next.

use alloc::vec::Vec;

use crate::input::INTERNAL_FLAG_DEFERRED;
#[cfg(any(target_arch = "wasm32", test))]
use crate::output::batch_output_len_for;
#[cfg(any(target_arch = "wasm32", test))]
use crate::output::checked_len;
#[cfg(any(target_arch = "wasm32", test))]
use crate::output::message_output_len_for;
use crate::output::validate_batch_shape;
use crate::output::validate_message_shape;
use crate::output::write_batch_output;
use crate::output::write_message_output;
use crate::output::OutputWriter;
use crate::AccountAddress;
use crate::AvmAmount;
use crate::BatchInput;
use crate::BatchOutput;
use crate::CallbackIntent;
use crate::CurrencyAmount;
use crate::EncodeError;
use crate::InternalMessage;
use crate::MessageInput;
use crate::MessageOutput;
use crate::OutboundIntent;

/// `MessageOutput.flags` bit 5, `has_deferred_outbound`; the flags follow the
/// magic and the status code.
const MESSAGE_FLAG: u8 = 1 << 5;
const MESSAGE_FLAGS_AT: usize = 8;
/// `BatchOutput.flags` bit 1, `has_deferred_outbound`; the flags follow the magic
/// and the kind of the state update.
const BATCH_FLAG: u8 = 1 << 1;
const BATCH_FLAGS_AT: usize = 5;

/// An [`OutboundIntent`] without the fields that the SDK fills in: a deferred
/// message goes to the executing account.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeferredMessage {
    pub fuel_fee_shells: AvmAmount,
    pub extra: Vec<CurrencyAmount>,
    pub method_id: u64,
    pub body: Vec<u8>,
}

/// An output that names one of its outbound messages as deferred, or none:
/// `output.into()`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MaybeDeferred<O> {
    output: O,
    deferred_outbound_index: Option<u32>,
}

impl<O> MaybeDeferred<O> {
    pub const fn output(&self) -> &O {
        &self.output
    }

    pub const fn deferred_outbound_index(&self) -> Option<u32> {
        self.deferred_outbound_index
    }
}

impl<O> From<O> for MaybeDeferred<O> {
    fn from(output: O) -> Self {
        Self { output, deferred_outbound_index: None }
    }
}

impl MessageOutput {
    /// Adds `message` to the executing account as the last outbound message and
    /// marks it as deferred. `callback_handler` is the method that receives its
    /// result, also when its execution fails; `init` cannot request one.
    pub fn defer_to_self(
        mut self,
        input: &MessageInput<'_>,
        message: DeferredMessage,
        callback_handler: Option<u64>,
    ) -> MaybeDeferred<Self> {
        let outbound_index = push(&mut self.outbound_intents, 0, input.destination, message);
        if let Some(handler_method_id) = callback_handler {
            self.callback_intents.push(CallbackIntent { outbound_index, handler_method_id });
        }
        MaybeDeferred { output: self, deferred_outbound_index: Some(outbound_index) }
    }
}

impl BatchOutput {
    /// Adds `message` to the executing account as the last outbound message and
    /// marks it as deferred. `input_index` names the successful input of the batch
    /// that sends it.
    pub fn defer_to_self(
        mut self,
        input: &BatchInput<'_>,
        input_index: u32,
        message: DeferredMessage,
    ) -> MaybeDeferred<Self> {
        let index = push(&mut self.outbound_intents, input_index, input.destination, message);
        MaybeDeferred { output: self, deferred_outbound_index: Some(index) }
    }
}

fn push(
    intents: &mut Vec<OutboundIntent>,
    input_index: u32,
    destination: AccountAddress,
    message: DeferredMessage,
) -> u32 {
    // The encoder refuses an output with more messages than `u32` counts.
    let index = u32::try_from(intents.len()).unwrap_or(u32::MAX);
    let DeferredMessage { fuel_fee_shells, extra, method_id, body } = message;
    intents.push(OutboundIntent {
        input_index,
        destination,
        fuel_fee_shells,
        extra,
        method_id,
        body,
    });
    index
}

impl InternalMessage<'_> {
    /// This message is a deferred message of the account to itself.
    pub const fn is_deferred(self) -> bool {
        self.flags & INTERNAL_FLAG_DEFERRED != 0
    }
}

/// The entrypoints of a contract that defers messages to itself, used by
/// [`export_deferring_contract!`](crate::export_deferring_contract).
pub trait DeferringContract {
    fn init(input: MessageInput<'_>) -> MaybeDeferred<MessageOutput>;

    fn process_message(input: MessageInput<'_>) -> MaybeDeferred<MessageOutput>;
}

/// The AccountBatch entrypoint of a contract that defers messages to itself,
/// used by [`export_deferring_batch_contract!`](crate::export_deferring_batch_contract).
pub trait DeferringBatchContract: DeferringContract {
    fn process_batch(input: BatchInput<'_>) -> MaybeDeferred<BatchOutput>;
}

/// Exports the AVM guest surface of a [`DeferringContract`]: the exports of
/// [`export_message_contract!`](crate::export_message_contract).
#[macro_export]
macro_rules! export_deferring_contract {
    ($contract:ty) => {
        $crate::export_deferring_contract!(
            $contract,
            arena_bytes = $crate::DEFAULT_GUEST_ARENA_BYTES
        );
    };
    ($contract:ty, arena_bytes = $arena_bytes:expr) => {
        $crate::export_message_contract!(
            @exports $contract, $arena_bytes, dispatch_deferring_init, dispatch_deferring_message
        );

        // The exports exist only on WASM; native builds keep the entrypoints in use.
        #[cfg(not(target_arch = "wasm32"))]
        const _: [for<'a> fn(
            $crate::MessageInput<'a>,
        ) -> $crate::MaybeDeferred<$crate::MessageOutput>; 2] = [
            <$contract as $crate::DeferringContract>::init,
            <$contract as $crate::DeferringContract>::process_message,
        ];
    };
}

/// Exports the AVM guest surface of a [`DeferringBatchContract`]: the exports of
/// [`export_batch_contract!`](crate::export_batch_contract).
#[macro_export]
macro_rules! export_deferring_batch_contract {
    ($contract:ty) => {
        $crate::export_deferring_batch_contract!(
            $contract,
            arena_bytes = $crate::DEFAULT_GUEST_ARENA_BYTES
        );
    };
    ($contract:ty, arena_bytes = $arena_bytes:expr) => {
        $crate::export_deferring_contract!($contract, arena_bytes = $arena_bytes);
        $crate::export_batch_contract!(@exports $contract, $arena_bytes, dispatch_deferring_batch);

        #[cfg(not(target_arch = "wasm32"))]
        const _: for<'a> fn($crate::BatchInput<'a>) -> $crate::MaybeDeferred<$crate::BatchOutput> =
            <$contract as $crate::DeferringBatchContract>::process_batch;
    };
}

/// [`encode_message_output`](crate::encode_message_output) of an output that may
/// carry a deferred message.
pub fn encode_deferring_message_output(
    output: &MaybeDeferred<MessageOutput>,
) -> Result<Vec<u8>, EncodeError> {
    validate_message_shape(&output.output, None)?;
    let mut bytes = Vec::new();
    write_deferring_message_output(&mut bytes, output)?;
    Ok(bytes)
}

/// [`encode_batch_output`](crate::encode_batch_output) of an output that may carry
/// a deferred message.
pub fn encode_deferring_batch_output(
    output: &MaybeDeferred<BatchOutput>,
) -> Result<Vec<u8>, EncodeError> {
    validate_batch_shape(&output.output, None)?;
    let mut bytes = Vec::new();
    write_deferring_batch_output(&mut bytes, output)?;
    Ok(bytes)
}

#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn deferring_message_output_len_for(
    input: &MessageInput<'_>,
    is_init: bool,
    output: &MaybeDeferred<MessageOutput>,
) -> Result<usize, EncodeError> {
    let len = message_output_len_for(input, is_init, &output.output)?;
    checked_len(&[len, output.field_len()])
}

#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn deferring_batch_output_len_for(
    input: &BatchInput<'_>,
    output: &MaybeDeferred<BatchOutput>,
) -> Result<usize, EncodeError> {
    let len = batch_output_len_for(input, &output.output)?;
    checked_len(&[len, output.field_len()])
}

pub(crate) fn write_deferring_message_output(
    bytes: &mut impl OutputWriter,
    output: &MaybeDeferred<MessageOutput>,
) -> Result<(), EncodeError> {
    let Some(index) = output.deferred_outbound_index else {
        return write_message_output(bytes, &output.output);
    };
    let mut writer = DeferredWriter {
        bytes,
        position: 0,
        flags_at: MESSAGE_FLAGS_AT,
        flag: MESSAGE_FLAG,
        #[cfg(feature = "event-rings")]
        reads_at: crate::output::message_output_len(&output.output)?
            - crate::output::event_reads_len(&output.output.outbound_event_reads)?,
        index: Some(index),
    };
    write_message_output(&mut writer, &output.output)?;
    writer.write_index()
}

pub(crate) fn write_deferring_batch_output(
    bytes: &mut impl OutputWriter,
    output: &MaybeDeferred<BatchOutput>,
) -> Result<(), EncodeError> {
    let Some(index) = output.deferred_outbound_index else {
        return write_batch_output(bytes, &output.output);
    };
    let mut writer = DeferredWriter {
        bytes,
        position: 0,
        flags_at: BATCH_FLAGS_AT,
        flag: BATCH_FLAG,
        #[cfg(feature = "event-rings")]
        reads_at: crate::output::batch_output_len(&output.output)?
            - crate::output::event_reads_len(&output.output.outbound_event_reads)?,
        index: Some(index),
    };
    write_batch_output(&mut writer, &output.output)?;
    writer.write_index()
}

impl<O> MaybeDeferred<O> {
    #[cfg(any(target_arch = "wasm32", test))]
    const fn field_len(&self) -> usize {
        if self.deferred_outbound_index.is_some() {
            4
        } else {
            0
        }
    }
}

/// Passes an ordinary output on with `flag` set in its flags byte and with
/// `deferred_outbound_index` before its `OutboundEventReads`, or at its end
/// without them. The payload is not copied.
struct DeferredWriter<'a, W> {
    bytes: &'a mut W,
    position: usize,
    flags_at: usize,
    flag: u8,
    #[cfg(feature = "event-rings")]
    reads_at: usize,
    index: Option<u32>,
}

impl<W: OutputWriter> DeferredWriter<'_, W> {
    fn write_index(&mut self) -> Result<(), EncodeError> {
        match self.index.take() {
            Some(index) => self.bytes.write(&index.to_le_bytes()),
            None => Ok(()),
        }
    }
}

impl<W: OutputWriter> OutputWriter for DeferredWriter<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> Result<(), EncodeError> {
        #[cfg(feature = "event-rings")]
        if self.position == self.reads_at {
            self.write_index()?;
        }
        let flags = self.flags_at.checked_sub(self.position);
        self.position =
            self.position.checked_add(bytes.len()).ok_or(EncodeError::LengthOverflow)?;
        if let Some((before, [flags, after @ ..])) = flags.and_then(|at| bytes.split_at_checked(at))
        {
            self.bytes.write(before)?;
            self.bytes.write(&[*flags | self.flag])?;
            return self.bytes.write(after);
        }
        self.bytes.write(bytes)
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;
    use crate::decode_batch_input;
    use crate::decode_message_input;
    use crate::StateUpdate;

    const SELF: AccountAddress = AccountAddress { dapp_id: [3; 32], account_id: [4; 32] };

    fn internal(flags: u8, source: AccountAddress) -> Vec<u8> {
        let mut bytes = vec![0; 176];
        bytes[1] = flags;
        bytes[8] = 1;
        bytes[48..80].copy_from_slice(&source.dapp_id);
        bytes[80..112].copy_from_slice(&source.account_id);
        bytes[112..144].copy_from_slice(&SELF.dapp_id);
        bytes[144..176].copy_from_slice(&SELF.account_id);
        bytes
    }

    fn message_input(message: &[u8], source: AccountAddress) -> Vec<u8> {
        let mut bytes = b"ACMI".to_vec();
        bytes.extend_from_slice(&[0; 48 + 8]);
        bytes.extend_from_slice(&source.dapp_id);
        bytes.extend_from_slice(&source.account_id);
        bytes.extend_from_slice(&[0; 32]);
        bytes.extend_from_slice(&SELF.dapp_id);
        bytes.extend_from_slice(&SELF.account_id);
        bytes.extend_from_slice(&[5; 32]);
        bytes.extend_from_slice(&[0; 8 + 2 + 4]);
        bytes.extend_from_slice(&u32::try_from(message.len()).unwrap().to_le_bytes());
        bytes.extend_from_slice(message);
        bytes.extend_from_slice(&[0; 4]);
        bytes
    }

    fn batch_input(message: &[u8]) -> Vec<u8> {
        let mut bytes = b"ACBI".to_vec();
        bytes.extend_from_slice(&[0; 48]);
        bytes.extend_from_slice(&SELF.dapp_id);
        bytes.extend_from_slice(&SELF.account_id);
        bytes.extend_from_slice(&[5; 32]);
        bytes.extend_from_slice(&[0; 8 + 2 + 4]);
        bytes.extend_from_slice(&1_u32.to_le_bytes());
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        bytes.extend_from_slice(&u32::try_from(message.len()).unwrap().to_le_bytes());
        bytes.extend_from_slice(message);
        bytes.extend_from_slice(&[0; 4]);
        bytes
    }

    fn message() -> DeferredMessage {
        DeferredMessage { fuel_fee_shells: 7, extra: Vec::new(), method_id: 9, body: vec![1, 2] }
    }

    /// The guest entrypoints reserve this length before they write the output.
    #[test]
    fn the_length_for_the_guest_arena_is_the_length_of_the_output() {
        let caller = AccountAddress { dapp_id: [1; 32], account_id: [2; 32] };
        for (flags, is_init, handler) in [(0, false, Some(5)), (0, false, None), (2, true, None)] {
            let bytes = message_input(&internal(flags, caller), caller);
            let input = decode_message_input(&bytes).unwrap();
            let output = MessageOutput::success(StateUpdate::FullReplace(vec![1; 9]));
            let plain = MaybeDeferred::from(output.clone());
            let deferred = output.defer_to_self(&input, message(), handler);
            for output in [plain, deferred] {
                let len = deferring_message_output_len_for(&input, is_init, &output).unwrap();
                assert_eq!(encode_deferring_message_output(&output).unwrap().len(), len);
            }
        }
        let bytes = batch_input(&internal(0, caller));
        let input = decode_batch_input(&bytes).unwrap();
        let output = BatchOutput {
            state_update: StateUpdate::FullReplace(vec![1; 9]),
            status_codes: vec![0],
            outbound_intents: Vec::new(),
            event_intents: Vec::new(),
            #[cfg(feature = "event-rings")]
            outbound_event_reads: Vec::new(),
        };
        let plain = MaybeDeferred::from(output.clone());
        let deferred = output.defer_to_self(&input, 0, message());
        for output in [plain, deferred] {
            let len = deferring_batch_output_len_for(&input, &output).unwrap();
            assert_eq!(encode_deferring_batch_output(&output).unwrap().len(), len);
        }
    }

    #[test]
    fn effects_of_a_failed_input_and_a_callback_of_init_are_refused() {
        let caller = AccountAddress { dapp_id: [1; 32], account_id: [2; 32] };
        let bytes = message_input(&internal(2, caller), caller);
        let input = decode_message_input(&bytes).unwrap();
        let output = MessageOutput::success(StateUpdate::FullReplace(Vec::new()));
        let output = output.defer_to_self(&input, message(), Some(5));
        assert_eq!(
            deferring_message_output_len_for(&input, true, &output),
            Err(EncodeError::InvalidCallback)
        );
        let bytes = batch_input(&internal(0, caller));
        let input = decode_batch_input(&bytes).unwrap();
        let output = BatchOutput {
            state_update: StateUpdate::FullReplace(Vec::new()),
            status_codes: vec![1000],
            outbound_intents: Vec::new(),
            event_intents: Vec::new(),
            #[cfg(feature = "event-rings")]
            outbound_event_reads: Vec::new(),
        };
        let output = output.defer_to_self(&input, 0, message());
        assert_eq!(deferring_batch_output_len_for(&input, &output), Err(EncodeError::InvalidIndex));
    }
}
