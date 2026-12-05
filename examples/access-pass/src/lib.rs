#![forbid(unsafe_code)]

//! A bounded, per-DApp permission table and a sample gated action. It never
//! routes, keeps as principal, or distributes tokens and never calls out.

use avm_contract_sdk::{
    AccountAddress, Caller, Contract, MessageInput, MessageOutput, StateUpdate,
};

#[allow(dead_code)]
mod abi {
    include!(env!("AVM_CONTRACT_BINDINGS"));
}
use abi::{errors as e, methods as m};

const HEADER: usize = 88;
const SLOT: usize = 80;
const CAPACITY: usize = 8;
const SIZE: usize = HEADER + SLOT * CAPACITY;
const MAX_TTL: u32 = 7 * 24 * 60 * 60;
// Bit masks: 1 = submit an update, 2 = archive a record.
const ALL: u8 = 3;

struct AccessPass;

impl Contract for AccessPass {
    fn init(input: MessageInput<'_>) -> MessageOutput {
        let Ok(deploy) = input.deploy() else {
            return MessageOutput::failure(e::INVALID_INPUT);
        };
        let owner = deploy.owner_id();
        if owner == [0; 32] || !deploy.init_data().is_empty() {
            return MessageOutput::failure(e::INVALID_INPUT);
        }
        let mut state = vec![0; SIZE];
        state[..32].copy_from_slice(&owner);
        MessageOutput::success(StateUpdate::FullReplace(state))
    }

    fn process_message(input: MessageInput<'_>) -> MessageOutput {
        if input.message.is_callback() {
            return MessageOutput::failure(e::INTERNAL_REQUIRED);
        }
        if !input.message.extra().is_empty() {
            return MessageOutput::failure(e::VALUE_NOT_ALLOWED);
        }
        let mut state = input.state.to_vec();
        let transition = dispatch(
            &mut state,
            input.caller,
            input.message.method_id(),
            input.message.body(),
            input.context.block_time,
        );
        match transition {
            Ok(()) => MessageOutput::success(StateUpdate::FullReplace(state)),
            Err(code) => MessageOutput::failure(code),
        }
    }
}

fn u64le(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().expect("fixed layout"))
}
fn u32le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes.try_into().expect("fixed layout"))
}
fn valid_principal(address: &[u8]) -> bool {
    address.len() == 64 && address[..32] != [0; 32] && address[32..] != [0; 32]
}
fn full_address(address: AccountAddress) -> [u8; 64] {
    let mut result = [0; 64];
    result[..32].copy_from_slice(&address.dapp_id);
    result[32..].copy_from_slice(&address.account_id);
    result
}
fn slots(state: &[u8]) -> impl Iterator<Item = (usize, &[u8])> {
    state[HEADER..].chunks_exact(SLOT).enumerate().map(|(i, s)| (HEADER + SLOT * i, s))
}
fn lookup(state: &[u8], address: &[u8]) -> Option<usize> {
    slots(state).find(|(_, s)| s[..64] == *address).map(|(i, _)| i)
}
fn admin(state: &[u8], caller: Caller) -> bool {
    matches!(caller, Caller::External(key) if key == state[..32])
}

fn dispatch(
    state: &mut [u8],
    caller: Caller,
    method: u64,
    body: &[u8],
    now: u32,
) -> Result<(), u32> {
    if state.len() != SIZE || state[..32] == [0; 32] {
        return Err(e::INVALID_STATE);
    }
    match method {
        m::PASS_GRANT => {
            if !admin(state, caller) {
                return Err(e::ADMIN_REQUIRED);
            }
            if body.len() != 69
                || !valid_principal(&body[..64])
                || body[64] == 0
                || body[64] & !ALL != 0
            {
                return Err(e::INVALID_INPUT);
            }
            let ttl = u32le(&body[65..69]);
            if !(1..=MAX_TTL).contains(&ttl) {
                return Err(e::INVALID_INPUT);
            }
            let expires = now.checked_add(ttl).ok_or(e::OVERFLOW)?;
            let sequence = u64le(&state[32..40]).checked_add(1).ok_or(e::OVERFLOW)?;
            let index = lookup(state, &body[..64])
                .or_else(|| slots(state).find(|(_, s)| u32le(&s[72..76]) <= now).map(|(i, _)| i))
                .ok_or(e::CAPACITY)?;
            state[32..40].copy_from_slice(&sequence.to_le_bytes());
            state[index..index + 64].copy_from_slice(&body[..64]);
            state[index + 64..index + 72].copy_from_slice(&sequence.to_le_bytes());
            state[index + 72..index + 76].copy_from_slice(&expires.to_le_bytes());
            state[index + 76] = body[64];
            Ok(())
        }
        m::PASS_REVOKE => {
            if !admin(state, caller) {
                return Err(e::ADMIN_REQUIRED);
            }
            if body.len() != 72 || !valid_principal(&body[..64]) {
                return Err(e::INVALID_INPUT);
            }
            let index = lookup(state, &body[..64]).ok_or(e::NO_PASS)?;
            if state[index + 64..index + 72] != body[64..72] {
                return Err(e::STALE_GENERATION);
            }
            state[index..index + SLOT].fill(0);
            Ok(())
        }
        m::PASS_PERFORM => {
            let Caller::Internal(address) = caller else {
                return Err(e::INTERNAL_REQUIRED);
            };
            if body.len() != 41 || !matches!(body[0], 1 | 2) || body[9..41] == [0; 32] {
                return Err(e::INVALID_INPUT);
            }
            let index = lookup(state, &full_address(address)).ok_or(e::NO_PASS)?;
            if state[index + 64..index + 72] != body[1..9] {
                return Err(e::STALE_GENERATION);
            }
            if now >= u32le(&state[index + 72..index + 76]) {
                return Err(e::EXPIRED);
            }
            if state[index + 76] & body[0] == 0 {
                return Err(e::WRONG_SCOPE);
            }
            let count = u64le(&state[40..48]).checked_add(1).ok_or(e::OVERFLOW)?;
            state[40..48].copy_from_slice(&count.to_le_bytes());
            state[48..80].copy_from_slice(&body[9..41]);
            state[80] = body[0];
            Ok(())
        }
        _ => Err(e::UNKNOWN_METHOD),
    }
}

avm_contract_sdk::export_message_contract!(AccessPass);

#[cfg(test)]
mod tests;
