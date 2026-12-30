//! The example contract of work in slices (`contract-deferred-slices` of
//! avm-test-harness): its entrypoints run natively, and the test plays the
//! account's inbox as specs/avm-vm/message-queue.md "Deferred Self-Messages" and
//! the callback rules define it.

#![cfg(feature = "deferred-self")]

use avm_contract_sdk::decode_message_input;
use avm_contract_sdk::encode_deferring_message_output;
use avm_contract_sdk::DeferringContract;
use avm_contract_sdk::MaybeDeferred;
use avm_contract_sdk::MessageOutput;
use avm_contract_sdk::StateUpdate;

#[path = "../../../examples/contract-deferred-slices/src/lib.rs"]
mod contract;

use contract::DeferredSlices;

const START: u64 = 0x8e75_28f4_0e8f_7cc7;
const RESUME: u64 = 0x1016_103c_418c_4233;
const RUN: u64 = 0x260d_bb3c_0888_45cc;
const RESULT: u64 = 0xf676_f5d2_320a_1365;
const INVALID_INPUT: u32 = 1402;
const BUSY: u32 = 1403;
const NOTHING_TO_RESUME: u32 = 1404;
/// `VM_WASM_OUT_OF_FUEL` (specs/avm-vm/errors.md).
const OUT_OF_FUEL: u32 = 31;

/// DApp id and account id of the account and of a stranger.
const ACCOUNT: [u8; 64] = [0x51; 64];
const STRANGER: [u8; 64] = [0x61; 64];

struct Account {
    state: Vec<u8>,
    /// The deferred message in the inbox: `method_id`.
    waits: Option<u64>,
    /// The blocks that executed a slice.
    slices: u32,
}

fn header(length: usize, flags: u8, method_id: u64, body: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0; length];
    bytes[1] = flags;
    bytes[4..8].copy_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
    bytes[8..16].copy_from_slice(&method_id.to_le_bytes());
    bytes
}

fn external(flags: u8, method_id: u64, body: &[u8]) -> Vec<u8> {
    let mut bytes = header(192, flags | 1, method_id, body);
    bytes[0] = 1;
    bytes[48..112].copy_from_slice(&ACCOUNT);
    bytes[112..144].fill(0x33); // pubkey
    bytes[144] = 64; // signature_len
    bytes.extend_from_slice(body);
    bytes.extend_from_slice(&[0x91; 64]);
    bytes
}

fn internal(source: [u8; 64], flags: u8, method_id: u64, section: &[u8]) -> Vec<u8> {
    let mut bytes = header(176, flags, method_id, &[]);
    bytes[48..112].copy_from_slice(&source);
    bytes[112..176].copy_from_slice(&ACCOUNT);
    bytes.extend_from_slice(section);
    bytes
}

/// The ordinary reply to the account about its own message.
fn callback(status: u32) -> Vec<u8> {
    internal(ACCOUNT, 1, RESULT, &[&[9; 32][..], &ACCOUNT, &status.to_le_bytes()].concat())
}

impl Account {
    fn deploy() -> Self {
        let mut body = vec![0; 288];
        body[..4].copy_from_slice(b"ACDP");
        body[136..168].fill(0x31); // owner_id
        let mut account = Self { state: Vec::new(), waits: None, slices: 0 };
        account.execute(&external(2, 0, &body)).unwrap();
        assert_eq!(account.state[..32], [0x31; 32]);
        account
    }

    /// Executes one message. A failure commits nothing.
    fn execute(&mut self, message: &[u8]) -> Result<(), u32> {
        let is_external = message[0] == 1;
        let caller = if is_external {
            [&[0; 64][..], &[0x33; 32]].concat()
        } else {
            [&message[48..112], &[0; 32]].concat()
        };
        let bytes = [
            b"ACMI",
            &[0; 48][..],
            &[u8::from(is_external), 0, 0, 0, 0, 0, 0, 0],
            &caller,
            &ACCOUNT,
            &[0x44; 32], // selected_code_id
            &[0; 8 + 2], // FullReplace, extra_count
            &u32::try_from(self.state.len()).unwrap().to_le_bytes(),
            &self.state,
            &u32::try_from(message.len()).unwrap().to_le_bytes(),
            message,
            &[0; 4], // no event results
        ]
        .concat();
        let input = decode_message_input(&bytes).unwrap();
        let output = if input.message.is_deploy() {
            DeferredSlices::init(input)
        } else {
            DeferredSlices::process_message(input)
        };
        encode_deferring_message_output(&output).expect("the output encodes");
        self.commit(output)
    }

