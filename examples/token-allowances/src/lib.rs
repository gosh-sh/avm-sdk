#![forbid(unsafe_code)]

//! A fixed-supply token with allowances. Holders are wallet addresses and act
//! through their own keyed wallet (see the `wallet` example): the internal
//! caller is the owner of `token.transfer` and `token.approve`, and the spender
//! of `token.transfer_from`. `token.transfer` and the `token.transferred`
//! event match the `fungible-token` example, so tooling for one reads the other.
//!
//! `token.approve` is a compare-and-set: it names the allowance the owner
//! expects to replace, so a spender cannot use the old allowance and the new
//! one in the window between the owner's decision and its execution.

use avm_contract_sdk::encode_event_fields;
use avm_contract_sdk::AccountAddress;
use avm_contract_sdk::Caller;
use avm_contract_sdk::Contract;
use avm_contract_sdk::EventField;
use avm_contract_sdk::EventIntent;
use avm_contract_sdk::EventKind;
use avm_contract_sdk::EventValue;
use avm_contract_sdk::MessageInput;
use avm_contract_sdk::MessageOutput;
use avm_contract_sdk::StateUpdate;

// Fixed supply credited by `init` to the holder wallet named in the init data.
const INITIAL_SUPPLY: u64 = 1_000_000;

// State: supply u64 | holder count u32 | allowance count u32 |
//        HOLDER_SLOTS x (holder 64 | balance u64) |
//        ALLOWANCE_SLOTS x (owner 64 | spender 64 | amount u64).
// Used slots come first, in creation order; unused slots are all zero.
const HOLDER_SLOTS: usize = 8;
const ALLOWANCE_SLOTS: usize = 8;
const HEADER_BYTES: usize = 16;
const ADDRESS_BYTES: usize = 64;
const HOLDER_BYTES: usize = ADDRESS_BYTES + 8;
const ALLOWANCE_BYTES: usize = 2 * ADDRESS_BYTES + 8;
const HOLDERS_END: usize = HEADER_BYTES + HOLDER_SLOTS * HOLDER_BYTES;
const STATE_BYTES: usize = HOLDERS_END + ALLOWANCE_SLOTS * ALLOWANCE_BYTES;
const TRANSFER_ARGS_BYTES: usize = ADDRESS_BYTES + 8;
const APPROVE_ARGS_BYTES: usize = ADDRESS_BYTES + 16;
const TRANSFER_FROM_ARGS_BYTES: usize = 2 * ADDRESS_BYTES + 8;
const NO_ADDRESS: AccountAddress = AccountAddress { dapp_id: [0; 32], account_id: [0; 32] };

const TRANSFER_METHOD_ID: u64 = 0x2f7d_5d43_3912_8148;
const APPROVE_METHOD_ID: u64 = 0xa984_75b8_de7f_eab0;
const TRANSFER_FROM_METHOD_ID: u64 = 0xb142_5495_61b2_e223;
const TRANSFERRED_EVENT_CLASS: u64 = 0xdf65_8b57_45e0_8f51;
const APPROVED_EVENT_CLASS: u64 = 0x14f1_fe56_e8ec_22c8;

const WALLET_CALLER_REQUIRED: u32 = 1500;
const INVALID_ARGS: u32 = 1501;
const INVALID_TOKEN_STATE: u32 = 1502;
const INSUFFICIENT_BALANCE: u32 = 1503;
const HOLDER_CAPACITY_EXHAUSTED: u32 = 1504;
const INSUFFICIENT_ALLOWANCE: u32 = 1505;
const ALLOWANCE_CAPACITY_EXHAUSTED: u32 = 1506;
const INVALID_EVENT: u32 = 1507;
const INVALID_INITIAL_HOLDER: u32 = 1508;
const UNKNOWN_METHOD: u32 = 1509;
const ALLOWANCE_MISMATCH: u32 = 1510;

struct AllowanceToken;

