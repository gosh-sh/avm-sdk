# Message statuses and common errors

This page collects the results you meet most often and what to do about each.
The local stand prints JSON on stdout. An error result has
`"status": "error"` and an `error` text; a deploy to an unfunded address
has `"status": "precondition"`. The network commands print an
`outcome` object; see the [CLI reference](cli-reference.md#network-client)
for its fields.

## Network message statuses

`network-call` and `network-deploy` wait for the outcome of the message and
report one of these `status` values:

| `status` | Meaning | What to do |
|---|---|---|
| `consumed` | A block of the destination thread consumed the message. That block can still be discarded before it is final | Nothing. For a deploy of new code, `consumed` covers the first phase only; see [contract deploy](contract-deploy.md#deploy-on-a-network) |
| `not_final` | Still queued 10 seconds after `expire_at`: its outcome is not known | Ask again later with `network-status` at the node that queued it. A node removes an expired message from its queue only when the next message arrives for the same thread |
| `failed` | The message left the queue without being consumed; `error.code` is the node's code, for example `MESSAGE_REJECTED` with `error.message` `AccountKeyNotAllowed` or `NonceReplay` | Find `error.message` in the tables below |
| `refused` | The node refused the message when it was sent; for example `INVALID_MESSAGE` whose `error.message` ends with `ExternalValueNotAllowed` for an external that carries value | Find `error.message` in the tables below |
| `unknown` | The node accepted the message, but no node said what became of it until 10 seconds after `expire_at`; or a gateway in front of the node answered the send with `http_status` 502 or 504 and may have passed the message on. A block can have executed it | Do not send a new message yet. Read the destination account first; see [when the status is `unknown`](#when-the-status-is-unknown) |

The commands exit with status 0 only for `consumed`, with status 3 for
`unknown` and with status 2 otherwise. They follow the node's
`WRONG_PRODUCER`, `NOT_BLOCK_PRODUCER` and `THREAD_MISMATCH` answers to the
producer of the destination thread by themselves.

`network-status` reads the status once. It reports `queued`, `consumed`,
`failed` or `unknown`. Only the node that queued the message knows it, for at
most 10 minutes; any other node, or the same node after a restart or later,
answers with `http_status` 404 and the command reports `unknown`. See
[what you can read from a network](network.md#what-you-can-read-from-a-network-today).

### When the status is `unknown`

`unknown` is not a failure. The node that took the message no longer knows it,
or it did not answer, for example during a restart, or a gateway in front of
the node answered in its place. The message can have executed. The outcome's
`advice` field repeats what to do:

1. Read the destination account and compare it with its state before the
   message: a balance, a value of your contract or its events. See
   [read accounts and events](network.md#read-accounts-and-events).
2. If the account shows the effect, the message executed. You are done.
3. If the account does not show it and `expire_at` has not passed, you can
   send the same message again: repeat the command with the same `--nonce`,
   `--created-at` and `--expire-at`. Without these options `created_at` is
   `expire_at` minus 300 seconds. The same bytes execute at most once. The
   error `NonceReplay` then means that this nonce is already used, normally
   by the first send: read the account again.
4. If `expire_at` has passed and the account still does not show the effect,
   wait until the network has finalized blocks later than `expire_at`, read
   the account once more, and only then send a new message.

A new message sent too early is a second message: both can execute, and a
payment is then made twice. This script keeps the values that build the same
message and stops for a check when the outcome is not known:

```bash
CREATED="$(date +%s)"
send_once() {
  avm-local-stand network-call --endpoint "$AVM_NODE" \
    --wasmtime-profile "$AVM_PROFILE" --key owner.key \
    --address "$CONTRACT_ADDRESS" --acab target/avm/contract.acab \
    --method causal.a.version --args-json null --fuel-fee-shells 1000000000 \
    --nonce "${CREATED}000" --created-at "$CREATED" --expire-at "$((CREATED + 300))"
}

code=0
send_once > call.json || code=$?
case "$code" in
  0) echo "executed" ;;
  3) jq -r .outcome.advice call.json   # read the account before anything else
     exit 3 ;;
  *) jq .outcome call.json             # failed, refused or not_final
     exit "$code" ;;
esac
```

When the connection breaks while the message itself is sent, the command
prints an error that starts with `POST` instead of an `outcome` and exits with
status 2. The node can have taken the message, so its outcome is unknown too:
follow the same steps.

## Refused external messages

These errors refuse an external call or deploy before it runs. A refused
message is not charged and its nonce stays unused. The same reasons appear
on the network and on the local stand.

| Error | Cause | What to do |
|---|---|---|
| `AccountKeyNotAllowed` | The message is not signed by the destination's [owner key](owner-key-and-external-calls.md), or the account has no owner key | Sign with the owner key (`--key` on a network, `--identity` on the stand). Reach a contract without an owner key with internal messages |
| `NonceReplay` | The nonce is not above the last nonce accepted for this destination and key | For `network-call`, use a higher `--nonce`, or omit it so that the command uses the current time in milliseconds. `network-deploy` always signs nonce 1, so repeating a deploy from the same key to the same address is always a replay |
| `ExternalValueNotAllowed` | The external message carries currency | Send no value with an external. Fund accounts with an internal message, or with `fund-user` on the stand |
| `cannot pay the external: RouteRequiresFee` | `--fuel-fee-shells` is zero | Give the message a non-zero FUEL reserve |
| `cannot pay the external: InsufficientBalance` | The destination cannot pay the message. For a deploy, the funding at its address does not cover `fuel_fee_shells`, the account initialization fee and, for a new selection, the publication fee | Fund the address for the whole charge; see [FUEL and SHELL](fuel-and-fees.md) |

On the local stand these reasons appear inside the error text, for example:

```json
{
  "error": "call rejected canonical operation: local external ingress rejection: AccountKeyNotAllowed",
  "status": "error"
}
```

## Local stand deploy results

| Result | Cause | What to do |
|---|---|---|
| `"error": "funding_required"`, exit status 2 | The deploy address holds no funding; the result's `address` is the exact address | Fund that address with `fund-user`, then repeat the same `deploy` |
| `code deploy destination account exists` | The address is already an active account | Change the `--salt-hex` or the `init` data to get a new address, or call the existing account |

## Execution statuses

These VM statuses come from a message that a block processed for its
destination account. A failed
execution keeps none of its effects. An external call that reached execution
is still committed with its charge and its spent nonce. On the local stand,
`call` exits with status 2 and prints `"error": "execution_failed"` and the
`status_code`:

```json
{"status":"error","error":"execution_failed","status_code":43,"state_committed":true,"receipt":{"charged_shells":"2631", ...}}
```

(Fields of the real output selected with `jq`.)

| Status | Name | Cause | What to do |
|---|---|---|---|
| 12 | `VM_ACCOUNT_FROZEN` | The destination account is frozen and the internal message does not unfreeze it. It fails before WASM, pays the fixed rejection fee of 3,000,000 FUEL and changes nothing in the account | Pay the account's due storage rent with a message that unfreezes it; see [storage rent](runtime-limits.md#storage-rent) |
| 21 | `VM_CODE_DISABLED` | Reserved. The bundled stand and shellnet execute `AccountBatch` code and do not return this status | Nothing |
| 30 | `VM_WASM_TRAP` | The WASM trapped: a panic, an integer overflow or a linear-memory stack overflow | Fix the panic or trap; use `checked_*` for input that can overflow and `wrapping_*` to wrap on purpose, see [arithmetic](concepts.md#arithmetic); size the stack from complete tests, see [contract memory](contract-memory.md) |
| 31 | `VM_WASM_OUT_OF_FUEL` | The FUEL budget ran out | Raise `fuel_fee_shells` up to the message cap or do less work per call; see [runtime limits](runtime-limits.md#fuel-and-failure-diagnostics) |
| 33 | `VM_WASM_STACK_LIMIT` | The WASM stack limit was exceeded, for example by deep recursion | Bound the recursion depth |
| 42 | `VM_ABI_INPUT_TOO_LARGE` | The contract input exceeds its cap: 1048576 bytes for a message input, without the account data it carries, or 6291456 bytes for an `AccountBatch` input, account state included | Send a smaller message body; see [runtime limits](runtime-limits.md#state-output-and-deploy-body-are-different-limits) |
| 43 | `VM_ABI_OUTPUT_MISSING` | The contract returned no output, for example because building it failed: a wrong state output mode, an event field list with unsorted or repeated names, outbound event reads that break the [declaration rules](events.md#read-internal-events-in-a-contract), or an output that does not fit the contract's arena next to the input. The input of `init` carries the module, so a deploy fails this way when the arena was measured with a smaller module | Check the required state output mode and the output construction result; measure the contract again, see [when the module grows](contract-memory.md#when-the-module-grows) |
| 44 | `VM_ABI_OUTPUT_MALFORMED` | The output is invalid, for example an event with an invalid or reserved name, a deploy whose `avm.account.init` event exceeds 500 bytes, a malformed [burn intent](../examples/ecc-burner/README.md#burn-api), or a burn intent in `init`. Older nodes also return this status for output using internal event reads or burns when those features are unavailable | Check the [event limits](events.md#event-limits) and the [ECC burner example](../examples/ecc-burner/README.md#burn-api) |
| 45 | `VM_ABI_OUTPUT_TOO_LARGE` | The output is too large, for example an event above its limits, or an outbound message body or callback result above `max_body_size` | See [event limits](events.md#event-limits) and [runtime limits](runtime-limits.md#state-output-and-deploy-body-are-different-limits) |
| 50 | `VM_STATE_TOO_LARGE` | The account state exceeds its size limit | See [runtime limits](runtime-limits.md#state-output-and-deploy-body-are-different-limits) |
| 54 | `VM_EVENT_LIMIT_EXCEEDED` | The internal events of the call would exceed the account's limits | Use fewer `event_class` values with `EventKind::Internal`, or smaller internal events; see [event limits](events.md#event-limits) |
| 56 | `VM_INSUFFICIENT_BALANCE` | The reserve does not cover the initial memory before execution, or compute FUEL plus the memory payment after it. A [burn](../examples/ecc-burner/README.md#burn-api) above the contract's balance of the currency, or of a currency it does not hold, also returns it; nothing is burned | Raise `fuel_fee_shells`; see [memory payment](fuel-and-fees.md#memory-payment). Burn at most the balance that `MessageInput.extra` shows |
| 59 | `VM_MINT_NOT_ALLOWED` | The output carries a mint intent that the network does not allow: from `init`, or for an account, code or currency that the network configuration does not designate | Only the shellnet SHELL minter mints; fund local stand accounts with `fund-user`; see [known limitations](known-limitations.md#execution) |
| 66 | `VM_DEFERRED_MESSAGE_WAITS` | The call sends a deferred message to itself while an earlier one still waits; nothing of the call is stored | Keep a mark in the account data while a message waits; see [deferred messages](deferred-messages.md#keep-your-own-mark) |

Statuses of 1000 and above are your contract's own errors, declared in
`[[abi.errors]]` of its `avm-contract.toml`; `avm-contract-build abi` lists
them. The local stand's `call` reports them as it reports a VM status: it
exits with status 2 and prints `"error": "execution_failed"` with the
status in `status_code`. For contract A returning status 1000:

```json
{"status":"error","command":"call","error":"execution_failed","status_code":1000,"state_committed":true,"receipt":{"charged_shells":"2631", ...},"detail":"..."}
```

Read the status with `jq`:

```bash
jq -r '.status_code' call.json
```

The call is committed and charged like any failed call. A caller contract
receives the status in its callback.

## Code deploy errors

| Error | Cause | What to do |
|---|---|---|
| `VM_CODE_ALREADY_EXISTS` | The deploy carries module bytes whose code is already committed | Deploy over the committed code instead; see [contract deploy](contract-deploy.md#deploy-over-committed-code) |
| `VM_DEPLOY_FAILED` | The module failed admission validation; nothing commits and the publication fee is burnt | Build the module with the matching `avm-contract-build` and check it on the local stand first |
