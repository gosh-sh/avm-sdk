#![forbid(unsafe_code)]

//! A first-come name registry. A name maps to a target address and belongs to
//! the wallet that registered it. The owner is the internal caller, so a
//! holder acts through its own keyed wallet (see the `wallet` example), which
//! also gives ownership transfer a clean meaning: the new owner is another
//! wallet address. The registry has no owner key and no admin.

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

// State: count u32 | reserved u32 (zero) | NAME_SLOTS x (name 32 | owner 64 | target 64).
// Used slots come first, in registration order; unused slots are all zero.
const NAME_SLOTS: usize = 8;
const HEADER_BYTES: usize = 8;
const NAME_BYTES: usize = 32;
const ADDRESS_BYTES: usize = 64;
const ENTRY_BYTES: usize = NAME_BYTES + 2 * ADDRESS_BYTES;
const STATE_BYTES: usize = HEADER_BYTES + NAME_SLOTS * ENTRY_BYTES;
const NO_ADDRESS: AccountAddress = AccountAddress { dapp_id: [0; 32], account_id: [0; 32] };

const REGISTER_METHOD_ID: u64 = 0xbda5_ed76_8675_c89e;
const SET_TARGET_METHOD_ID: u64 = 0xa91d_5e26_c3e9_5580;
const TRANSFER_METHOD_ID: u64 = 0x9956_d08b_8624_edd8;
const RELEASE_METHOD_ID: u64 = 0xb4f9_f372_c44c_07d5;

const REGISTERED_EVENT_CLASS: u64 = 0xc3c0_e802_6fd2_f930;
const TARGET_SET_EVENT_CLASS: u64 = 0x2f57_ad0b_a79f_a104;
const TRANSFERRED_EVENT_CLASS: u64 = 0x9834_ae26_d930_1b95;
const RELEASED_EVENT_CLASS: u64 = 0x93ff_0248_9246_5297;

const INTERNAL_CALLER_REQUIRED: u32 = 1400;
const INVALID_ARGS: u32 = 1401;
const INVALID_REGISTRY_STATE: u32 = 1402;
const NAME_TAKEN: u32 = 1403;
const NOT_OWNER: u32 = 1404;
const NAME_NOT_FOUND: u32 = 1405;
const CAPACITY_EXHAUSTED: u32 = 1406;
const INVALID_EVENT: u32 = 1407;
const UNKNOWN_METHOD: u32 = 1408;

type Name = [u8; NAME_BYTES];

struct NameRegistry;

impl Contract for NameRegistry {
    fn init(_input: MessageInput<'_>) -> MessageOutput {
        MessageOutput::success(StateUpdate::FullReplace(Registry::default().encode()))
    }