impl Contract for AllowanceToken {
    fn init(input: MessageInput<'_>) -> MessageOutput {
        let Some(holder) = input.deploy().ok().and_then(|deploy| address(deploy.init_data()))
        else {
            return MessageOutput::failure(INVALID_INITIAL_HOLDER);
        };
        let ledger = Ledger {
            supply: INITIAL_SUPPLY,
            holders: vec![(holder, INITIAL_SUPPLY)],
            allowances: Vec::new(),
        };
        reply(&ledger, &[Fact::Transferred { from: NO_ADDRESS, to: holder, amount: INITIAL_SUPPLY }])
    }

    fn process_message(input: MessageInput<'_>) -> MessageOutput {
        // A holder acts through its wallet: the caller address is the holder.
        let Caller::Internal(caller) = input.caller else {
            return MessageOutput::failure(WALLET_CALLER_REQUIRED);
        };
        let Some(mut ledger) = Ledger::decode(input.state) else {
            return MessageOutput::failure(INVALID_TOKEN_STATE);
        };
        let body = input.message.body();
        let facts = match input.message.method_id() {
            TRANSFER_METHOD_ID => transfer_args(body)
                .ok_or(INVALID_ARGS)
                .and_then(|(to, amount)| ledger.transfer(caller, to, amount)),
            APPROVE_METHOD_ID => approve_args(body)
                .filter(|(spender, _, _)| *spender != caller)
                .ok_or(INVALID_ARGS)
                .and_then(|(spender, expected, amount)| {
                    ledger.approve(caller, spender, expected, amount)
                }),
            TRANSFER_FROM_METHOD_ID => transfer_from_args(body)
                .ok_or(INVALID_ARGS)
                .and_then(|(owner, to, amount)| ledger.transfer_from(caller, owner, to, amount)),
            _ => Err(UNKNOWN_METHOD),
        };
        match facts {
            Ok(facts) => reply(&ledger, &facts),
            Err(status_code) => MessageOutput::failure(status_code),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Allowance {
    owner: AccountAddress,
    spender: AccountAddress,
    amount: u64,
}

/// What a successful call did; each fact becomes one event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fact {
    Transferred { from: AccountAddress, to: AccountAddress, amount: u64 },
    /// `amount` is the allowance that remains after the call.
    Approved { owner: AccountAddress, spender: AccountAddress, amount: u64 },
}

#[derive(Debug, Eq, PartialEq)]
struct Ledger {
    supply: u64,
    holders: Vec<(AccountAddress, u64)>,
    allowances: Vec<Allowance>,
}

impl Ledger {
    fn decode(state: &[u8]) -> Option<Self> {
        if state.len() != STATE_BYTES {
            return None;
        }
        let supply = u64::from_le_bytes(state.get(..8)?.try_into().ok()?);
        let holder_count = usize::try_from(u32::from_le_bytes(state.get(8..12)?.try_into().ok()?))
            .ok()
            .filter(|count| *count <= HOLDER_SLOTS)?;
        let allowance_count =
            usize::try_from(u32::from_le_bytes(state.get(12..16)?.try_into().ok()?))
                .ok()
                .filter(|count| *count <= ALLOWANCE_SLOTS)?;
        let holder_slots = state[HEADER_BYTES..HOLDERS_END].as_chunks::<HOLDER_BYTES>().0;
        let allowance_slots = state[HOLDERS_END..].as_chunks::<ALLOWANCE_BYTES>().0;

        let mut holders: Vec<(AccountAddress, u64)> = Vec::with_capacity(holder_count);
        for slot in &holder_slots[..holder_count] {
            let holder = address(slot.get(..ADDRESS_BYTES)?)?;
            let balance = u64::from_le_bytes(slot.get(ADDRESS_BYTES..)?.try_into().ok()?);
            // A holder with no tokens is not stored, and a holder appears once.
            if balance == 0 || holders.iter().any(|(known, _)| *known == holder) {
                return None;
            }
            holders.push((holder, balance));
        }
        let mut allowances: Vec<Allowance> = Vec::with_capacity(allowance_count);
        for slot in &allowance_slots[..allowance_count] {
            let owner = address(slot.get(..ADDRESS_BYTES)?)?;
            let spender = address(slot.get(ADDRESS_BYTES..2 * ADDRESS_BYTES)?)?;
            let amount = u64::from_le_bytes(slot.get(2 * ADDRESS_BYTES..)?.try_into().ok()?);
            let repeated = allowances.iter().any(|known| known.owner == owner && known.spender == spender);
            if amount == 0 || owner == spender || repeated {
                return None;
            }
            allowances.push(Allowance { owner, spender, amount });
        }
        // Canonical form: every unused slot is zero.
        let unused = holder_slots[holder_count..]
            .iter()
            .map(|slot| &slot[..])
            .chain(allowance_slots[allowance_count..].iter().map(|slot| &slot[..]));
        if !unused.into_iter().all(|slot| slot.iter().all(|byte| *byte == 0)) {
            return None;
        }
        let total =
            holders.iter().try_fold(0_u64, |total, (_, balance)| total.checked_add(*balance))?;
        (total == supply).then_some(Self { supply, holders, allowances })
    }

    fn encode(&self) -> Vec<u8> {
        let mut state = vec![0; STATE_BYTES];
        state[..8].copy_from_slice(&self.supply.to_le_bytes());
        let holder_count = u32::try_from(self.holders.len()).unwrap_or(u32::MAX);
        let allowance_count = u32::try_from(self.allowances.len()).unwrap_or(u32::MAX);
        state[8..12].copy_from_slice(&holder_count.to_le_bytes());
        state[12..16].copy_from_slice(&allowance_count.to_le_bytes());
        let holder_slots =
            state[HEADER_BYTES..HOLDERS_END].as_chunks_mut::<HOLDER_BYTES>().0.iter_mut();
        for (slot, (holder, balance)) in holder_slots.zip(&self.holders) {
            slot[..ADDRESS_BYTES].copy_from_slice(&address_bytes(*holder));
            slot[ADDRESS_BYTES..].copy_from_slice(&balance.to_le_bytes());
        }
        let allowance_slots = state[HOLDERS_END..].as_chunks_mut::<ALLOWANCE_BYTES>().0.iter_mut();
        for (slot, allowance) in allowance_slots.zip(&self.allowances) {
            slot[..ADDRESS_BYTES].copy_from_slice(&address_bytes(allowance.owner));
            slot[ADDRESS_BYTES..2 * ADDRESS_BYTES].copy_from_slice(&address_bytes(allowance.spender));
            slot[2 * ADDRESS_BYTES..].copy_from_slice(&allowance.amount.to_le_bytes());
        }
        state
    }

    fn balance_of(&self, holder: AccountAddress) -> u64 {
        self.holders.iter().find(|(known, _)| *known == holder).map_or(0, |(_, balance)| *balance)
    }

    fn allowance_of(&self, owner: AccountAddress, spender: AccountAddress) -> u64 {
        self.allowances
            .iter()
            .find(|known| known.owner == owner && known.spender == spender)
            .map_or(0, |known| known.amount)
    }

    /// Moves `amount` from `from` to `to`. A holder left with nothing gives its
    /// slot back before the recipient is placed, so a full transfer to a new
    /// address fits even in a full ledger.
    fn move_tokens(
        &mut self,
        from: AccountAddress,
        to: AccountAddress,
        amount: u64,
    ) -> Result<(), u32> {
        let balance = self.balance_of(from);
        if balance < amount {
            return Err(INSUFFICIENT_BALANCE);
        }
        if from == to {
            return Ok(());
        }
        let index = self.holders.iter().position(|(known, _)| *known == from).ok_or(INSUFFICIENT_BALANCE)?;
        if balance == amount {
            self.holders.remove(index);
        } else {
            self.holders[index].1 = balance - amount;
        }
        if let Some((_, held)) = self.holders.iter_mut().find(|(known, _)| *known == to) {
            *held = held.checked_add(amount).ok_or(INVALID_TOKEN_STATE)?;
            return Ok(());
        }
        if self.holders.len() == HOLDER_SLOTS {
            return Err(HOLDER_CAPACITY_EXHAUSTED);
        }
        self.holders.push((to, amount));
        Ok(())
    }

    /// Sets the allowance of (`owner`, `spender`) to `amount`; zero removes it.
    fn set_allowance(
        &mut self,
        owner: AccountAddress,
        spender: AccountAddress,
        amount: u64,
    ) -> Result<(), u32> {
        let index = self
            .allowances
            .iter()
            .position(|known| known.owner == owner && known.spender == spender);
        match (index, amount) {
            (Some(index), 0) => {
                self.allowances.remove(index);
            }
            (Some(index), amount) => self.allowances[index].amount = amount,
            (None, 0) => {}
            (None, amount) => {
                if self.allowances.len() == ALLOWANCE_SLOTS {
                    return Err(ALLOWANCE_CAPACITY_EXHAUSTED);
                }
                self.allowances.push(Allowance { owner, spender, amount });
            }
        }
        Ok(())
    }

    fn transfer(
        &mut self,
        from: AccountAddress,
        to: AccountAddress,
        amount: u64,
    ) -> Result<Vec<Fact>, u32> {
        self.move_tokens(from, to, amount)?;
        Ok(vec![Fact::Transferred { from, to, amount }])
    }

    fn approve(
        &mut self,
        owner: AccountAddress,
        spender: AccountAddress,
        expected: u64,
        amount: u64,
    ) -> Result<Vec<Fact>, u32> {
        if self.allowance_of(owner, spender) != expected {
            return Err(ALLOWANCE_MISMATCH);
        }
        self.set_allowance(owner, spender, amount)?;
        Ok(vec![Fact::Approved { owner, spender, amount }])
    }

    fn transfer_from(
        &mut self,
        spender: AccountAddress,
        owner: AccountAddress,
        to: AccountAddress,
        amount: u64,
    ) -> Result<Vec<Fact>, u32> {
        let allowed = self.allowance_of(owner, spender);
        let remaining = allowed.checked_sub(amount).ok_or(INSUFFICIENT_ALLOWANCE)?;
        self.move_tokens(owner, to, amount)?;
        self.set_allowance(owner, spender, remaining)?;
        Ok(vec![
            Fact::Transferred { from: owner, to, amount },
            Fact::Approved { owner, spender, amount: remaining },
        ])
    }
}

// An address is nonzero: DApp ID then account ID.
fn address(bytes: &[u8]) -> Option<AccountAddress> {
    if bytes.len() != ADDRESS_BYTES {
        return None;
    }
    let address = AccountAddress {
        dapp_id: bytes.get(..32)?.try_into().ok()?,
        account_id: bytes.get(32..)?.try_into().ok()?,
    };
    (address != NO_ADDRESS).then_some(address)
}

fn address_bytes(address: AccountAddress) -> [u8; ADDRESS_BYTES] {
    let mut bytes = [0; ADDRESS_BYTES];
    bytes[..32].copy_from_slice(&address.dapp_id);
    bytes[32..].copy_from_slice(&address.account_id);
    bytes
}

fn amount_at(body: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(body.get(offset..offset + 8)?.try_into().ok()?))
}

fn transfer_args(body: &[u8]) -> Option<(AccountAddress, u64)> {
    if body.len() != TRANSFER_ARGS_BYTES {
        return None;
    }
    let amount = amount_at(body, ADDRESS_BYTES)?;
    (amount != 0).then_some((address(body.get(..ADDRESS_BYTES)?)?, amount))
}

/// spender 64 | expected current allowance u64 | new allowance u64. Zero is
/// valid for both amounts: it expects no allowance, or removes it.
fn approve_args(body: &[u8]) -> Option<(AccountAddress, u64, u64)> {
    if body.len() != APPROVE_ARGS_BYTES {
        return None;
    }
    Some((
        address(body.get(..ADDRESS_BYTES)?)?,
        amount_at(body, ADDRESS_BYTES)?,
        amount_at(body, ADDRESS_BYTES + 8)?,
    ))
}

fn transfer_from_args(body: &[u8]) -> Option<(AccountAddress, AccountAddress, u64)> {
    if body.len() != TRANSFER_FROM_ARGS_BYTES {
        return None;
    }
    let amount = amount_at(body, 2 * ADDRESS_BYTES)?;
    (amount != 0).then_some((
        address(body.get(..ADDRESS_BYTES)?)?,
        address(body.get(ADDRESS_BYTES..2 * ADDRESS_BYTES)?)?,
        amount,
    ))
}

fn event(
    class: u64,
    name: &str,
    amount: u64,
    first: (&str, AccountAddress),
    second: (&str, AccountAddress),
) -> Option<EventIntent> {
    let (first_name, first) = (first.0, address_bytes(first.1).to_vec());
    let (second_name, second) = (second.0, address_bytes(second.1).to_vec());
    // Field names in ascending order, as the event field encoding requires.
    let fields_binary = encode_event_fields(&[
        EventField { name: "amount".into(), value: EventValue::U64(amount) },
        EventField { name: first_name.into(), value: EventValue::Data(first.clone()) },
        EventField { name: second_name.into(), value: EventValue::Data(second.clone()) },
    ])
    .ok()?;
    Some(EventIntent {
        input_index: 0,
        kind: EventKind::External,
        event_class: class,
        event_name: name.into(),
        topics: vec![first, second],
        fields_binary,
    })
}

fn reply(ledger: &Ledger, facts: &[Fact]) -> MessageOutput {
    let mut events = Vec::with_capacity(facts.len());
    for fact in facts {
        let built = match *fact {
            Fact::Transferred { from, to, amount } => event(
                TRANSFERRED_EVENT_CLASS,
                "token.transferred",
                amount,
                ("from", from),
                ("to", to),
            ),
            Fact::Approved { owner, spender, amount } => event(
                APPROVED_EVENT_CLASS,
                "token.approved",
                amount,
                ("owner", owner),
                ("spender", spender),
            ),
        };
        let Some(built) = built else {
            return MessageOutput::failure(INVALID_EVENT);
        };
        events.push(built);
    }
    let mut output = MessageOutput::success(StateUpdate::FullReplace(ledger.encode()));
    output.event_intents = events;
    output
}

avm_contract_sdk::export_message_contract!(AllowanceToken);

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(byte: u8) -> AccountAddress {
        AccountAddress { dapp_id: [byte; 32], account_id: [byte.wrapping_add(1); 32] }
    }

