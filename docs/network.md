# From the local stand to a network

The local stand and a network node run the same contract code under the same
execution rules, so a contract that works on the stand is deployed to a
network with the same build artifacts. This page lists the steps, links to
the details, and says what you can and cannot read back from a network in
this release.

## Before you start

You need:

- the contract's `contract.wasm`, `contract.acab` and `contract.descriptor`
  from `avm-contract-build build`; see [Getting Started](getting-started.md#build-a-contract);
- the name of the network, `--network shellnet`, or the HTTP API base URL of a
  node, for example `--endpoint http://10.0.0.1:8600`, and its
  API token file if the node requires one; pass it with
  `--token-file <path>`. The commands below use `--endpoint "$AVM_NODE"`; on
  shellnet write `--network shellnet` instead;
- ed25519 key files: one that signs the deploy, the owner key that will sign
  calls and, to publish new code, a package-owner key. A key file holds the
  32-byte secret seed as 64 hex digits, or JSON
  `{"public": "<hex>", "secret": "<hex>"}`. Keep these files private;
- a way to send SHELL to the new address with an internal message, for
  example from a wallet contract, because an external message carries no
  value; on shellnet the [SHELL minter](#get-test-shell) sends it;
- optionally, the HTTP base URL of a Block Manager, to attribute your
  messages to it; see [Block Manager attribution](#block-manager-attribution).

The commands sign for the network execution configuration of your bundle and
its Wasmtime profile. Pass `--network-id <hex>` if the network uses another
network id.

## AVM versions of a network

The local stand defaults to AVM 1.1. Pass `--avm-version 1.2` on every command for a new state file to use the AVM 1.2 fee scale. The amounts in
the commands of these guides are in [base units](fuel-and-fees.md#fee-units)
and are enough under AVM 1.1 and 1.2: 100,000 SHELL for the address of a deploy
and 1 SHELL for the FUEL reserve of a message. A call that reads about 64 KiB of
state needs more, for example 10 SHELL. An external message spends its whole
reserve, also the part that its FUEL did not need. Check the rules of your
destination before you choose other amounts.

These points differ on AVM 1.0.1:

- A contract with the feature `deferred-self` deploys, but a call that sends a
  [deferred message](deferred-messages.md) fails with status 44
  (`VM_ABI_OUTPUT_MALFORMED`) and stores nothing.
- An ordinary message that sends the amount zero of a currency that the sender
  does not hold is refused; AVM 1.1 leaves the amount out.
- A trap inside the WASM code, such as an access outside the memory, is charged
  with a part of the FUEL budget. AVM 1.1 charges the whole budget of the call;
  see [FUEL and SHELL](fuel-and-fees.md#traps-that-cost-the-whole-budget). A
  Rust panic, an integer overflow included, costs the FUEL used on both.

## Step 1: test everything on the local stand

Deploy, call and upgrade the contract on the stand first, with the same
`init` data and the same owner key layout, and check its events there; see
[Events](events.md#read-events-on-the-local-stand) and
`avm-local-stand inspect --account` in the [tooling guide](tooling-preview.md#inspect-abi-and-account-state).
On shellnet you can then read the account and its events back from the Block
Manager; see [Shellnet](#shellnet).

## Step 2: quote the address

```bash
avm-local-stand network-deploy --endpoint "$AVM_NODE" \
  --wasmtime-profile "$AVM_PROFILE" --key deployer.key \
  --package-owner-key package-owner.key \
  --wasm target/avm/contract.wasm --acab target/avm/contract.acab \
  --descriptor target/avm/contract.descriptor \
  --salt-hex 01 --init-json null --fuel-fee-shells 1000000000 --quote-address
```

`--quote-address` sends nothing. It prints the `address`, `package_id`,
`selected_code_id` and `code_hash` of the deploy. Pass `--owner-id <hex>` when
the owner key differs from the deploy key; it defaults to the public key of
`--key`.

## Step 3: fund the address

Send SHELL to the quoted address with an internal message; on shellnet,
[get test SHELL](#get-test-shell) from the minter. Fund the whole
pre-execution charge before deploying: the deploy's `fuel_fee_shells`, the
account initialization fee and, for new code, the
[code publication fee](fuel-and-fees.md#code-publication-fee). An unfunded or
underfunded deploy is refused and not charged.

## Step 4: deploy

Repeat the same command without `--quote-address`. With
`--package-owner-key` or `--no-package-owner` the deploy publishes new code and completes in
[three phases](contract-deploy.md#publish-new-code-the-three-phase-deploy):
`init` runs 120 seconds of block time after the block that published the
code is final. With `--committed` it deploys another account over code that is
already published, at once.

Code is published once per network, whoever publishes it: the package and
code ids come only from the `wasm`, `acab` and `descriptor`, so the same build
gives the same ids for every developer. A deploy that carries code already
published is refused with `VM_CODE_ALREADY_EXISTS` and charges nothing, while
its message is still `consumed`.

Choose the deploy by whether this exact build is published on the network:

- Publish (`--package-owner-key`) when nobody has deployed this exact `wasm`,
  `acab` and `descriptor` there yet: the first deploy of a changed contract,
  or any deploy on a new or reset network. You are the first publisher.
- Publish with `--no-package-owner` instead of `--package-owner-key` for a new
  package without an owner, such as the DNS name package.
- Name the published code (`--committed`) only with evidence that this exact
  selection is published on that network, for example an account you know of
  that is active there with the `code_hash` that `--quote-address` prints.
- Without that evidence, publish: a publish of code that is already
  published is refused without charge. An inactive account does not tell you
  why it is inactive: the code may already be published, `init` may have
  failed, the account may lack funds, or the publication may still be in
  progress. Do not infer the reason from a wait that ends without an active
  account.

With `--network`, the command confirms the deploy through a Block Manager of
that network, and with `--bm-endpoint` through the named one, by
`GET /v2/account`. Before the send it reads the account and does
not send to an address whose account is already active. After the message is
`consumed` it reads the account every 2 seconds until it is active with the
deploy's code hash, for at most 600 seconds. The limit also bounds the name
resolution, every connection, write and read of each read, and each read
takes at most 15 seconds in all. A three-phase deploy needs about two minutes of them. It adds a
`confirmation` field to its output:

| `confirmation.status` | Meaning |
| --- | --- |
| `desired_state_active` | The account is active with the deploy's code hash: the state the deploy asked for. A deploy of the same code by someone else gives the same state, so it does not prove that this message made it. |
| `already_active` | The account was already active before the send, with the `code_hash` shown; the deploy was not sent. |
| `other_code` | The account is active with another `code_hash`. |
| `not_confirmed` | The account was not active with the deploy's code at the last read. The deploy may still complete; read the account again. The network may also have refused it, for example a deploy of code that is already published; the reads cannot tell. |
| `read_failed` | The last read of the account failed; its `error` says why. The deploy may have completed; read the account again. |

The output keeps the `outcome` of the send with every status but
`already_active`, which has none because nothing was sent, so you can read
the message status again as in [step 6](#step-6-check-the-outcome). The node's
status log has both a 10-minute age limit and a capacity limit. After a long
confirmation it may no longer know the message. The
command exits with status 0 only when the message is `consumed` and, with
`--network` or `--bm-endpoint`, the confirmation is `desired_state_active`. It exits with
status 3 when the message `status` is `unknown`, and otherwise with status 2.
Do not resend a deploy that exits with status 2 or 3 before reading the
account. Without `--network` and `--bm-endpoint` the command does not confirm: for new code,
`consumed` then means the first phase only, and you read the account until
it is `active`; see [Read accounts and events](#read-accounts-and-events).

## Step 5: call the contract

```bash
avm-local-stand network-call --endpoint "$AVM_NODE" \
  --wasmtime-profile "$AVM_PROFILE" --key owner.key \
  --address "$CONTRACT_ADDRESS" --acab target/avm/contract.acab \
  --method causal.a.version --args-json null --fuel-fee-shells 1000000000 > call.json
```

Only the contract's [owner key](owner-key-and-external-calls.md) can call it
externally. Other people reach it with internal messages from their own
wallets.

## Step 6: check the outcome

`network-deploy` and `network-call` print an `outcome` with the
`message_hash` and the message `status`. See
[statuses and errors](statuses-and-errors.md) for each status and what to do.
To read the status again later, ask the node that queued the message. That
is the node in the outcome's `url`, which can differ from your `--endpoint`
after a redirect to the producer; pass the `url` without its trailing
`/v2/avm/messages` as the endpoint:

```bash
STATUS_NODE="$(jq -r '.outcome.url | sub("/v2/avm/messages$"; "")' call.json)"
MESSAGE_HASH="$(jq -r .outcome.message_hash call.json)"
avm-local-stand network-status --endpoint "$STATUS_NODE" --message-hash "$MESSAGE_HASH"
```

The status `unknown` with exit status 3 means that the node does not know the
message or did not name its outcome. It does not mean that the message failed:
a block can have executed it. Read the account before you send anything again;
see [when the status is `unknown`](statuses-and-errors.md#when-the-status-is-unknown).

All options are in the [CLI reference](cli-reference.md#network-client).

### Caller-supplied host connections

Host applications can call `avm_network_client::submit_external_through` and
`message_status_through` from the SDK's [host libraries](host-libraries.md).
Each exchange asks the connector to open the
specified origin by an absolute deadline. An application can authenticate the
server with its own TLS roots over a relayed byte stream. The application
terminates TLS and applies the I/O deadline to both directions of the stream.

A producer address without a scheme inherits the current request's scheme.
An HTTPS submission follows only HTTPS producer origins. On a producer
redirect the client sends the original signed bytes and BM token, if supplied,
and reads status by the original message hash. A transport error of the message
itself leaves the outcome unknown, and a `502` or `504` that no node named is
`unknown` at once; a status read without an answer is repeated,
and the `status` is `unknown` when no node names an outcome in time. The status reader reports local ingress observations such as
`queued` and `consumed`. Finality comes from the finalized chain.

## Several nodes

`--network` gives the commands the nodes that this SDK lists, and `--endpoint`
takes your own list, `<url>[,<url>...]`. The command begins with one node: of a
network, one that the message hash chooses; of your list, the first. The next
node gets the same signed bytes when a node:

- refuses the connection, is not reached in 15 seconds, or has a wrong
  certificate;
- closes the connection or gives no answer;
- answers `403`, `404`, `429` or `5xx` without an error code of a node;
- says that it takes no messages, or refuses this one for now with
  `RATE_EXCEEDED` or `TOO_MANY_LARGE_REQUESTS`. A producer that another node
  named gets it again after a pause;
- names no producer to resend to;
- has queued the message and then fails three status reads in a row;
- names a producer that fails in one of these ways.

After each round of the list the command waits, from 0.5 up to 8 seconds or as
long as the last node told, and
stops at `expire_at`. A refusal such as `QUEUE_OVERFLOW` ends the send at once:
every node leads to the same producer.

The same bytes execute at most once, because a nonce is used once. When one
node may have taken the message without telling its outcome and another one
refuses it, for example with `NonceReplay`, the first can have executed it. The
status is then `unknown` with exit status 3: read the account before you build
a new message. With a single `--endpoint` a failed connection ends the
command, as before.

`network-status` with several nodes asks them until one says `consumed`, which counts
before `queued`. A `failed` of one node is then `unknown`.

## Block Manager attribution

A Block Manager (BM) serves the network to its users. When your external
message carries a BM attribution token, the network counts each of your
messages that executes successfully and pays its fee toward that BM's reward.
The token is the BM's signed certificate, the same for all its users for its
lifetime; it does not change what your message does or costs.

Pass the BM's HTTP or HTTPS base URL to `network-deploy` or `network-call`
with `--bm-endpoint`, for a node with an `http://` or an `https://` URL:

```bash
avm-local-stand network-call --endpoint "$AVM_NODE" --bm-endpoint "$AVM_BM" \
  --wasmtime-profile "$AVM_PROFILE" --key owner.key \
  --address "$CONTRACT_ADDRESS" --acab target/avm/contract.acab \
  --method causal.a.version --args-json null --fuel-fee-shells 1000000000
```

On networks that require a ticket the command asks the BM for one and
opens a session with the node. Give several BMs as `--bm-endpoint "$BM1,$BM2"`
to try the next one if a BM cannot answer. A node can also require the BM's
attribution token. The message itself goes to the node at `--endpoint`.
On shellnet send without `--bm-endpoint` for now; see [Shellnet](#shellnet).

## Shellnet

Shellnet is the public test network. [Shellnet: deployed contracts](shellnet.md)
lists the contracts deployed there. Its AVM values:

| Value | Shellnet |
|---|---|
| Nodes, sends and message status | `--network shellnet`: the Block Keepers' HTTPS APIs `https://shellnet-0.testbk.ackinacki.org` to `https://shellnet-4.testbk.ackinacki.org` |
| Block Managers (`--bm-endpoint`, optional) | `https://shellnet.ackinacki.org`, `https://shellnet1.ackinacki.org` |
| Account and event reads | `https://shellnet.ackinacki.org`: `GET /v2/account` and GraphQL `POST /graphql` |
| Network id (`--network-id`) | The bundle's default, 32 bytes of `0x22`: omit the option |
| API token (`--token-file`) | Not needed: sends, status and reads take no token |

For now send without `--bm-endpoint`: messages with a BM token
are currently queued but not executed on shellnet, a known issue under
investigation. `--network shellnet` sends without a token unless a node
requires one.

Check which Block Managers the network accepts. Use
`--bm-endpoint` when a node given with `--endpoint` requires an attribution
token or a ticket; `--network` alone gets one from the Block Managers above when
a node requires it, and is enough for
[deploy confirmation](#step-4-deploy).
Account and event reads use `https://shellnet.ackinacki.org`.

Send messages with `--network shellnet`. A Block Keeper
that does not produce the message's thread answers with the producer's host
name, and the command resends the message there over HTTPS. The Block Manager
at `https://shellnet.ackinacki.org` serves reads, not sends: it answers
`404` to `/v2/avm/messages`.

Shellnet has three minters, each in its own DApp
(`dapp_id = account_id`):

| Currency | ECC id | Account id | Who may call |
|---|---|---|---|
| NACKL | 1 | `0c645e8bb3606e494feaabc3c5b185afd572c0b60936030477fcc84cf5d2f812` | Only its owner key |
| SHELL | 2 | `51f87c509122d9596d67f96e05f84bfdeb506ffa7cd70426a2d9109be3409896` | Anyone, with any key |
| NACKL, SHELL, USDC | 1, 2, 3 | `f722f0ad15ae9cca1e32dd9bb34cd0b89617d3554d0813d6651c8321169ffdd7` (`shellnet.mint_ecc`, see [Shellnet: deployed contracts](shellnet.md#nackl-shell-and-usdc-from-the-ecc-minter)) | Anyone, with any key |

Only these accounts mint on shellnet; no other network designates them.

### Get test SHELL

The SHELL minter's one method, `shellnet.mint`, mints SHELL and sends it in
one internal message to the `destination` you name, also to an address that
has no contract yet: the SHELL then waits there for your deploy. Sign the call
with any key file; the minter pays for the call itself. The minter's ABI is
[`examples/wallet/shellnet-shell-minter.acab`](../examples/wallet/shellnet-shell-minter.acab).

```bash
MINTER=51f87c509122d9596d67f96e05f84bfdeb506ffa7cd70426a2d9109be3409896
avm-local-stand network-call --network shellnet \
  --wasmtime-profile "$AVM_PROFILE" --key any.key \
  --address "$MINTER:$MINTER" \
  --acab examples/wallet/shellnet-shell-minter.acab --method shellnet.mint \
  --args-json '{"destination": "<dapp_id>:<account_id>", "amount": 100000000000000,
                "fuel_fee_shells": 1000000000, "method_id": 6078889363790058313}' \
  --fuel-fee-shells 1000000000 > mint.json
```

- `amount` is the SHELL the destination receives, in base units, here
  100,000 SHELL; give it as a JSON number.
- `fuel_fee_shells` is the FUEL reserve of the minter's message, never 0 for a
  destination in another DApp; 1 SHELL is enough. Sent to an address without a contract it buys
  nothing and burns, so the address receives exactly `amount`.
- `method_id` is the method the message calls, never 0. A destination without
  a contract does not run it; for a deployed contract name a method that
  accepts value, here `wallet.receive` of the wallet example:
  `RECEIVE_METHOD_ID` `0x545c8dab459b5349` in
  [`examples/wallet/src/lib.rs`](../examples/wallet/src/lib.rs), in decimal
  6078889363790058313. A deployed contract that does not know the method
  fails the call, and the SHELL goes back to the minter.
- `amount` and `method_id` can exceed 2^53: build the JSON with a tool that
  keeps 64-bit integers exact, such as Python's `json`. `jq` 1.6 rounds them.

A request the minter cannot serve, for example `method_id = 0` or an invalid
address, is still `consumed` but sends nothing. Check the balance as below.

### Read accounts and events

`GET /v2/account?account_id=<hex>&dapp_id=<hex>` on
`https://shellnet.ackinacki.org` returns the account's last finalized state in
`boc`, base64. For an AVM account the decoded bytes start with `02000000`,
followed by fixed-width little-endian fields; an option is the byte `0`, or
the byte `1` and its value; a list is its `u64` length and its items:

| Field | Encoding |
|---|---|
| account hash | 32 bytes |
| account id | 32 bytes |
| storage used bytes | `u32` |
| storage last paid | `u32`, block time |
| storage due payment | option of `u128` |
| last transaction logical time | `u64` |
| balances | list of `u32` ECC id and `u128` amount |
| init code hash | option of 32 bytes, equal to the code hash |
| state | `u32`: `0` no code (a code deploy account), `1` active, `2` frozen and then its 32-byte account hash |
| code hash | option of 32 bytes: present for state `1` and for a frozen account, absent for state `0` |
| data hash | option of 32 bytes, present: the BLAKE3 hash of the data |
| data | option of a list of bytes, present |

An address without an AVM account answers `404`, or with a TVM account of the
same id, whose `boc` is a bag of cells starting with `b5ee9c72`. Treat any
other payload as an error, not as a missing account, and so a payload whose
fields disagree with this table or a truncated bag of cells. The wallet
example's [`shellnet_read.py`](../examples/wallet/shellnet_read.py) decodes
the account and prints JSON; it checks the layout and the bag of cells
header but not the BLAKE3 data hash.
[`account-readback-vectors.json`](../examples/wallet/account-readback-vectors.json)
holds valid and malformed payloads with their expected decoding, the same
that `network-deploy` checks, and `test_shellnet_read.py` runs them:

```bash
python3 examples/wallet/shellnet_read.py account https://shellnet.ackinacki.org "<dapp_id>:<account_id>"
python3 -I examples/wallet/test_shellnet_read.py
```

The events of finalized blocks are in the GraphQL query
`blockchain { avm_events }` on `https://shellnet.ackinacki.org/graphql`. It
filters by `src_dapp_id`, `src_account`, `event_class`, `event_name`, `kind`
(`EXTERNAL` or `INTERNAL`) and an inclusive `time_from`/`time_to` range in
block seconds, combined by AND, and pages with `first`/`after` and
`last`/`before` in ascending `chain_order`, 50 events per page by default.
Each event has `chain_order`, `block_id`, `tx_hash`, `lt`, `time`, `seq`,
`kind`, `event_class`, `event_name`, `src_dapp_id`, `src_account`, `topics`
and `fields`, a list of `name`, `type` and `value`:

```bash
curl -s https://shellnet.ackinacki.org/graphql -H 'Content-Type: application/json' \
  -d '{"query": "{ blockchain { avm_events(src_account: \"<account_id>\", first: 10) { pageInfo { hasNextPage endCursor } edges { node { time event_name fields { name type value } } } } } }"}'
```

A deploy shows as the event `avm.account.init` of the new account, with its
`account`, `package`, `selected_code`, `owner`, `salt` and `init_data_hash`.
An account id can exist in more than one DApp: filter by both `src_dapp_id`
and `src_account`. A query returns one page; follow `pageInfo` to read the
rest.
`python3 examples/wallet/shellnet_read.py events <reader> <dapp_id:account_id> <event_name> [<cursor>]`
prints the events of one address and name that the Block Manager serves when
it answers, all pages, after the cursor when given, and
`shellnet_read.py cursor <reader> <dapp_id:account_id> <event_name>` prints
the cursor of the last one: take it before you send a message to read only
the events that come after it. It stops on an event of another address or
name, on events out of `chain_order` and on a page that does not advance the
cursor. Paging is not a guarantee of complete delivery: an event that the
Block Manager archives later, for example from a block it receives late, can
sort below a cursor you already passed and is then not returned after it.

### Quickstart: mint, deploy, call, read

[`examples/wallet/shellnet-quickstart.sh`](../examples/wallet/shellnet-quickstart.sh)
runs the whole path with the wallet example and new random keys in its work
directory:

1. quotes the wallet address (`network-deploy --quote-address`);
2. mints 100,000 SHELL to it and waits until `/v2/account` shows them;
3. deploys the wallet over its code, which is already published on shellnet
   (`--committed`), and waits until the account is `active` with the quoted
   code hash;
4. mints 10 SHELL to the deployed wallet, whose `wallet.receive` keeps
   them, and checks the balance;
5. takes the cursor of the wallet's last `wallet.callback` event and sends
   100 base units of SHELL from the wallet to itself with a callback (`wallet.send`);
6. reads the one new `wallet.callback` event of the wallet from GraphQL and
   checks that the delivery's status code is 0.

```bash
export AVM_SHELLNET_WORK="$HOME/avm-shellnet-run-1"
bash examples/wallet/shellnet-quickstart.sh
```

It needs the bundle's `avm-contract-build`, `avm-local-stand` and profile, as
the [wallet example](../examples/wallet/README.md) does, plus `jq` and
Python 3.11+. `AVM_SHELLNET_WORK` keeps the keys and every command's JSON
output; a new directory gives new keys and a new wallet. The messages go
straight to a node of shellnet without BM attribution. Leave `AVM_SHELLNET_BM` unset for
now: messages with a BM token are currently queued but not executed on shellnet, a known issue under investigation. The account and event checks always read
`https://shellnet.ackinacki.org`.

Set `AVM_SHELLNET_PUBLISH=1` when this exact wallet build is not published on
the network yet, as after you change the wallet or on a new network: the
deploy then publishes the code, in three phases that take about two minutes.

## What you can read from a network today

| What | Available in this release |
|---|---|
| Send a deploy or a call | Yes: `network-deploy`, `network-call` (`POST /v2/avm/messages`) |
| Status of a message you sent | Yes: `network-status` (`GET /v2/avm/messages/{message_hash}`), from the node that queued it, for at most 10 minutes |
| Account state, balance or code | On shellnet: the Block Manager's `GET /v2/account`, see [Read accounts and events](#read-accounts-and-events) |
| Events | On shellnet: the Block Manager's GraphQL `blockchain { avm_events }` |

Use the message status this way:

- Ask the node that queued the message, the one in the outcome's `url`.
  Another node answers that it does not know the message, and the node that
  queued it forgets it after 10 minutes, after a restart, or earlier when its
  status log is full. The command then reports `unknown`, also for a message
  that a block executed.
- `consumed` means a block executed the message. That block can still be
  discarded before it is final. Its effects, the account state and the
  events, are final once the Block Manager shows them.
- `consumed` does not tell whether the contract succeeded. Read the account
  or the events, or request a callback, to see the result.
- To confirm that a deploy completed, give `network-deploy` the
  `--bm-endpoint`, or read the account until it is `active`.
