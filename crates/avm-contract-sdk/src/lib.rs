#![no_std]
#![deny(unsafe_code)]

//! Guest-side runtime and canonical byte codecs for AVM core-WASM contracts.
//!
//! Optional crypto helpers use the matching AVM runtime. The export macros install the
//! required AVM entrypoints over a bounded arena in the module's own linear
//! memory. Small live input/output allocations use a 4 KiB static region;
//! larger ones take heap memory on demand. The standard library supplies only
//! the arena lock.

extern crate alloc;
extern crate std;

pub mod crypto;
mod input;
mod output;
mod owner_key;
#[cfg(target_arch = "wasm32")]
mod runtime;

pub use input::{
    decode_batch_input, decode_message_input, BatchInput, BatchMessageIter, CallbackHeader, Caller,
    CanonicalMessage, CurrencyAmountIter, CurrencyAmounts, DecodeError, DeployInput,
    ExternalMessage, InternalEventReadRequest, InternalEventReadRequestIter,
    InternalEventReadRequests, InternalMessage, MessageInput,
};
#[cfg(feature = "event-rings")]
pub use input::{
    decode_event_fields, decode_internal_event_results, InternalEventReadResult, ReadableEvent,
};
#[cfg(feature = "system-mint")]
pub use output::encode_mint_output;
#[cfg(feature = "event-rings")]
pub use output::EventReadEntry;
pub use output::{
    encode_batch_output, encode_event_fields, encode_message_output, BatchOutput, CallbackIntent,
    CodeUpgradeIntent, EncodeError, EventField, EventIntent, EventKind, EventValue, MessageOutput,
    OutboundIntent, StatePatch, StateUpdate,
};
pub use owner_key::{owner_key, set_owner_key, OWNER_KEY_BYTES};
#[cfg(all(target_arch = "wasm32", feature = "system-mint"))]
#[doc(hidden)]
pub use runtime::dispatch_mint_message;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub use runtime::{dispatch_batch, dispatch_init, dispatch_message, GuestArena};

pub type DappId = [u8; 32];
pub type AccountId = [u8; 32];
pub type SelectedCodeId = [u8; 32];
pub type CodeHash = [u8; 32];
pub type AvmAmount = u128;

/// The VM-reserved method identifier for an account-local code upgrade.
pub const CODE_UPGRADE_METHOD_ID: u64 = 0xc2c6_c51b_c610_249d;

/// Arena capacity supplied by the contract builder from project measurements.
/// A WASM export macro without an explicit capacity requires this build input.
pub const DEFAULT_GUEST_ARENA_BYTES: usize = arena_build_input();