    // `alice` (1) holds the whole supply; others hold nothing.
    fn ledger() -> Ledger {
        Ledger {
            supply: INITIAL_SUPPLY,
            holders: vec![(addr(1), INITIAL_SUPPLY)],
            allowances: Vec::new(),
        }
    }

    #[test]
    fn transfer_moves_tokens_and_reports_one_event() {
        let mut ledger = ledger();
        let facts = ledger.transfer(addr(1), addr(2), 250).unwrap();
        assert_eq!(facts, vec![Fact::Transferred { from: addr(1), to: addr(2), amount: 250 }]);
        assert_eq!(ledger.balance_of(addr(1)), INITIAL_SUPPLY - 250);
        assert_eq!(ledger.balance_of(addr(2)), 250);
    }

    #[test]
    fn transfer_cannot_overdraw_and_changes_nothing_on_failure_paths_it_checks_first() {
        let mut ledger = ledger();
        assert_eq!(ledger.transfer(addr(2), addr(1), 1), Err(INSUFFICIENT_BALANCE));
        assert_eq!(ledger.transfer(addr(1), addr(2), INITIAL_SUPPLY + 1), Err(INSUFFICIENT_BALANCE));
        assert_eq!(ledger, self::ledger());
    }

    #[test]
    fn self_transfer_keeps_balances_and_order() {
        let mut ledger = ledger();
        ledger.transfer(addr(1), addr(2), 5).unwrap();
        let before = ledger.encode();
        ledger.transfer(addr(1), addr(1), 7).unwrap();
        assert_eq!(ledger.encode(), before);
        // Sending its whole balance to itself must not move the holder to the end.
        let whole = ledger.balance_of(addr(1));
        ledger.transfer(addr(1), addr(1), whole).unwrap();
        assert_eq!(ledger.encode(), before);
    }

