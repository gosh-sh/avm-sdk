#![forbid(unsafe_code)]

//! Test-only companion fixture: a toggleable payee that accepts or rejects
//! an incoming RELEASE/REFUND payout by owner-controlled method call,
//! mirroring `examples/bounty-escrow/contracts/receiver/src/lib.rs`'s own
//! BIND/REJECT/RECEIVE pattern -- adapted for crowdfund's own
//! named-method delivery (`docs/SPEC.md`'s "Delivery"). No canonical
//! production receiver for this protocol exists; this fixture is never
//! used by the production `crowdfund` contract itself, only by
//! `scripts/e2e.py` to force deterministic success/failure outcomes.
//!
//! The receive method is named "wallet.receive" --
//! literally the SDK wallet's own receive selector
//! (`examples/wallet/avm-contract.toml`'s own method of that name),
//! proven to hash identically -- making this
//! fixture and a real deployed wallet interchangeable payout
//! destinations. The payout body is always empty (no receipt to
//! echo); the only payload this fixture can observe is `message.extra`.

pub mod ids;

use avm_contract_sdk::{
    AccountAddress, Caller, CanonicalMessage, Contract, MessageInput, MessageOutput, StateUpdate,
};

const OFFSET_OWNER: usize = 0;
const OFFSET_BOUND: usize = 32;
// There is no receipt body, so there is no
// pending_id to observe at all -- only the one currency/amount
// pair in `message.extra` ever arrives. `OFFSET_LAST_PENDING_ID` is
// gone; `OFFSET_LAST_CURRENCY` takes its slot.
const OFFSET_LAST_CURRENCY: usize = 96;
const OFFSET_LAST_AMOUNT: usize = 100;
const OFFSET_COUNT: usize = 116;
const OFFSET_REJECT: usize = 124;
pub const STATE_BYTES: usize = 125;

pub struct Payee;

impl Contract for Payee {
    fn init(input: MessageInput<'_>) -> MessageOutput {
        initialize(input).unwrap_or_else(MessageOutput::failure)
    }
    fn process_message(input: MessageInput<'_>) -> MessageOutput {
        process(input).unwrap_or_else(MessageOutput::failure)
    }
}

fn read_address(body: &[u8], offset: usize) -> AccountAddress {
    AccountAddress {
        dapp_id: body[offset..offset + 32].try_into().unwrap(),
        account_id: body[offset + 32..offset + 64].try_into().unwrap(),
    }
}

fn write_address(state: &mut [u8], offset: usize, address: AccountAddress) {
    state[offset..offset + 32].copy_from_slice(&address.dapp_id);
    state[offset + 32..offset + 64].copy_from_slice(&address.account_id);
}

fn initialize(input: MessageInput<'_>) -> Result<MessageOutput, u32> {
    let Caller::External(owner) = input.caller else { return Err(ids::ERR_AUTH) };
    if !input.state.is_empty()
        || !input.deploy().is_ok_and(|d| d.init_data().is_empty())
        || !input.message.extra().is_empty()
    {
        return Err(ids::ERR_ARGS);
    }
    let mut state = vec![0u8; STATE_BYTES];
    state[..32].copy_from_slice(&owner);
    Ok(MessageOutput::success(StateUpdate::FullReplace(state)))
}

fn process(input: MessageInput<'_>) -> Result<MessageOutput, u32> {
    let b = input.state;
    if b.len() != STATE_BYTES {
        return Err(ids::ERR_ARGS);
    }
    let owner: [u8; 32] = b[OFFSET_OWNER..OFFSET_OWNER + 32].try_into().unwrap();

    if let Caller::External(_) = input.caller {
        if input.caller != Caller::External(owner) {
            return Err(ids::ERR_AUTH);
        }
        if !input.message.extra().is_empty() {
            return Err(ids::ERR_ARGS);
        }
        let method = input.message.method_id();
        let body = input.message.body();
        let mut state = b.to_vec();
        if method == ids::BIND {
            if body.len() != 64 {
                return Err(ids::ERR_ARGS);
            }
            write_address(&mut state, OFFSET_BOUND, read_address(body, 0));
            return Ok(MessageOutput::success(StateUpdate::FullReplace(state)));
        }
        if method == ids::REJECT {
            if body.len() != 1 || body[0] > 1 {
                return Err(ids::ERR_ARGS);
            }
            state[OFFSET_REJECT] = body[0];
            return Ok(MessageOutput::success(StateUpdate::FullReplace(state)));
        }
        return Err(ids::ERR_ARGS);
    }

    let (Caller::Internal(source), CanonicalMessage::Internal(message)) =
        (input.caller, input.message)
    else {
        return Err(ids::ERR_AUTH);
    };
    let bound = read_address(b, OFFSET_BOUND);
    if source != bound
        || message.method_id != ids::WALLET_RECEIVE
        || message.is_callback()
        || !message.has_callback_request()
    {
        return Err(ids::ERR_AUTH);
    }
    // Checked before any body/extra validation, mirroring
    // `contracts/receiver/src/lib.rs`'s own ordering: a rejecting payee
    // never commits state, so the sender's own callback sees a plain
    // failure, not a garbled success.
    if b[OFFSET_REJECT] == 1 {
        return Err(ids::ERR_REJECT);
    }
    // The payout body is always empty -- no receipt to
    // parse or cross-check. The only payload left to observe is the one
    // currency/amount pair in `message.extra`.
    if !message.body.is_empty() || message.extra.len() != 1 {
        return Err(ids::ERR_ARGS);
    }
    let entry = message.extra.iter().next().ok_or(ids::ERR_ARGS)?;
    let count = u64::from_le_bytes(b[OFFSET_COUNT..OFFSET_COUNT + 8].try_into().unwrap())
        .checked_add(1)
        .ok_or(ids::ERR_ARGS)?;
    let mut state = b.to_vec();
    state[OFFSET_LAST_CURRENCY..OFFSET_LAST_CURRENCY + 4]
        .copy_from_slice(&entry.currency_id.to_le_bytes());
    state[OFFSET_LAST_AMOUNT..OFFSET_LAST_AMOUNT + 16].copy_from_slice(&entry.amount.to_le_bytes());
    state[OFFSET_COUNT..OFFSET_COUNT + 8].copy_from_slice(&count.to_le_bytes());
    let mut output = MessageOutput::success(StateUpdate::FullReplace(state));
    output.callback_result_body = Vec::new();
    Ok(output)
}

pub fn last_received(state: &[u8]) -> Option<(u32, u128)> {
    if state.len() != STATE_BYTES {
        return None;
    }
    let currency_id = u32::from_le_bytes(
        state[OFFSET_LAST_CURRENCY..OFFSET_LAST_CURRENCY + 4].try_into().unwrap(),
    );
    let amount =
        u128::from_le_bytes(state[OFFSET_LAST_AMOUNT..OFFSET_LAST_AMOUNT + 16].try_into().unwrap());
    Some((currency_id, amount))
}

pub fn received_count(state: &[u8]) -> u64 {
    u64::from_le_bytes(state[OFFSET_COUNT..OFFSET_COUNT + 8].try_into().unwrap())
}

#[cfg(target_arch = "wasm32")]
avm_contract_sdk::export_message_contract!(Payee);