const fn arena_build_input() -> usize {
    let Some(value) = option_env!("AVM_GUEST_ARENA_BYTES") else {
        return 0;
    };
    let bytes = value.as_bytes();
    let (mut result, mut index) = (0_usize, 0);
    while index < bytes.len() {
        assert!(bytes[index] >= b'0' && bytes[index] <= b'9', "invalid arena build input");
        result = match result.checked_mul(10) {
            Some(value) => value,
            None => panic!("arena build input overflow"),
        };
        result = match result.checked_add((bytes[index] - b'0') as usize) {
            Some(value) => value,
            None => panic!("arena build input overflow"),
        };
        index += 1;
    }
    result
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AccountAddress {
    pub dapp_id: DappId,
    pub account_id: AccountId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CurrencyAmount {
    pub currency_id: u32,
    pub amount: AvmAmount,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExecutionContext {
    pub block_lt: u64,
    pub block_time: u32,
    pub block_seq_no: u32,
    pub block_rand: [u8; 32],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum StateOutputMode {
    FullReplace = 0,
    DataPatchList = 1,
}

/// High-level contract entrypoints used by [`export_message_contract!`].
pub trait Contract {
    fn init(input: MessageInput<'_>) -> MessageOutput;

    fn process_message(input: MessageInput<'_>) -> MessageOutput;
}

/// AccountBatch fast path used by [`export_batch_contract!`].
pub trait BatchContract: Contract {
    fn process_batch(input: BatchInput<'_>) -> BatchOutput;
}

/// A system minter: `process_message` also returns
/// the currencies it mints, which the host accepts only from an account and
/// code that the network config designates. `init` never mints. The exported
/// `process_message` of [`export_mint_contract`] calls `process_mint_message`.
/// The SDK feature `system-mint` compiles it; an ordinary contract leaves the
/// feature off and builds without the mint surface.
#[cfg(feature = "system-mint")]
pub trait MintContract: Contract {
    fn process_mint_message(
        input: MessageInput<'_>,
    ) -> (MessageOutput, alloc::vec::Vec<CurrencyAmount>);
}

/// Exports the AVM guest surface of a [`MintContract`]: the surface of
/// [`export_message_contract`] whose `process_message` may return a mint
/// intent.
#[cfg(feature = "system-mint")]
#[macro_export]
macro_rules! export_mint_contract {
    ($contract:ty) => {
        $crate::export_mint_contract!($contract, arena_bytes = $crate::DEFAULT_GUEST_ARENA_BYTES);
    };
    ($contract:ty, arena_bytes = $arena_bytes:expr) => {
        $crate::export_message_contract!(@exports $contract, $arena_bytes, dispatch_mint_message);

        // The exports exist only on WASM; native builds keep the entrypoints in use.
        #[cfg(not(target_arch = "wasm32"))]
        const _: for<'a> fn($crate::MessageInput<'a>) -> $crate::MessageOutput =
            <$contract as $crate::Contract>::init;
        #[cfg(not(target_arch = "wasm32"))]
        const _: fn() = || {
            let _ = <$contract as $crate::MintContract>::process_mint_message;
        };
    };
}

/// Exports the exact MessageIsolated AVM guest surface.
///
/// The optional `arena_bytes = ...` form selects the bounded input/output arena
/// capacity. The linker-owned `memory` export is installed by
/// `avm-contract-build`.
#[macro_export]
macro_rules! export_message_contract {
    ($contract:ty) => {
        $crate::export_message_contract!(
            $contract,
            arena_bytes = $crate::DEFAULT_GUEST_ARENA_BYTES
        );
    };
    ($contract:ty, arena_bytes = $arena_bytes:expr) => {
        $crate::export_message_contract!(@exports $contract, $arena_bytes, dispatch_message);

        // The exports exist only on WASM; native builds keep the entrypoints in use.
        #[cfg(not(target_arch = "wasm32"))]
        const _: [for<'a> fn($crate::MessageInput<'a>) -> $crate::MessageOutput; 2] =
            [<$contract as $crate::Contract>::init, <$contract as $crate::Contract>::process_message];
    };
    (@exports $contract:ty, $arena_bytes:expr, $dispatch:ident) => {
        $crate::export_message_contract!(@exports $contract, $arena_bytes, dispatch_init, $dispatch);
    };
    // The guest exports. `init` calls `$init`. `process_message` calls `$dispatch`: `dispatch_message`,
    // or `dispatch_mint_message` for `export_mint_contract!`.
    (@exports $contract:ty, $arena_bytes:expr, $init:ident, $dispatch:ident) => {
        #[cfg(target_arch = "wasm32")]
        const _: () = assert!($arena_bytes > 0 && $arena_bytes <= u32::MAX as usize,
            "arena capacity is missing; measure contract tests, set build.arena_bytes or the macro arena_bytes parameter");
        #[cfg(target_arch = "wasm32")]
        #[no_mangle]
        pub extern "C" fn __avm_guest_arena_bytes() -> u32 { $arena_bytes as u32 }
        #[cfg(target_arch = "wasm32")]
        static __AVM_GUEST_ARENA: $crate::GuestArena<{ $arena_bytes }> = $crate::GuestArena::new();

        #[cfg(target_arch = "wasm32")]
        #[no_mangle]
        pub extern "C" fn avm_guest_alloc(len: u32) -> u32 {
            __AVM_GUEST_ARENA.allocate(len)
        }

        #[cfg(target_arch = "wasm32")]
        #[no_mangle]
        pub extern "C" fn avm_guest_free(ptr: u32, len: u32) {
            assert!(__AVM_GUEST_ARENA.free(ptr, len));
        }

        #[cfg(target_arch = "wasm32")]
        #[no_mangle]
        pub extern "C" fn init(input_ptr: u32, input_len: u32) -> u64 {
            $crate::$init::<$contract, { $arena_bytes }>(
                &__AVM_GUEST_ARENA,
                input_ptr,
                input_len,
            )
        }

        #[cfg(target_arch = "wasm32")]
        #[no_mangle]
        pub extern "C" fn process_message(input_ptr: u32, input_len: u32) -> u64 {
            $crate::$dispatch::<$contract, { $arena_bytes }>(
                &__AVM_GUEST_ARENA,
                input_ptr,
                input_len,
            )
        }
    };
}

/// Exports the exact AccountBatch AVM guest surface, including the mandatory
/// isolated fallback.
#[macro_export]
macro_rules! export_batch_contract {
    ($contract:ty) => {
        $crate::export_batch_contract!($contract, arena_bytes = $crate::DEFAULT_GUEST_ARENA_BYTES);
    };
    ($contract:ty, arena_bytes = $arena_bytes:expr) => {
        $crate::export_message_contract!($contract, arena_bytes = $arena_bytes);
        $crate::export_batch_contract!(@exports $contract, $arena_bytes, dispatch_batch);

        #[cfg(not(target_arch = "wasm32"))]
        const _: for<'a> fn($crate::BatchInput<'a>) -> $crate::BatchOutput =
            <$contract as $crate::BatchContract>::process_batch;
    };
    (@exports $contract:ty, $arena_bytes:expr, $dispatch:ident) => {
        #[cfg(target_arch = "wasm32")]
        #[no_mangle]
        pub extern "C" fn process_batch(input_ptr: u32, input_len: u32) -> u64 {
            $crate::$dispatch::<$contract, { $arena_bytes }>(
                &__AVM_GUEST_ARENA,
                input_ptr,
                input_len,
            )
        }
    };
}

// The burn surface (SDK examples/ecc-burner/README.md) follows every other item
// of this file, so a contract built without the feature `contract-burn`
// keeps its exact WASM.
#[cfg(feature = "contract-burn")]
pub use output::encode_burn_output;
#[cfg(all(target_arch = "wasm32", feature = "contract-burn"))]
#[doc(hidden)]
pub use runtime::dispatch_burn_message;

/// A contract that burns the ECC it holds: `process_message` also returns the
/// currencies it burns from its own balance; the host fails the call with
/// `VM_INSUFFICIENT_BALANCE` when a burn exceeds that balance. `init` never
/// burns. The exported `process_message` of [`export_burn_contract`] calls
/// `process_burn_message`. The SDK feature `contract-burn` compiles it.
#[cfg(feature = "contract-burn")]
pub trait BurnContract: Contract {
    fn process_burn_message(
        input: MessageInput<'_>,
    ) -> (MessageOutput, alloc::vec::Vec<CurrencyAmount>);
}

/// Exports the AVM guest surface of a [`BurnContract`]: the surface of
/// [`export_message_contract`] whose `process_message` may return a burn
/// intent.
#[cfg(feature = "contract-burn")]
#[macro_export]
macro_rules! export_burn_contract {
    ($contract:ty) => {
        $crate::export_burn_contract!($contract, arena_bytes = $crate::DEFAULT_GUEST_ARENA_BYTES);
    };
    ($contract:ty, arena_bytes = $arena_bytes:expr) => {
        $crate::export_message_contract!(@exports $contract, $arena_bytes, dispatch_burn_message);

        // The exports exist only on WASM; native builds keep the entrypoints in use.
        #[cfg(not(target_arch = "wasm32"))]
        const _: for<'a> fn($crate::MessageInput<'a>) -> $crate::MessageOutput =
            <$contract as $crate::Contract>::init;
        #[cfg(not(target_arch = "wasm32"))]
        const _: fn() = || {
            let _ = <$contract as $crate::BurnContract>::process_burn_message;
        };
    };
}

#[cfg(feature = "mint-burn")]
pub use output::encode_mint_burn_output;
#[cfg(all(target_arch = "wasm32", feature = "mint-burn"))]
#[doc(hidden)]
pub use runtime::dispatch_mint_burn_message;

/// A contract that may mint and burn currency in a single message output.
///
/// The returned tuple contains the response, the amounts to mint and the
/// amounts to burn. Either list may be empty. The runtime checks the mint
/// designation before crediting mint and debiting burn. `Contract::init`
/// returns an ordinary message output with neither intent.
#[cfg(feature = "mint-burn")]
pub trait MintBurnContract: Contract {
    fn process_mint_burn_message(
        input: MessageInput<'_>,
    ) -> (MessageOutput, alloc::vec::Vec<CurrencyAmount>, alloc::vec::Vec<CurrencyAmount>);
}

/// Exports one AVM message entrypoint for a [`MintBurnContract`].
///
/// Enable `mint-burn` and use this macro once.
/// The optional `arena_bytes = ...` form selects the bounded guest arena.
#[cfg(feature = "mint-burn")]
#[macro_export]
macro_rules! export_mint_burn_contract {
    ($contract:ty) => {
        $crate::export_mint_burn_contract!($contract, arena_bytes = $crate::DEFAULT_GUEST_ARENA_BYTES);
    };
    ($contract:ty, arena_bytes = $arena_bytes:expr) => {
        $crate::export_message_contract!(@exports $contract, $arena_bytes, dispatch_mint_burn_message);

        #[cfg(not(target_arch = "wasm32"))]
        const _: for<'a> fn($crate::MessageInput<'a>) -> $crate::MessageOutput =
            <$contract as $crate::Contract>::init;
        #[cfg(not(target_arch = "wasm32"))]
        const _: fn() = || {
            let _ = <$contract as $crate::MintBurnContract>::process_mint_burn_message;
        };
    };
}

// The deferred self-messages follow every other item of this file, so a contract
// built without the feature `deferred-self` keeps its exact WASM.
#[cfg(feature = "deferred-self")]
mod deferred;
#[cfg(feature = "deferred-self")]
pub use deferred::encode_deferring_batch_output;
#[cfg(feature = "deferred-self")]
pub use deferred::encode_deferring_message_output;
#[cfg(feature = "deferred-self")]
pub use deferred::DeferredMessage;
#[cfg(feature = "deferred-self")]
pub use deferred::DeferringBatchContract;
#[cfg(feature = "deferred-self")]
pub use deferred::DeferringContract;
#[cfg(feature = "deferred-self")]
pub use deferred::MaybeDeferred;
#[cfg(all(target_arch = "wasm32", feature = "deferred-self"))]
#[doc(hidden)]
pub use runtime::deferred::dispatch_deferring_batch;
#[cfg(all(target_arch = "wasm32", feature = "deferred-self"))]
#[doc(hidden)]
pub use runtime::deferred::dispatch_deferring_init;
#[cfg(all(target_arch = "wasm32", feature = "deferred-self"))]
#[doc(hidden)]
pub use runtime::deferred::dispatch_deferring_message;

/// The status of an execution that sends a deferred message to its own account
/// while another one of the account still waits. Nothing of it commits; the
/// sender of its input receives the status in the callback that it requested.
pub const VM_DEFERRED_MESSAGE_WAITS: u32 = 66;

#[cfg(feature = "self-destruct")]
mod self_destruct;
#[cfg(all(feature = "self-destruct", target_arch = "wasm32"))]
#[doc(hidden)]
pub use runtime::dispatch_self_destruct_message;
#[cfg(feature = "self-destruct")]
pub use self_destruct::{encode_self_destruct_output, SelfDestructContract, SelfDestructOutput};