    #[test]
    fn an_emptied_holder_frees_its_slot() {
        let mut ledger = ledger();
        ledger.transfer(addr(1), addr(2), INITIAL_SUPPLY).unwrap();
        assert_eq!(ledger.holders, vec![(addr(2), INITIAL_SUPPLY)]);
    }

    #[test]
    fn the_ninth_holder_is_rejected_but_a_full_transfer_to_a_new_address_fits() {
        let mut ledger = ledger();
        for index in 2..=8 {
            ledger.transfer(addr(1), addr(index), 1).unwrap();
        }
        assert_eq!(ledger.holders.len(), HOLDER_SLOTS);
        assert_eq!(ledger.transfer(addr(1), addr(9), 1), Err(HOLDER_CAPACITY_EXHAUSTED));
        // addr(2) holds exactly 1: giving all of it to a new address frees and reuses a slot.
        ledger.transfer(addr(2), addr(9), 1).unwrap();
        assert_eq!(ledger.balance_of(addr(2)), 0);
        assert_eq!(ledger.balance_of(addr(9)), 1);
        assert_eq!(ledger.holders.len(), HOLDER_SLOTS);
    }

    #[test]
    fn a_balance_that_would_overflow_is_refused_not_wrapped() {
        // Not reachable from a decoded state (balances sum to the supply), but the
        // move itself must never wrap.
        let mut ledger = Ledger {
            supply: 0,
            holders: vec![(addr(1), u64::MAX), (addr(2), 1)],
            allowances: Vec::new(),
        };
        assert_eq!(ledger.move_tokens(addr(2), addr(1), 1), Err(INVALID_TOKEN_STATE));
    }

