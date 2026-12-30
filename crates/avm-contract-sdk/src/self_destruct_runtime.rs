//! Arena dispatch for the optional self-destruct entrypoint.

use super::live_range;
use super::Dispatch;
use super::GuestArena;
use crate::decode_message_input;
use crate::output::{message_output_len_for, write_message_output, OutputWriter};
use crate::self_destruct::{encode_self_destruct_output, SELF_DESTRUCT_OUTPUT_LEN};
use crate::{SelfDestructContract, SelfDestructOutput};

#[doc(hidden)]
pub fn dispatch_self_destruct_message<T: SelfDestructContract, const N: usize>(
    arena: &GuestArena<N>,
    input_ptr: u32,
    input_len: u32,
) -> u64 {
    let Some(_dispatch) = Dispatch::enter() else {
        return 0;
    };
    let (output, length) = {
        let mut state = arena.lock();
        let Some(bytes) = live_range(&mut state, input_ptr, input_len) else {
            return 0;
        };
        let Ok(input) = decode_message_input(bytes) else {
            return 0;
        };
        if input.message.is_deploy() {
            return 0;
        }
        let output = T::process_self_destruct_message(input);
        let length = match &output {
            SelfDestructOutput::Message(output) => {
                let Ok(length) = message_output_len_for(&input, false, output) else {
                    return 0;
                };
                length
            }
            SelfDestructOutput::SelfDestruct { .. } => SELF_DESTRUCT_OUTPUT_LEN,
        };
        (output, length)
    };
    arena.write_output(length, |writer| match &output {
        SelfDestructOutput::Message(output) => write_message_output(writer, output),
        SelfDestructOutput::SelfDestruct { beneficiary } => {
            writer.write(&encode_self_destruct_output(*beneficiary))
        }
    })
}
