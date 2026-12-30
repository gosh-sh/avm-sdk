//! The entrypoint dispatch of the contracts that defer messages to themselves:
//! the ordinary dispatch with an output that may carry a deferred message.

use super::live_range;
use super::Dispatch;
use super::GuestArena;
use crate::deferred::deferring_batch_output_len_for;
use crate::deferred::deferring_message_output_len_for;
use crate::deferred::write_deferring_batch_output;
use crate::deferred::write_deferring_message_output;
use crate::input::decode_batch_input;
use crate::input::decode_message_input;
use crate::DeferringBatchContract;
use crate::DeferringContract;

#[doc(hidden)]
pub fn dispatch_deferring_init<T: DeferringContract, const N: usize>(
    arena: &GuestArena<N>,
    input_ptr: u32,
    input_len: u32,
) -> u64 {
    dispatch::<T, N>(arena, input_ptr, input_len, true)
}

#[doc(hidden)]
pub fn dispatch_deferring_message<T: DeferringContract, const N: usize>(
    arena: &GuestArena<N>,
    input_ptr: u32,
    input_len: u32,
) -> u64 {
    dispatch::<T, N>(arena, input_ptr, input_len, false)
}

fn dispatch<T: DeferringContract, const N: usize>(
    arena: &GuestArena<N>,
    input_ptr: u32,
    input_len: u32,
    is_init: bool,
) -> u64 {
    let Some(_dispatch) = Dispatch::enter() else {
        return 0;
    };
    let (output, output_len) = {
        let mut state = arena.lock();
        let Some(input_bytes) = live_range(&mut state, input_ptr, input_len) else {
            return 0;
        };
        let Ok(input) = decode_message_input(input_bytes) else {
            return 0;
        };
        if input.message.is_deploy() != is_init {
            return 0;
        }
        let output = if is_init { T::init(input) } else { T::process_message(input) };
        let Ok(output_len) = deferring_message_output_len_for(&input, is_init, &output) else {
            return 0;
        };
        (output, output_len)
    };
    arena.write_output(output_len, |writer| write_deferring_message_output(writer, &output))
}

#[doc(hidden)]
pub fn dispatch_deferring_batch<T: DeferringBatchContract, const N: usize>(
    arena: &GuestArena<N>,
    input_ptr: u32,
    input_len: u32,
) -> u64 {
    let Some(_dispatch) = Dispatch::enter() else {
        return 0;
    };
    let (output, output_len) = {
        let mut state = arena.lock();
        let Some(input_bytes) = live_range(&mut state, input_ptr, input_len) else {
            return 0;
        };
        let Ok(input) = decode_batch_input(input_bytes) else {
            return 0;
        };
        let output = T::process_batch(input);
        let Ok(output_len) = deferring_batch_output_len_for(&input, &output) else {
            return 0;
        };
        (output, output_len)
    };
    arena.write_output(output_len, |writer| write_deferring_batch_output(writer, &output))
}