    #[test]
    fn init_data_must_be_one_nonzero_address() {
        assert_eq!(address(&address_bytes(addr(1))), Some(addr(1)));
        assert_eq!(address(&[0; ADDRESS_BYTES]), None, "zero address");
        assert_eq!(address(&[1; ADDRESS_BYTES - 1]), None, "short");
        assert_eq!(address(&[1; ADDRESS_BYTES + 1]), None, "long");
        assert_eq!(address(&[]), None, "empty");
    }

    #[test]
    fn approve_sets_replaces_and_revokes() {
        let mut ledger = ledger();
        ledger.approve(addr(1), addr(2), 0, 100).unwrap();
        assert_eq!(ledger.allowance_of(addr(1), addr(2)), 100);
        ledger.approve(addr(1), addr(2), 100, 40).unwrap();
        assert_eq!(ledger.allowance_of(addr(1), addr(2)), 40);
        assert_eq!(ledger.allowances.len(), 1);
        ledger.approve(addr(1), addr(2), 40, 0).unwrap();
        assert!(ledger.allowances.is_empty());
    }

    #[test]
    fn approve_is_a_compare_and_set() {
        let mut ledger = ledger();
        ledger.approve(addr(1), addr(2), 0, 100).unwrap();
        assert_eq!(ledger.approve(addr(1), addr(2), 0, 50), Err(ALLOWANCE_MISMATCH));
        assert_eq!(ledger.approve(addr(1), addr(2), 99, 50), Err(ALLOWANCE_MISMATCH));
        assert_eq!(ledger.allowance_of(addr(1), addr(2)), 100);
        // An allowance that was spent down to zero no longer matches a stale expectation.
        ledger.transfer_from(addr(2), addr(1), addr(3), 100).unwrap();
        assert_eq!(ledger.approve(addr(1), addr(2), 100, 50), Err(ALLOWANCE_MISMATCH));
    }

