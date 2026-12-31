# Long work in slices: a message to itself for a later block

One call has a FUEL limit, and a block has a time limit. Work that is longer than
that is done in slices: the contract does a part, sends itself a message and does
the next part when the message arrives.

An ordinary message of a contract to itself may execute in the same block. A
**deferred** one never does: it executes in a later block than the one that sends
it. Between two slices the block goes on with other accounts, and your contract
serves the messages that arrived before the next slice.

Deferred messages need a network with AVM 1.1 or later. The local stand of this SDK
supports them. On a network with AVM 1.0.1 the call that sends one fails with
status 44; see [AVM versions of a network](network.md#avm-versions-of-a-network).

## Send one

Enable the feature in `Cargo.toml` and keep the other settings of the dependency:

```toml
avm-contract-sdk = { path = "sdk/crates/avm-contract-sdk", features = ["deferred-self"] }
```

Implement `DeferringContract` instead of `Contract`. Its entrypoints return
`MaybeDeferred<MessageOutput>`. Finish the output as usual, then add the message:

```rust
fn process_message(input: MessageInput<'_>) -> MaybeDeferred<MessageOutput> {
    let output = MessageOutput::success(StateUpdate::FullReplace(input.state.to_vec()));
    let next = DeferredMessage { fuel_fee_shells: 0, extra: vec![], method_id: RUN, body: vec![] };
    output.defer_to_self(&input, next, Some(RESULT)) // or `output.into()` to send none
}
avm_contract_sdk::export_deferring_contract!(MyContract);
```

- `defer_to_self` takes no destination. The message always goes to the contract
  itself.
- An output carries one deferred message at most. A second `defer_to_self` does
  not compile. The output may carry any number of ordinary messages beside it.
- `Some(RESULT)` requests a callback: the method `RESULT` receives the outcome of
  the deferred message, also when it fails. Pass `None` for no callback. `init`
  cannot request one.
- `init` may send a deferred message, so a contract can begin its work when it is
  deployed.
- With the feature `event-rings` the deferred message may declare event reads: add
  an entry whose `outbound_index` is `output.outbound_intents.len()` before you call
  `defer_to_self`.

An `AccountBatch` contract also implements `DeferringBatchContract` and exports
itself with `export_deferring_batch_contract!`. There the call names the input of
the batch that sends the message: `output.defer_to_self(&input, input_index, next)`.
A batch requests no callbacks, so it learns of a failed slice only from its own
bookkeeping.

A contract that mints or burns with the `system-mint`, `contract-burn` or
`mint-burn` entrypoints, or that can close itself with `self-destruct`, cannot
send a deferred message in this version. Neither can the `Handlers` that the
contract builder generates from `avm-contract.toml`:
implement `DeferringContract` yourself.

## What you can rely on

- The message executes in a later block, never in the one that sends it. It is not
  promised which block: under load it may take several.
- Messages that were in front of it execute first. Every message that arrives after
  it executes after it, whoever sends it.
- One deferred message of an account waits at a time. A call that sends another one
  while the first waits fails with status 66, `VM_DEFERRED_MESSAGE_WAITS`, and
  nothing of that call is stored. The call that receives the waiting message may
  send the next one.
- Its fees are those of an ordinary message of the contract to itself. A value that
  you attach leaves the balance when the message is sent.

**Other contracts of the same DApp cannot call your contract inside the same block
while such a message waits.** Their calls are not lost: they stand behind the
deferred message and execute in a later block. A contract that defers a message in
every block therefore never answers a contract of its DApp within one block. Put
long work into a contract of its own when others need fast answers from this one.

## The example

[`contract-deferred-slices`](../examples/contract-deferred-slices/README.md) computes a checksum over a number of rounds that is too
large for one call.

| Method | Sent by | Effect |
|---|---|---|
| `slices.start` (`total`, `per_slice`) | the owner | begins the work and sends the first slice |
| `slices.run` | the contract, deferred | does one slice and sends the next one |
| `slices.result` | the callback of a slice | clears the mark after a failure |
| `slices.resume` (`per_slice`) | the owner | goes on after a failure |

### Keep your own mark

No input tells a contract that a deferred message waits. The example keeps a mark in
its data. It is set with the output that sends a slice and cleared with the last
one:

```rust
fn go_on(mut self, input: &MessageInput<'_>) -> MaybeDeferred<MessageOutput> {
    self.waiting = self.done < self.total;
    if !self.waiting {
        return self.store().into();
    }
    let next = DeferredMessage {
        fuel_fee_shells: 0, // execution inside the own DApp is free
        extra: Vec::new(),
        method_id: RUN_METHOD_ID,
        body: Vec::new(),
    };
    self.store().defer_to_self(input, next, Some(RESULT_METHOD_ID))
}
```

While the mark is set, `slices.start` and `slices.resume` answer with the error
`busy` of the contract. Without the mark they would fail with status 66.

### Accept a slice only from yourself

Anybody can send your contract a message with the method id of a slice. The network
sets the deferred mark only on a message of a contract to itself, so one check is
enough:

```rust
(RUN_METHOD_ID, None) if message.is_deferred() => {
    work.run_slice();
    Ok(work.go_on(input))
}
```

### Recover from a failed slice

A slice that runs out of FUEL, traps or returns an error stores nothing. Its
message is consumed, no next slice was sent, and the mark is still set: without a
recovery the contract would stay `busy` for ever. The callback reports it:

```rust
(RESULT_METHOD_ID, Some(callback)) => {
    if callback.status_code != 0 {
        work.waiting = false;
    }
    Ok(work.store().into())
}
```

The finished slices are kept. The owner calls `slices.resume` with a smaller
`per_slice`, and the work goes on where it stopped. Do not send a failed slice again
unchanged from the callback: if it fails for a reason that stays, the contract
repeats it for ever.

A successful slice also gets its callback. It may arrive after the next slice was
sent, so the example changes nothing on status 0.

## Before you upgrade the code

The code that is active when a deferred message executes receives it, also when an
older version sent it. Keep the feature `deferred-self` and the method of the slice
in the new version, or upgrade only while nothing waits: code that is built without
the feature cannot read a deferred message, and the call fails.

Give the message a FUEL reserve in `fuel_fee_shells` when an upgrade to an
`AccountBatch` contract that accepts paid messages may happen while it waits.