    fn process_message(input: MessageInput<'_>) -> MessageOutput {
        // The owner is the wallet that sends the message.
        let Caller::Internal(caller) = input.caller else {
            return MessageOutput::failure(INTERNAL_CALLER_REQUIRED);
        };
        let Some(mut registry) = Registry::decode(input.state) else {
            return MessageOutput::failure(INVALID_REGISTRY_STATE);
        };
        let body = input.message.body();
        let result = match input.message.method_id() {
            REGISTER_METHOD_ID => name_and_address(body)
                .ok_or(INVALID_ARGS)
                .and_then(|(name, target)| registry.register(name, caller, target)),
            SET_TARGET_METHOD_ID => name_and_address(body)
                .ok_or(INVALID_ARGS)
                .and_then(|(name, target)| registry.set_target(name, caller, target)),
            TRANSFER_METHOD_ID => name_and_address(body)
                .ok_or(INVALID_ARGS)
                .and_then(|(name, new_owner)| registry.transfer(name, caller, new_owner)),
            RELEASE_METHOD_ID => {
                name_only(body).ok_or(INVALID_ARGS).and_then(|name| registry.release(name, caller))
            }
            _ => Err(UNKNOWN_METHOD),
        };
        match result {
            Ok(change) => reply(&registry, change),
            Err(status_code) => MessageOutput::failure(status_code),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Entry {
    name: Name,
    owner: AccountAddress,
    target: AccountAddress,
}

/// What a successful call changed; it becomes the call's one event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Change {
    Registered(Entry),
    TargetSet(Entry),
    Transferred { name: Name, from: AccountAddress, to: AccountAddress },
    Released { name: Name, owner: AccountAddress },
}

#[derive(Debug, Default, Eq, PartialEq)]
struct Registry {
    entries: Vec<Entry>,
}

impl Registry {
    fn decode(state: &[u8]) -> Option<Self> {
        if state.len() != STATE_BYTES {
            return None;
        }
        let count = u32::from_le_bytes(state.get(..4)?.try_into().ok()?);
        let reserved = u32::from_le_bytes(state.get(4..8)?.try_into().ok()?);
        let count = usize::try_from(count).ok().filter(|count| *count <= NAME_SLOTS)?;
        if reserved != 0 {
            return None;
        }
        let slots = state[HEADER_BYTES..].as_chunks::<ENTRY_BYTES>().0;
        let mut entries: Vec<Entry> = Vec::with_capacity(count);
        for slot in &slots[..count] {
            let name = valid_name(slot.get(..NAME_BYTES)?)?;
            let owner = address(slot.get(NAME_BYTES..NAME_BYTES + ADDRESS_BYTES)?)?;
            let target = address(slot.get(NAME_BYTES + ADDRESS_BYTES..)?)?;
            if entries.iter().any(|entry| entry.name == name) {
                return None;
            }
            entries.push(Entry { name, owner, target });
        }
        // Canonical form: every unused slot is zero.
        slots[count..].iter().all(|slot| slot.iter().all(|byte| *byte == 0)).then_some(Self {
            entries,
        })
    }

    fn encode(&self) -> Vec<u8> {
        let mut state = vec![0; STATE_BYTES];
        let count = u32::try_from(self.entries.len()).unwrap_or(u32::MAX);
        state[..4].copy_from_slice(&count.to_le_bytes());
        let slots = state[HEADER_BYTES..].as_chunks_mut::<ENTRY_BYTES>().0.iter_mut();
        for (slot, entry) in slots.zip(&self.entries) {
            slot[..NAME_BYTES].copy_from_slice(&entry.name);
            slot[NAME_BYTES..NAME_BYTES + ADDRESS_BYTES].copy_from_slice(&address_bytes(entry.owner));
            slot[NAME_BYTES + ADDRESS_BYTES..].copy_from_slice(&address_bytes(entry.target));
        }
        state
    }

    fn position(&self, name: Name) -> Option<usize> {
        self.entries.iter().position(|entry| entry.name == name)
    }

    /// The position of `name`, which `caller` must own.
    fn owned(&self, name: Name, caller: AccountAddress) -> Result<usize, u32> {
        let index = self.position(name).ok_or(NAME_NOT_FOUND)?;
        if self.entries[index].owner != caller {
            return Err(NOT_OWNER);
        }
        Ok(index)
    }

    fn register(
        &mut self,
        name: Name,
        owner: AccountAddress,
        target: AccountAddress,
    ) -> Result<Change, u32> {
        if self.position(name).is_some() {
            return Err(NAME_TAKEN);
        }
        if self.entries.len() == NAME_SLOTS {
            return Err(CAPACITY_EXHAUSTED);
        }
        let entry = Entry { name, owner, target };
        self.entries.push(entry);
        Ok(Change::Registered(entry))
    }

    fn set_target(
        &mut self,
        name: Name,
        caller: AccountAddress,
        target: AccountAddress,
    ) -> Result<Change, u32> {
        let index = self.owned(name, caller)?;
        self.entries[index].target = target;
        Ok(Change::TargetSet(self.entries[index]))
    }

    fn transfer(
        &mut self,
        name: Name,
        caller: AccountAddress,
        new_owner: AccountAddress,
    ) -> Result<Change, u32> {
        let index = self.owned(name, caller)?;
        self.entries[index].owner = new_owner;
        Ok(Change::Transferred { name, from: caller, to: new_owner })
    }

    fn release(&mut self, name: Name, caller: AccountAddress) -> Result<Change, u32> {
        let index = self.owned(name, caller)?;
        self.entries.remove(index);
        Ok(Change::Released { name, owner: caller })
    }
}

/// A name is 1 to 32 bytes of lowercase a-z, 0-9 and hyphens, never starting
/// or ending with a hyphen, followed by zero padding and nothing else.
fn valid_name(bytes: &[u8]) -> Option<Name> {
    let name = Name::try_from(bytes).ok()?;
    let length = name.iter().position(|byte| *byte == 0).unwrap_or(NAME_BYTES);
    let (text, padding) = name.split_at(length);
    let allowed = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-';
    let ok = !text.is_empty()
        && text.iter().all(allowed)
        && text.first() != Some(&b'-')
        && text.last() != Some(&b'-')
        && padding.iter().all(|byte| *byte == 0);
    ok.then_some(name)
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

fn name_only(body: &[u8]) -> Option<Name> {
    valid_name(body)
}

fn name_and_address(body: &[u8]) -> Option<(Name, AccountAddress)> {
    // `valid_name` and `address` each require their exact length, so a short or
    // long body fails here.
    Some((valid_name(body.get(..NAME_BYTES)?)?, address(body.get(NAME_BYTES..)?)?))
}

fn data(name: &str, bytes: &[u8]) -> EventField {
    EventField { name: name.into(), value: EventValue::Data(bytes.to_vec()) }
}

fn reply(registry: &Registry, change: Change) -> MessageOutput {
    // Field names in ascending order, as the event field encoding requires.
    let (class, event_name, name, fields) = match change {
        Change::Registered(entry) => (
            REGISTERED_EVENT_CLASS,
            "registry.registered",
            entry.name,
            vec![
                data("name", &entry.name),
                data("owner", &address_bytes(entry.owner)),
                data("target", &address_bytes(entry.target)),
            ],
        ),
        Change::TargetSet(entry) => (
            TARGET_SET_EVENT_CLASS,
            "registry.target_set",
            entry.name,
            vec![
                data("name", &entry.name),
                data("owner", &address_bytes(entry.owner)),
                data("target", &address_bytes(entry.target)),
            ],
        ),
        Change::Transferred { name, from, to } => (
            TRANSFERRED_EVENT_CLASS,
            "registry.transferred",
            name,
            vec![
                data("from", &address_bytes(from)),
                data("name", &name),
                data("to", &address_bytes(to)),
            ],
        ),
        Change::Released { name, owner } => (
            RELEASED_EVENT_CLASS,
            "registry.released",
            name,
            vec![data("name", &name), data("owner", &address_bytes(owner))],
        ),
    };
    let Ok(fields_binary) = encode_event_fields(&fields) else {
        return MessageOutput::failure(INVALID_EVENT);
    };
    let mut output = MessageOutput::success(StateUpdate::FullReplace(registry.encode()));
    output.event_intents = vec![EventIntent {
        input_index: 0,
        kind: EventKind::External,
        event_class: class,
        event_name: event_name.into(),
        topics: vec![name.to_vec()],
        fields_binary,
    }];
    output
}

avm_contract_sdk::export_message_contract!(NameRegistry);

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(byte: u8) -> AccountAddress {
        AccountAddress { dapp_id: [byte; 32], account_id: [byte.wrapping_add(1); 32] }
    }

    fn name(text: &str) -> Name {
        let mut name = [0; NAME_BYTES];
        name[..text.len()].copy_from_slice(text.as_bytes());
        name
    }

    #[test]
    fn register_then_lookup_by_state_round_trip() {
        let mut registry = Registry::default();
        let change = registry.register(name("alice"), addr(1), addr(9)).unwrap();
        assert_eq!(
            change,
            Change::Registered(Entry { name: name("alice"), owner: addr(1), target: addr(9) })
        );
        let state = registry.encode();
        assert_eq!(state.len(), STATE_BYTES);
        assert_eq!(Registry::decode(&state), Some(registry));
    }

    #[test]
    fn a_taken_name_is_rejected_for_everyone_including_its_owner() {
        let mut registry = Registry::default();
        registry.register(name("alice"), addr(1), addr(9)).unwrap();
        assert_eq!(registry.register(name("alice"), addr(2), addr(8)), Err(NAME_TAKEN));
        assert_eq!(registry.register(name("alice"), addr(1), addr(8)), Err(NAME_TAKEN));
        assert_eq!(registry.entries.len(), 1);
    }

    #[test]
    fn only_the_owner_changes_a_name() {
        let mut registry = Registry::default();
        registry.register(name("alice"), addr(1), addr(9)).unwrap();
        let before = registry.encode();
        assert_eq!(registry.set_target(name("alice"), addr(2), addr(7)), Err(NOT_OWNER));
        assert_eq!(registry.transfer(name("alice"), addr(2), addr(2)), Err(NOT_OWNER));
        assert_eq!(registry.release(name("alice"), addr(2)), Err(NOT_OWNER));
        assert_eq!(registry.encode(), before);
    }

    #[test]
    fn an_unknown_name_cannot_be_changed() {
        let mut registry = Registry::default();
        assert_eq!(registry.set_target(name("ghost"), addr(1), addr(7)), Err(NAME_NOT_FOUND));
        assert_eq!(registry.transfer(name("ghost"), addr(1), addr(2)), Err(NAME_NOT_FOUND));
        assert_eq!(registry.release(name("ghost"), addr(1)), Err(NAME_NOT_FOUND));
    }

    #[test]
    fn set_target_changes_only_the_target() {
        let mut registry = Registry::default();
        registry.register(name("alice"), addr(1), addr(9)).unwrap();
        registry.set_target(name("alice"), addr(1), addr(7)).unwrap();
        assert_eq!(
            registry.entries,
            vec![Entry { name: name("alice"), owner: addr(1), target: addr(7) }]
        );
    }

    #[test]
    fn transfer_moves_control_to_the_new_owner() {
        let mut registry = Registry::default();
        registry.register(name("alice"), addr(1), addr(9)).unwrap();
        registry.transfer(name("alice"), addr(1), addr(2)).unwrap();
        assert_eq!(registry.set_target(name("alice"), addr(1), addr(7)), Err(NOT_OWNER));
        assert!(registry.set_target(name("alice"), addr(2), addr(7)).is_ok());
    }

    #[test]
    fn release_frees_the_name_and_the_slot_and_keeps_order() {
        let mut registry = Registry::default();
        for (text, owner) in [("a", 1), ("b", 2), ("c", 3)] {
            registry.register(name(text), addr(owner), addr(9)).unwrap();
        }
        // Releasing the first name must keep the others in registration order.
        registry.release(name("a"), addr(1)).unwrap();
        let names: Vec<Name> = registry.entries.iter().map(|entry| entry.name).collect();
        assert_eq!(names, vec![name("b"), name("c")]);
        assert!(registry.register(name("a"), addr(5), addr(9)).is_ok());
        let names: Vec<Name> = registry.entries.iter().map(|entry| entry.name).collect();
        assert_eq!(names, vec![name("b"), name("c"), name("a")]);
    }

    #[test]
    fn the_ninth_name_is_rejected_and_a_release_makes_room() {
        let mut registry = Registry::default();
        for index in 0..NAME_SLOTS {
            registry.register(name(&format!("n{index}")), addr(1), addr(9)).unwrap();
        }
        assert_eq!(registry.register(name("extra"), addr(1), addr(9)), Err(CAPACITY_EXHAUSTED));
        registry.release(name("n0"), addr(1)).unwrap();
        assert!(registry.register(name("extra"), addr(1), addr(9)).is_ok());
    }

    #[test]
    fn names_are_validated() {
        for good in ["a", "alice", "my-name-2", "0", &"x".repeat(32)] {
            assert!(valid_name(&name(good)).is_some(), "{good}");
        }
        for bad in ["", "Alice", "-a", "a-", "a b", "a.b", "a_b", "é"] {
            assert!(valid_name(&name(bad)).is_none(), "{bad}");
        }
        // Bytes after the zero padding begin are not allowed.
        let mut dirty = name("alice");
        dirty[31] = b'x';
        assert!(valid_name(&dirty).is_none());
        // Wrong length.
        assert!(valid_name(&[b'a'; 31]).is_none());
        assert!(valid_name(&[b'a'; 33]).is_none());
    }

    #[test]
    fn arguments_need_exact_length_and_a_nonzero_address() {
        let mut body = name("alice").to_vec();
        body.extend_from_slice(&address_bytes(addr(3)));
        assert_eq!(name_and_address(&body), Some((name("alice"), addr(3))));
        assert_eq!(name_and_address(&body[..95]), None);
        let mut long = body.clone();
        long.push(0);
        assert_eq!(name_and_address(&long), None);
        let mut zero = name("alice").to_vec();
        zero.extend_from_slice(&[0; ADDRESS_BYTES]);
        assert_eq!(name_and_address(&zero), None);
        assert_eq!(name_only(&name("alice")), Some(name("alice")));
        assert_eq!(name_only(&[0; NAME_BYTES]), None);
    }

    #[test]
    fn state_must_be_canonical() {
        let mut registry = Registry::default();
        registry.register(name("alice"), addr(1), addr(9)).unwrap();
        let good = registry.encode();
        assert!(Registry::decode(&good).is_some());
        assert_eq!(Registry::decode(&good[..STATE_BYTES - 1]), None);
        let mut reserved = good.clone();
        reserved[4] = 1;
        assert_eq!(Registry::decode(&reserved), None);
        let mut count = good.clone();
        count[0] = 9;
        assert_eq!(Registry::decode(&count), None);
        let mut stray = good.clone();
        stray[STATE_BYTES - 1] = 1;
        assert_eq!(Registry::decode(&stray), None);
        // Two slots with the same name.
        let mut twin = Registry::default();
        twin.entries.push(Entry { name: name("a"), owner: addr(1), target: addr(2) });
        twin.entries.push(Entry { name: name("a"), owner: addr(3), target: addr(4) });
        assert_eq!(Registry::decode(&twin.encode()), None);
    }

    #[test]
    fn the_empty_registry_state_decodes() {
        assert_eq!(Registry::decode(&Registry::default().encode()), Some(Registry::default()));
    }
}