    #[test]
    fn the_ninth_allowance_is_rejected_and_a_revoke_makes_room() {
        let mut ledger = ledger();
        for spender in 2..=9 {
            ledger.approve(addr(1), addr(spender), 0, 10).unwrap();
        }
        assert_eq!(ledger.approve(addr(1), addr(10), 0, 10), Err(ALLOWANCE_CAPACITY_EXHAUSTED));
        // Updating an existing pair needs no new slot.
        ledger.approve(addr(1), addr(2), 10, 20).unwrap();
        ledger.approve(addr(1), addr(3), 10, 0).unwrap();
        ledger.approve(addr(1), addr(10), 0, 10).unwrap();
    }

    #[test]
    fn transfer_from_spends_the_allowance_and_reports_what_remains() {
        let mut ledger = ledger();
        ledger.approve(addr(1), addr(2), 0, 100).unwrap();
        let facts = ledger.transfer_from(addr(2), addr(1), addr(3), 60).unwrap();
        assert_eq!(
            facts,
            vec![
                Fact::Transferred { from: addr(1), to: addr(3), amount: 60 },
                Fact::Approved { owner: addr(1), spender: addr(2), amount: 40 },
            ]
        );
        assert_eq!(ledger.balance_of(addr(3)), 60);
        assert_eq!(ledger.allowance_of(addr(1), addr(2)), 40);
        ledger.transfer_from(addr(2), addr(1), addr(3), 40).unwrap();
        assert!(ledger.allowances.is_empty());
    }

