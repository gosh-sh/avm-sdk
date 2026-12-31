# Close a contract and transfer its balances

Use `self-destruct` on an AVM 1.2 network to close a MessageIsolated account.
The example [vault](../examples/contract-close/src/lib.rs) keeps the owner's
public key in its state. Only the owner can sign the external call to
`vault.close`. Its argument is a 64-byte address encoded as a hex string with
a `0x` prefix. Put the 32-byte DApp ID first, then the 32-byte account ID. Check the beneficiary before signing.
On an older network such a contract deploys, but the close fails with status 44
and the balances stay in it.

## Close from Rust

Enable the feature on your dependency:

```toml
avm-contract-sdk = { path = "sdk/crates/avm-contract-sdk", features = ["self-destruct"] }
```

Implement `Contract` for initialization and ordinary calls, then implement
`SelfDestructContract`. In `process_self_destruct_message`, check the caller
and method before returning:

```rust
SelfDestructOutput::SelfDestruct { beneficiary }
```

Use `MessageOutput::failure(status).into()` to reject a call. Export the
contract once with `avm_contract_sdk::export_self_destruct_contract!(Vault);`.
Closing is the only effect of the call. It cannot accompany a state update,
outbound intent, deferred message, event, mint, burn or upgrade. Initialization
and AccountBatch execution cannot close an account. System minters and accounts
of the DNS system DApp are protected.

## Balance, messages and address

- Choose a different address with both parts nonzero. After settlement and
  any delivery fee, the VM sends all remaining currencies in one credit.
  The credit runs no handler. It can arrive later. A frozen beneficiary
  burns the credit. An empty balance needs no transfer. If delivery would
  consume the entire balance or cannot be paid, the call fails.
- Success deletes the account and its event rings. A requested success
  callback has an empty result. A failed close leaves the account in place
  and ordinary failure charges apply.
- Value that arrives after the close, also a refund or the value of a callback,
  stays at the closed address and does not go to the beneficiary. Close only
  when no answer or payment is outstanding.
- Messages already accepted keep their order and expiry. Processing at the
  address stops for that block. Later deliveries follow the rules for an
  undeployed address until someone deploys there again. A new deployment
  starts with fresh state. Include an instance identifier in requests when
  a new instance must reject old work.

## Try it on the local stand

With the SDK tools and `jq` on your path, run this from the SDK directory:

```bash
bash examples/contract-close/close.sh
```

The script starts with a fresh state file and uses `--avm-version 1.2` on
every command. Earlier rules reject the close with status 44.
It builds the vault, deploys two instances, checks that paying itself fails, then closes the second
and checks that its address disappears and the first vault gains SHELL.
It then replays the stand history.
