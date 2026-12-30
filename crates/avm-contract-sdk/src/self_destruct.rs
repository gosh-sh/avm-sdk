//! Optional self-destruct output for an ordinary MessageIsolated contract.

use crate::{AccountAddress, Contract, MessageInput, MessageOutput};

pub(crate) const SELF_DESTRUCT_OUTPUT_LEN: usize = 89;

/// The result of processing a message in a self-destruct-capable contract.
pub enum SelfDestructOutput {
    /// An ordinary execution output.
    Message(MessageOutput),
    /// Request removal of this account and transfer its remaining balances.
    SelfDestruct { beneficiary: AccountAddress },
}

impl From<MessageOutput> for SelfDestructOutput {
    fn from(output: MessageOutput) -> Self {
        Self::Message(output)
    }
}

/// A MessageIsolated guest whose message entrypoint may request self-destruct.
///
/// The init export still calls [`Contract::init`].
pub trait SelfDestructContract: Contract {
    fn process_self_destruct_message(input: MessageInput<'_>) -> SelfDestructOutput;
}

/// Encodes the fixed guest output for self-destruct.
///
/// The node validates beneficiary identity, eligibility and funding. The output
/// carries no state update or other guest effect.
pub fn encode_self_destruct_output(beneficiary: AccountAddress) -> [u8; SELF_DESTRUCT_OUTPUT_LEN] {
    let mut bytes = [0; SELF_DESTRUCT_OUTPUT_LEN];
    bytes[..4].copy_from_slice(b"ACMO");
    bytes[8] = 1 << 6;
    bytes[25..57].copy_from_slice(&beneficiary.dapp_id);
    bytes[57..].copy_from_slice(&beneficiary.account_id);
    bytes
}

/// Exports an ordinary MessageIsolated init and a self-destruct-capable message
/// entrypoint. Enable the `self-destruct` feature and use the macro once.
#[macro_export]
macro_rules! export_self_destruct_contract {
    ($contract:ty) => {
        $crate::export_self_destruct_contract!(
            $contract,
            arena_bytes = $crate::DEFAULT_GUEST_ARENA_BYTES
        );
    };
    ($contract:ty, arena_bytes = $arena_bytes:expr) => {
        $crate::export_message_contract!(@exports $contract, $arena_bytes, dispatch_self_destruct_message);

        #[cfg(not(target_arch = "wasm32"))]
        const _: fn() = || {
            let _ = <$contract as $crate::SelfDestructContract>::process_self_destruct_message;
        };
    };
}

#[cfg(test)]
mod tests {
    use super::{encode_self_destruct_output, AccountAddress, SelfDestructOutput};

    #[test]
    fn encodes_exclusive_success_and_the_complete_beneficiary() {
        let address = AccountAddress { dapp_id: [0x12; 32], account_id: [0x34; 32] };
        let mut expected = b"ACMO\x00\x00\x00\x00\x40".to_vec();
        expected.extend([0; 16]);
        expected.extend([0x12; 32]);
        expected.extend([0x34; 32]);
        assert_eq!(encode_self_destruct_output(address).as_slice(), expected);
    }

    #[test]
    fn ordinary_contract_failure_stays_a_message_output() {
        let status = 1_234;
        let output = crate::MessageOutput::failure(status);
        let SelfDestructOutput::Message(output) = output.into() else {
            panic!("ordinary output must retain its status and effects");
        };
        assert_eq!(output, crate::MessageOutput::failure(status));
    }
}