    #[test]
    fn transfer_from_needs_an_allowance_for_the_amount() {
        let mut ledger = ledger();
        assert_eq!(ledger.transfer_from(addr(2), addr(1), addr(3), 1), Err(INSUFFICIENT_ALLOWANCE));
        ledger.approve(addr(1), addr(2), 0, 10).unwrap();
        assert_eq!(ledger.transfer_from(addr(2), addr(1), addr(3), 11), Err(INSUFFICIENT_ALLOWANCE));
        // Another spender's allowance does not count.
        assert_eq!(ledger.transfer_from(addr(4), addr(1), addr(3), 1), Err(INSUFFICIENT_ALLOWANCE));
        // Another owner's allowance does not count either.
        assert_eq!(ledger.transfer_from(addr(2), addr(5), addr(3), 1), Err(INSUFFICIENT_ALLOWANCE));
    }

    #[test]
    fn an_allowance_cannot_spend_more_than_the_owner_holds() {
        let mut ledger = ledger();
        ledger.transfer(addr(1), addr(2), 100).unwrap();
        ledger.approve(addr(2), addr(3), 0, 1_000).unwrap();
        assert_eq!(ledger.transfer_from(addr(3), addr(2), addr(4), 101), Err(INSUFFICIENT_BALANCE));
        assert_eq!(ledger.allowance_of(addr(2), addr(3)), 1_000);
    }

    #[test]
    fn an_owner_transfer_does_not_spend_an_allowance() {
        let mut ledger = ledger();
        ledger.approve(addr(1), addr(2), 0, 100).unwrap();
        ledger.transfer(addr(1), addr(3), 50).unwrap();
        assert_eq!(ledger.allowance_of(addr(1), addr(2)), 100);
    }

    #[test]
    fn state_round_trips() {
        let mut ledger = ledger();
        ledger.transfer(addr(1), addr(2), 300).unwrap();
        ledger.approve(addr(1), addr(3), 0, 7).unwrap();
        ledger.approve(addr(2), addr(3), 0, 9).unwrap();
        let state = ledger.encode();
        assert_eq!(state.len(), STATE_BYTES);
        assert_eq!(Ledger::decode(&state), Some(ledger));
    }