    fn commit(&mut self, output: MaybeDeferred<MessageOutput>) -> Result<(), u32> {
        let deferred = output.deferred_outbound_index();
        let output = output.output();
        if output.status_code != 0 {
            return Err(output.status_code);
        }
        let Some(StateUpdate::FullReplace(state)) = &output.state_update else {
            panic!("the example replaces its data");
        };
        self.state.clone_from(state);
        assert_eq!(output.outbound_intents.len(), usize::from(deferred.is_some()));
        if deferred.is_some() {
            assert_eq!(self.waits, None, "one deferred message waits at a time");
            assert_eq!(output.callback_intents[0].outbound_index, 0);
            assert_eq!(output.callback_intents[0].handler_method_id, RESULT);
            self.waits = Some(output.outbound_intents[0].method_id);
        }
        Ok(())
    }

    /// The next block consumes the deferred message; its callback follows.
    fn block(&mut self) {
        assert_eq!(self.waits.take(), Some(RUN));
        self.execute(&internal(ACCOUNT, 1 << 5, RUN, &[])).unwrap();
        self.slices += 1;
        self.execute(&callback(0)).unwrap();
    }

    /// The next block consumes the deferred message, whose execution fails.
    fn failing_block(&mut self) {
        assert_eq!(self.waits.take(), Some(RUN));
        self.slices += 1;
        self.execute(&callback(OUT_OF_FUEL)).unwrap();
    }

    fn call(&mut self, method_id: u64, words: &[u64]) -> Result<(), u32> {
        let body = words.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<_>>();
        self.execute(&external(0, method_id, &body))
    }

    fn done(&self) -> u64 {
        u64::from_le_bytes(self.state[48..56].try_into().unwrap())
    }

    fn checksum(&self) -> &[u8] {
        &self.state[56..64]
    }

    fn mark(&self) -> u8 {
        self.state[64]
    }
}

/// The result of `total` rounds in one slice.
fn whole(total: u64) -> Account {
    let mut account = Account::deploy();
    account.call(START, &[total, total]).unwrap();
    account.block();
    account
}

#[test]
fn work_runs_one_slice_per_block_to_the_result_of_one_call() {
    let mut account = Account::deploy();
    account.call(START, &[25, 10]).unwrap();
    assert_eq!((account.done(), account.mark()), (0, 1), "the first slice waits");
    for done in [10, 20, 25] {
        account.block();
        assert_eq!(account.done(), done);
        assert_eq!(account.mark() == 1, account.waits.is_some(), "the mark tells what waits");
    }
    assert_eq!((account.slices, account.waits), (3, None));
    assert_eq!(account.checksum(), whole(25).checksum());
    assert_ne!(account.checksum(), whole(24).checksum());
    account.call(START, &[5, 5]).unwrap();
}

#[test]
fn the_mark_refuses_a_second_chain_while_a_slice_waits() {
    let mut account = Account::deploy();
    account.call(START, &[25, 10]).unwrap();
    assert_eq!(account.call(START, &[1, 1]), Err(BUSY));
    assert_eq!(account.call(RESUME, &[1]), Err(BUSY));
    account.block();
    assert_eq!(account.call(START, &[1, 1]), Err(BUSY));
    assert_eq!(account.done(), 10);
}

#[test]
fn a_failed_slice_is_reported_and_the_work_goes_on_with_smaller_ones() {
    let mut account = Account::deploy();
    assert_eq!(account.call(RESUME, &[10]), Err(NOTHING_TO_RESUME));
    account.call(START, &[25, 10]).unwrap();
    account.block();
    account.failing_block();
    assert_eq!(
        (account.done(), account.mark(), account.waits),
        (10, 0, None),
        "the finished slice is kept, the mark is cleared and nothing waits"
    );
    assert_eq!(account.call(RESUME, &[0]), Err(INVALID_INPUT));
    account.call(RESUME, &[5]).unwrap();
    for done in [15, 20, 25] {
        account.block();
        assert_eq!(account.done(), done);
    }
    assert_eq!((account.mark(), account.waits), (0, None));
    assert_eq!(account.checksum(), whole(25).checksum());
    assert_eq!(account.call(RESUME, &[5]), Err(NOTHING_TO_RESUME));
}

#[test]
fn only_the_deferred_message_of_the_account_runs_a_slice() {
    let mut account = Account::deploy();
    account.call(START, &[25, 10]).unwrap();
    let before = account.state.clone();
    for message in [
        internal(STRANGER, 0, RUN, &[]),
        internal(ACCOUNT, 0, RUN, &[]),
        internal(STRANGER, 0, RESULT, &[]),
        internal(STRANGER, 0, START, &[]),
        external(0, RUN, &[]),
        external(0, RESULT, &[]),
    ] {
        assert_eq!(account.execute(&message), Err(INVALID_INPUT));
    }
    assert_eq!(account.state, before);
}