    #[test]
    fn state_must_be_canonical() {
        let mut ledger = ledger();
        ledger.approve(addr(1), addr(2), 0, 5).unwrap();
        let good = ledger.encode();
        assert!(Ledger::decode(&good).is_some());
        assert_eq!(Ledger::decode(&good[..STATE_BYTES - 1]), None);

        let mut supply = good.clone();
        supply[0] ^= 1;
        assert_eq!(Ledger::decode(&supply), None, "balances must add up to the supply");

        let mut counts = good.clone();
        counts[8] = 9;
        assert_eq!(Ledger::decode(&counts), None, "holder count above capacity");
        let mut counts = good.clone();
        counts[12] = 9;
        assert_eq!(Ledger::decode(&counts), None, "allowance count above capacity");

        let mut stray = good.clone();
        stray[STATE_BYTES - 1] = 1;
        assert_eq!(Ledger::decode(&stray), None, "unused allowance slot must be zero");
        let mut stray = good.clone();
        stray[HOLDERS_END - 1] = 1;
        assert_eq!(Ledger::decode(&stray), None, "unused holder slot must be zero");

        let zero_balance = Ledger {
            supply: 0,
            holders: vec![(addr(1), 0)],
            allowances: Vec::new(),
        };
        assert_eq!(Ledger::decode(&zero_balance.encode()), None, "zero balance is not stored");

        let twin_holders = Ledger {
            supply: 2,
            holders: vec![(addr(1), 1), (addr(1), 1)],
            allowances: Vec::new(),
        };
        assert_eq!(Ledger::decode(&twin_holders.encode()), None, "a holder appears once");

        let mut twin_allowances = ledger_with_allowances(vec![
            Allowance { owner: addr(1), spender: addr(2), amount: 1 },
            Allowance { owner: addr(1), spender: addr(2), amount: 2 },
        ]);
        assert_eq!(Ledger::decode(&twin_allowances.encode()), None, "a pair appears once");
        twin_allowances = ledger_with_allowances(vec![Allowance {
            owner: addr(1),
            spender: addr(1),
            amount: 1,
        }]);
        assert_eq!(Ledger::decode(&twin_allowances.encode()), None, "owner is not its own spender");
        twin_allowances = ledger_with_allowances(vec![Allowance {
            owner: addr(1),
            spender: addr(2),
            amount: 0,
        }]);
        assert_eq!(Ledger::decode(&twin_allowances.encode()), None, "zero allowance is not stored");
    }

    fn ledger_with_allowances(allowances: Vec<Allowance>) -> Ledger {
        Ledger { allowances, ..ledger() }
    }

    #[test]
    fn arguments_need_exact_length_and_nonzero_values() {
        let mut transfer = address_bytes(addr(2)).to_vec();
        transfer.extend_from_slice(&5_u64.to_le_bytes());
        assert_eq!(transfer_args(&transfer), Some((addr(2), 5)));
        assert_eq!(transfer_args(&transfer[..71]), None);
        let mut zero = address_bytes(addr(2)).to_vec();
        zero.extend_from_slice(&0_u64.to_le_bytes());
        assert_eq!(transfer_args(&zero), None, "zero amount");
        let mut to_nobody = vec![0; ADDRESS_BYTES];
        to_nobody.extend_from_slice(&5_u64.to_le_bytes());
        assert_eq!(transfer_args(&to_nobody), None, "zero recipient");

        let mut approve = address_bytes(addr(2)).to_vec();
        approve.extend_from_slice(&3_u64.to_le_bytes());
        approve.extend_from_slice(&0_u64.to_le_bytes());
        assert_eq!(approve_args(&approve), Some((addr(2), 3, 0)), "zero new amount revokes");
        assert_eq!(approve_args(&approve[..79]), None);

        let mut from = address_bytes(addr(1)).to_vec();
        from.extend_from_slice(&address_bytes(addr(3)));
        from.extend_from_slice(&9_u64.to_le_bytes());
        assert_eq!(transfer_from_args(&from), Some((addr(1), addr(3), 9)));
        assert_eq!(transfer_from_args(&from[..135]), None);
        let n = from.len();
        from[n - 8..].copy_from_slice(&0_u64.to_le_bytes());
        assert_eq!(transfer_from_args(&from), None, "zero amount");
    }
}
