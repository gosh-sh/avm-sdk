"""Bounded independent oracle for the six public SDK qualification journeys.

Test code only. No production AVM crate, stand output encoder or trie is used.
The primitive encodings come from the canonical encoding, the addressing
and account state rules, the Code Library and the event log schema.
This is neither a state backend nor a general transaction interpreter.
"""

import struct

from blake3 import blake3


def h(data):
    return blake3(data).digest()


def le(value, width):
    return value.to_bytes(width, "little")


def leb128(data, position):
    value = shift = 0
    while True:
        byte = data[position]
        position += 1
        value |= (byte & 0x7F) << shift
        shift += 7
        if byte < 0x80:
            return value, position


def function_count(wasm):
    """Entries of the module's function section, the deploy body's function_count."""
    assert wasm[:8] == b"\0asm\x01\0\0\0"
    position = 8
    while position < len(wasm):
        section = wasm[position]
        size, position = leb128(wasm, position + 1)
        if section == 3:
            return leb128(wasm, position)[0]
        position += size
    return 0


def publication_fee(code_len, functions):
    """Code Library publication fee in SHELL of a code deploy, by the fee rules."""
    units = -(-code_len // 40_960)
    estimate = 159_904 * units + 136 * (functions - min(functions, 256 * units))
    return 1000 * -(-estimate // 159_904)


def map_root(entries, width, compact):
    assert 0 < width <= 64 and len(entries) <= 32, "fixture bound exceeded"
    rows = sorted(entries.items())
    assert all(len(key) == width for key, _ in rows)
    prefix = b"AVM_MULTI_MAP_COMPACT_" if compact else b"AVM_MULTI_MAP_"
    suffix = b"_V1" if compact else b""

    def hashed(kind, data):
        return h(prefix + kind + suffix + le(width, 2) + data)

    def nibble(key, depth):
        return (key[depth // 2] >> (4 if depth % 2 == 0 else 0)) & 15

    def descend(items, depth):
        if depth == width * 2:
            assert len(items) == 1
            key, value = items[0]
            return hashed(b"LEAF", key + le(len(value), 4) + value)
        if compact:
            end = depth
            while end < width * 2 and nibble(items[0][0], end) == nibble(items[-1][0], end):
                end += 1
            if end != depth:
                path = bytearray((end - depth + 1) // 2)
                for index in range(end - depth):
                    path[index // 2] |= nibble(items[0][0], depth + index) << (4 if index % 2 == 0 else 0)
                return hashed(b"PATH", le(depth, 2) + le(end, 2) + path + descend(items, end))
        groups = {}
        for item in items:
            groups.setdefault(nibble(item[0], depth), []).append(item)
        bitmap = sum(1 << digit for digit in groups)
        return hashed(b"BRANCH", le(depth, 2) + le(bitmap, 2)
                      + b"".join(descend(groups[digit], depth + 1) for digit in sorted(groups)))

    return descend(rows, 0) if rows else hashed(b"EMPTY", bytes(2))


def account_image(selection, extra, data):
    assert len(selection) == 32 and len(data) <= 65540
    return (b"\0" + selection + le(len(extra), 2)
            + b"".join(le(key, 4) + le(value, 16) for key, value in sorted(extra.items()))
            + le(len(data), 4) + data)


def account_leaf(address, image, transaction_lt, storage_last_paid, due=0, unpaid=0):
    assert len(address) == 64
    return (address + h(image) + le(transaction_lt, 8) + b"\x01" + image[1:33]
            + le(image[0], 4) + le(storage_last_paid, 4) + le(due, 16) + le(unpaid, 1))


def event_bytes(source, tx_hash, lt, time, seq, kind, event_class, name, topics, fields):
    """Encode only the schema shapes used by these fixtures in canonical order.

    A word-list builder applies the documented raw canonical Cap'n Proto
    pointer offsets, struct trimming and composite-list layout independently.
    It has no parser, schema generation, RPC, far pointers or arbitrary types.
    """
    assert len(source) == 64 and len(tx_hash) == 32 and kind in (0, 1)
    assert len(fields) <= 7 and len(topics) <= 2
    assert [field[0] for field in fields] == sorted({field[0] for field in fields})

    def obj(data=(), children=()):
        data, children = list(data), list(children)
        while data and data[-1] == 0:
            data.pop()
        while children and children[-1] is None:
            children.pop()
        return ("struct", data, children)

    def blob(value, text=False):
        return ("bytes", value.encode() + b"\0" if text else value)

    def value(tag, data):
        if tag == "u64":
            return obj([2, data])
        if tag == "u128":
            return obj([4], [obj([data & ((1 << 64) - 1), data >> 64])])
        if tag == "data":
            return obj([7], [blob(data)])
        assert tag == "address" and len(data) == 64
        return obj([8], [obj([], [blob(data[:32]), blob(data[32:])])])

    members = [obj([], [blob(key, True), value(tag, data)]) for key, tag, data in fields]
    root = obj([lt, time | (seq << 32), kind, event_class],
               [blob(source[:32]), blob(source[32:]), blob(tx_hash), blob(name, True),
                ("pointers", [blob(topic) for topic in topics]), ("fields", members)])
    words = [0]

    def emit(pointer, item):
        if item is None:
            return
        start = len(words)
        offset = start - pointer - 1
        if item[0] == "bytes":
            data = item[1]
            words[pointer] = 1 | (offset << 2) | (2 << 32) | (len(data) << 35)
            padded = data + bytes((-len(data)) % 8)
            words.extend(int.from_bytes(padded[i:i + 8], "little") for i in range(0, len(padded), 8))
        elif item[0] == "struct":
            _, data, children = item
            if not data and not children:
                words[pointer] = 0xfffffffc  # canonical zero-sized struct
                return
            words[pointer] = (offset << 2) | (len(data) << 32) | (len(children) << 48)
            words.extend(data + [0] * len(children))
            for index, child in enumerate(children):
                emit(start + len(data) + index, child)
        elif item[0] == "pointers":
            children = item[1]
            words[pointer] = 1 | (offset << 2) | (6 << 32) | (len(children) << 35)
            words.extend([0] * len(children))
            for index, child in enumerate(children):
                emit(start + index, child)
        else:
            assert item[0] == "fields"
            children = item[1]
            words[pointer] = 1 | (offset << 2) | (7 << 32) | (len(children) * 2 << 35)
            words.append((len(children) << 2) | (2 << 48))
            words.extend([0] * (len(children) * 2))
            for index, (_, data, pointers) in enumerate(children):
                assert not data and len(pointers) == 2
                for slot, child in enumerate(pointers):
                    emit(start + 1 + index * 2 + slot, child)

    emit(0, root)
    return b"".join(le(word, 8) for word in words)


def decode_state(data):
    """Read only task-owned developer state; never expose its signing secrets."""
    assert data[:8] == b"AVMLSF01" and data[10:12] == bytes(2)
    position = 308

    def take(size):
        nonlocal position
        assert 0 <= size <= len(data) - position
        result = data[position:position + size]
        position += size
        return result

    def number(width=4):
        return int.from_bytes(take(width), "little")

    def vector():
        return take(number())

    def byte_map(width):
        count = number()
        assert count <= 32
        result = {}
        for _ in range(count):
            key, value = take(width), vector()
            assert key not in result
            result[key] = value
        return result

    contents = {"registry": byte_map(33), "code": byte_map(32), "abi": byte_map(32)}
    assert number() == 0, "all prefunded fixture accounts must have deployed"
    contents.update(accounts={}, account_leaves={})
    count = number()
    assert count in (2, 5, 7), "these journeys have two, five or seven complete accounts"
    for _ in range(count):
        address, claimed = take(64), take(32)
        lt, paid, due, unpaid = number(8), number(), number(16), number(1)
        image = vector()
        assert h(image) == claimed and address not in contents["accounts"]
        contents["accounts"][address] = image
        contents["account_leaves"][address] = account_leaf(address, image, lt, paid, due, unpaid)
    take(number() * 104)  # nonces: public replay also validates each signature/order
    assert number() == 0, "public fixture operations must drain the queue"
    receipts = number()
    take(receipts * 136)
    transcript = [vector() for _ in range(number())]
    assert len(transcript) == receipts
    times = [number() for _ in range(number())]
    assert len(times) == receipts
    assert number() == 0, "no private internal-message injection is allowed"
    contents["events"] = [vector() for _ in range(number())]
    contents["rings"] = {}
    for _ in range(number()):
        source, event_class, record = take(64), take(8), vector()
        key = h(b"AVM_INTERNAL_EVENT_RING_KEY" + source + event_class)
        assert key not in contents["rings"]
        contents["rings"][key] = record
    return contents, {"registry_root": data[172:204].hex(),
                      "internal_event_ring_root": data[204:236].hex()}, transcript, times


def verify_contents(actual, expected, claimed_roots, compact):
    assert actual.keys() == expected.keys()
    for field in expected:
        assert actual[field] == expected[field], "independent fixture content mismatch: " + field
    roots = {"account_state_root": map_root(expected["account_leaves"], 64, compact).hex(),
             "registry_root": map_root(expected["registry"], 33, compact).hex(),
             "internal_event_ring_root": map_root(expected["rings"], 32, compact).hex()}
    assert claimed_roots == roots, "independent fixture root mismatch"
    return roots


def batch_reserve_shells(current, operation_prices=True):
    return 2 if current and operation_prices else 1


def expected_journey(bundle, label, identities, transcript, times, current):
    """Construct the complete expected leaves from public fixture inputs.

    Only the signed deploy inputs supply their signature bytes for event
    message identities. Their complete unsigned headers/bodies are checked
    here; the public stand admission/replay checks signatures. No account,
    registry, event bytes, metadata or claimed root are used as an expectation.
    All times, transfers, rent sizes and transaction LTs below are fixed by the
    six journeys, not learned from a candidate or a saved successful run.

    Each external deploy creates its own DApp at dapp_id == account_id
    (the deploy address rule). The five application
    journeys also publish the wallet, the first contract of their DApp, which
    creates the sender there by an internal deploy. The four contract-b
    journeys also publish contract-a-v2; the wallet deploys it, and it deploys
    contract-b with the value of one forward, as designed.
    """
    labels = {"version-upgrade", "contract-b", "contract-batch-patch",
              "trap", "out-of-fuel", "invalid-event"}
    assert label in labels
    version = label == "version-upgrade"
    batch = label == "contract-batch-patch"
    operation_prices = "operator_cost=op_prices_v1;" in (bundle / "profiles/wasmtime-release-profile.v1").read_text()
    batch_reserve = batch_reserve_shells(current, operation_prices)
    failure = label in {"trap", "out-of-fuel", "invalid-event"}
    second = "contract-a-v2" if version else "contract-b-failure" if failure else label
    if version:
        names = ["contract-a-v1", second]
    else:
        names = ["contract-a-v1"] + ([] if batch else ["contract-a-v2"]) + [second, "wallet"]
    receiver_index = names.index(second)
    artifacts = [{key: (bundle / "examples" / name / "target/avm" / ("contract." + key)).read_bytes()
                  for key in ("wasm", "acab", "descriptor")} for name in names]
    # A patch message to message-isolated code (descriptor byte 0 is the
    # execution mode) in the sender's DApp takes the local-free route. It keeps
    # its attached reserve, the sender is debited once, and the successful
    # receiver gets the whole reserve (docs/fuel-and-fees.md, SDK 0.7.5).
    receiver_reserve = batch_reserve if batch and artifacts[receiver_index]["descriptor"][0] == 0 else 0
    codes = [h(item["wasm"]) for item in artifacts]
    descriptors = [h(item["descriptor"]) for item in artifacts]
    abis = [h(b"AVM_ABI" + item["acab"]) for item in artifacts]
    # The wallet creates its own package; every other code is in the package
    # that contract-a-v1 creates.
    creators = {"contract-a-v1", "wallet"}
    packages = [h(b"AVM_CODE_PACKAGE" + (code if name == "wallet" else codes[0])) for name, code in zip(names, codes)]
    selections = [h(b"AVM_CODE_SELECTION" + package + code + descriptor)
                  for package, code, descriptor in zip(packages, codes, descriptors)]
    user = bytes.fromhex(identities["user"])
    owner = bytes.fromhex(identities["package_owner"])
    developer = bytes.fromhex(identities["developer"])
    # The version journey deploys contract-a-v1 with the package owner as owner_id.
    owner_ids = [owner if version else user] + [user] * (len(names) - 1)
    # An ordinary external deploy creates its DApp originator: dapp_id ==
    # account_id (the deploy address rule).
    account_ids = [h(b"AVM_ACCOUNT_ID\0\0" + package + owner_id + le(len(name), 2) + name.encode() + h(b""))
                   for name, package, owner_id in zip(names, packages, owner_ids)]
    addresses = [account_id + account_id for account_id in account_ids]
    expected = {"accounts": {}, "account_leaves": {}, "registry": {},
                "code": dict(zip(codes, [a["wasm"] for a in artifacts])),
                "abi": dict(zip(abis, [a["acab"] for a in artifacts])), "events": [], "rings": {}}
    registry = expected["registry"]
    for index, (name, selection, package, code, descriptor, abi, artifact) in enumerate(
            zip(names, selections, packages, codes, descriptors, abis, artifacts)):
        if name in creators:
            registry[b"\x01" + package] = package + code + b"\x01" + owner + selection
        # In an application each code has its published account and the account made from it.
        count = (0 if index == 0 else 2) if version and current else 1 if version or name == "wallet" else 2
        registry[b"\x02" + selection] = selection + package + code + descriptor + artifact["descriptor"] + b"\0"
        registry[b"\x03" + selection] = selection + le(count, 8)
        registry[b"\x04" + code] = code + le(count, 8)
        registry[b"\x05" + selection] = selection + abi

    start = 1_800_000_000
    deploys = len(names)
    # Admission rejects a call under a key other than the owner key: the
    # user's upgrade and the external to the keyless batch receiver are no input.
    # An application block holds the external deploy, the two wallet sends with
    # their deploy and callback, contract-a-v2's deploy of contract-b with the
    # two payouts, and the forward with its delivery and callback.
    offsets = [1, 2, 4, 6, 7, 8] if version else (
        list(range(1, deploys + 1)) + [deploys + 1] * 3 + [deploys + 2] * 3
        + ([deploys + 3] * 2 if batch else [deploys + 3] * 4 + [deploys + 4] * 3))
    assert times == [start + offset for offset in offsets] and len(transcript) == len(offsets)

    def external(wire, destination, pubkey, nonce, at, method, body, deploy=False, extras=()):
        prefix = struct.pack("<BBHIQ", 1, 3 if deploy else 1, len(extras), len(body), method)
        prefix += le(1, 16) + le(nonce, 8) + le(at, 4) + le(at + 3600, 4)
        prefix += destination + pubkey + le(64, 2) + bytes(46)
        prefix += b"".join(le(key, 4) + le(value, 16) for key, value in extras) + body
        assert wire[:-64] == prefix and len(wire) == len(prefix) + 64, "public external fixture input differs"
        assert wire[-64:] != bytes(64)

    def init_event(index, address, message_id, lt, at):
        fields = [("account", "address", address), ("init_data_hash", "data", h(b"")),
                  ("owner", "data", owner_ids[index]), ("package", "data", packages[index]),
                  ("salt", "data", names[index].encode()), ("selected_code", "data", selections[index]),
                  ("ui_name", "data", b"")]
        expected["events"].append(event_bytes(address, message_id, lt, at, 0, 0,
            int.from_bytes(h(b"avm.account.init")[:8], "little"), "avm.account.init", [], fields))

    for index, transcript_index in enumerate((0, 2) if version else range(deploys)):
        artifact, name, address = artifacts[index], names[index], addresses[index]
        creator = name in creators
        body = b"ACDP" + le(0x17 if creator else 2, 2) + bytes(2)
        body += selections[index] + packages[index] + codes[index] + descriptors[index] + owner_ids[index] + h(b"")
        body += (owner if creator else bytes(32)) + abis[index]
        body += bytes(2) + le(len(name), 2) + bytes(4)
        functions = function_count(artifact["wasm"]) if current else 0
        body += le(len(artifact["wasm"]), 4) + le(len(artifact["descriptor"]), 4) + le(len(artifact["acab"]), 4)
        body += bytes(2) + le(functions, 2)
        body += name.encode() + artifact["wasm"] + artifact["descriptor"] + artifact["acab"]
        wire = transcript[transcript_index]
        external(wire, address, developer if creator else owner, 1, times[transcript_index], 0, body, deploy=True)
        if current:
            stamp = le(transcript_index + 1, 4) + b"\x71" * 34
            registry[b"\x09" + selections[index]] = selections[index] + stamp
            if creator:
                registry[b"\x08" + packages[index]] = packages[index] + stamp
        # An external deploy takes two logical times; its init event has the second.
        init_event(index, address, h(b"AVM_EXTERNAL_MESSAGE_ID" + wire), 5 if version and index else 2 * index + 2,
                   times[transcript_index])

    # `lt` is the account's last_trans_lt: the created_lt of the last message
    # its last transaction produced (an outbound message, callback or refund),
    # else that transaction's LT.
    def account(address, selection, ecc0, shells, extra, data, lt, paid):
        currencies = {2: shells, **extra}
        if ecc0:
            currencies[0] = ecc0
        image = account_image(selection, currencies, data)
        expected["accounts"][address] = image
        expected["account_leaves"][address] = account_leaf(address, image, lt, start + paid)

    # Config prices: publication=1000 per started unit of code, init=10, external
    # delivery=1, requested FUEL=1, callback=1, rent=canonical_image_bytes*elapsed_seconds.
    funded = [1_000_000 - ((publication_fee(len(item["wasm"]), function_count(item["wasm"]))
                            if current else 1000) + 10 + 1 + 1) for item in artifacts]
    if version:
        version_method = int.from_bytes(h(b"causal.a.version")[:8], "little")
        external(transcript[1], addresses[0], owner, 1, start + 2, version_method, b"")
        migration = b"avm-a-v2-migrate-state!!"
        for pos, pubkey, nonce, payload in ((3, owner, 2, b"avm-a-v2-migrate-state!?"),
                                          (4, owner, 3, migration)):
            body = b"ACUG" + selections[1] + codes[1] + le(len(payload), 4) + payload
            external(transcript[pos], addresses[0], pubkey, nonce, times[pos], 0xc2c6c51bc610249d, body)
        external(transcript[5], addresses[0], owner, 4, start + 8, version_method, b"")
        state = bytearray(72)
        if current:
            state[16:20] = b"V1MG"
            state[20:24] = le(24, 4)
            state[24:48] = migration
            state[48:72] = migration
        state[16] = 2 if current else 1
        account(addresses[0], selections[1] if current else selections[0], 0,
                funded[0] - 4 * 2 - (39 + 20 + 104) * 7, {}, bytes(state) + owner, 8, 8)
        account(addresses[1], selections[1], 0, funded[1], {}, bytes(72) + user, 5, 4)
        return expected

    # The internal deploys create the accounts in the wallet's DApp; their
    # account ids do not depend on the DApp.
    wallet = addresses[-1]
    first = wallet[:32] + account_ids[0]
    second_address = wallet[:32] + account_ids[receiver_index]
    deployer = None if batch else wallet[:32] + account_ids[1]
    value = [(0, 37), (7, 11)]

    def message(flags, method, fuel, lt, at, source, destination, header=b"", extra=(), body=b""):
        """A VM-produced internal message: header, callback (request) header, currencies, body."""
        return (struct.pack("<BBHI", 0, flags, len(extra), len(body)) + method + le(fuel, 16) + le(lt, 8)
                + le(at, 4) + bytes(4) + source + destination + header
                + b"".join(le(key, 4) + le(amount, 16) for key, amount in extra) + body)

    def deploy_body(index):
        """The deploy of a published selection: no code bytes, the user as owner_id."""
        name = names[index].encode()
        return (b"ACDP" + bytes(4) + selections[index] + packages[index] + codes[index] + descriptors[index]
                + user + h(b"") + bytes(66) + le(len(name), 2) + bytes(20) + name)

    ring = []

    def causal_events(tx_hash, lt, at, count, seq):
        """contract-b's two events of one valued delivery; the internal one enters its ring."""
        for kind, event_class, name, topics, fields in (
            (0, 0x71228a3dc1799631, "causal.a.forwarded", [second_address[32:]],
             [("count", "u64", count), ("destination", "address", second_address), ("value_ecc0", "u128", 37)]),
            (1, 0x127e58f93e9d40f8, "causal.a.state", [le(count, 8)],
             [("count", "u64", count), ("state", "data", le(count, 8) + bytes(64))]),
        ):
            event = event_bytes(second_address, tx_hash, lt, at, seq + kind, kind, event_class, name, topics, fields)
            expected["events"].append(event)
            if kind == 1:
                ring.append(event)
                key = h(b"AVM_INTERNAL_EVENT_RING_KEY" + second_address + le(event_class, 8))
                expected["rings"][key] = (b"AIER" + le(len(ring), 1) + bytes(3)
                                          + b"".join(le(len(item), 4) + item for item in ring))

    # The user signs one wallet.send per deploy: destination, method id 0, no
    # FUEL reserve on the local-free route, a callback request, no currencies
    # and the deploy. The deploy callback runs the wallet's handler, which
    # reports it in a wallet.callback event.
    send = int.from_bytes(h(b"wallet.send")[:8], "little")
    on_callback = h(b"wallet.callback")[:8]
    for nonce, index, target in ((1, 0, first), (2, receiver_index if batch else 1, second_address if batch else deployer)):
        wire, lt = deploys + 3 * nonce - 3, 2 * deploys + 5 * nonce - 3
        at, body = times[wire], deploy_body(index)
        args = target + bytes(24) + b"\x01\x00" + body
        external(transcript[wire], wallet, user, nonce, at, send, le(len(args), 4) + args)
        deploy = message(6, bytes(8), 0, lt, at, wallet, target, on_callback, (), body)
        assert transcript[wire + 1] == deploy, "complete VM-produced deploy differs"
        init_event(index, target, h(deploy), lt + 1, at)
        callback = message(1, on_callback, 1, lt + 2, at, target, wallet, h(deploy) + wallet + le(0, 4))
        assert transcript[wire + 2] == callback, "complete VM-produced deploy callback differs"
        expected["events"].append(event_bytes(wallet, h(callback), lt + 3, at, 0, 0,
            int.from_bytes(on_callback, "little"), "wallet.callback", [h(deploy)],
            [("extra", "data", b""), ("status_code", "u64", 0)]))
    if not batch:
        # As designed, contract-a-v2's causal.a.deploy (destination, method id
        # 0, no callback, the deploy) sends the deploy with the value of one
        # forward. contract-b's init counts that delivery and pays 1 of ECC 0
        # twice back; contract-a-v2's causal.a.version keeps each payout.
        wire, lt = deploys + 6, 2 * deploys + 12
        at, body = times[wire], deploy_body(receiver_index)
        args = second_address + bytes(16) + body
        external(transcript[wire], deployer, user, 1, at, int.from_bytes(h(b"causal.a.deploy")[:8], "little"),
                 le(len(args), 4) + args)
        deploy = message(2, bytes(8), 0, lt, at, deployer, second_address, b"", value, body)
        assert transcript[wire + 1] == deploy, "complete VM-produced deploy differs"
        init_event(receiver_index, second_address, h(deploy), lt + 1, at)
        causal_events(h(deploy), lt + 1, at, 1, 1)
        payouts = [message(0, h(b"causal.a.version")[:8], 0, lt + 2 + i, at, second_address, deployer, extra=[(0, 1)])
                   for i in (0, 1)]
        assert transcript[wire + 2:wire + 4] == payouts, "complete VM-produced payouts differ"
        # The deploy call pays one second of rent, delivery and requested FUEL.
        account(deployer, selections[1], 2, 1_000_000 - 10 - (39 + 3 * 20 + 104) - 2, {7: 0},
                le(1, 8) + bytes(64) + user, lt + 5, deploys + 3)
    published = {"contract-a-v1": bytes(72) + user, "contract-a-v2": bytes(72) + user,
                 "contract-batch-patch": le(65536, 4) + bytes(65536)}
    for index, name in enumerate(names[:-1]):
        account(addresses[index], selections[index], 0, funded[index], {}, published.get(name, bytes(128)),
                2 * index + 2, index + 1)
    # Each wallet.send pays one second of rent, delivery, requested FUEL and
    # the deploy callback.
    account(wallet, selections[-1], 0, funded[-1] - 2 * (39 + 20 + 32 + 3), {}, user, 2 * deploys + 10, deploys + 2)

    method_name = "causal.batch.patch" if batch else "causal.b.drain" if label in {"trap", "out-of-fuel"} else "causal.b.receive"
    method = h(method_name.encode())[:8]
    handler = bytes(8) if batch else h(b"causal.a.callback")[:8] if not failure else (
        h(b"causal.a.version")[:8] if label == "out-of-fuel" else le(0xc2c6c51bc610249d, 8))
    forward = second_address + method + handler
    pos, lt = (deploys + 6, 2 * deploys + 10) if batch else (deploys + 10, 2 * deploys + 17)
    at = times[pos]
    external(transcript[pos], first, user, 1, at, int.from_bytes(h(b"causal.a.forward")[:8], "little"), forward)
    delivered = struct.pack("<BBHI", 0, 0 if batch else 4, 2, 16) + method
    delivered += le(batch_reserve if batch else 0, 16) + le(lt + 2, 8) + le(at, 4) + bytes(4)
    delivered += first + second_address + (b"" if batch else handler) + le(0, 4) + le(37, 16) + le(7, 4) + le(11, 16) + b"\x42" * 16
    assert transcript[pos + 1] == delivered, "complete VM-produced message differs"
    sender = bytearray(le(1, 8) + bytes(64))
    # The sender is prefunded with ECC 0 and currency 7 next to its SHELL,
    # pays the init fee of its deploy and rent from its deploy to the forward.
    sender_shells = 1_000_000 - 10 - (39 + 3 * 20 + 104) * (2 if batch else 3) - 2 - (batch_reserve if batch else 1)
    if batch:
        receiver = le(65536, 4) + le(1, 8) + bytes(65528)
        # The forward at lt + 1 produced the delivery at lt + 2.
        account(first, selections[0], 63, sender_shells, {7: 29}, bytes(sender) + user, lt + 2, deploys + 3)
        account(second_address, selections[receiver_index], 37, 1_000_000 - 10 - (39 + 20 + 65540) + receiver_reserve, {7: 11},
                receiver, lt + 3, deploys + 3)
    else:
        status = {"trap": 30, "out-of-fuel": 31, "invalid-event": 44}.get(label, 0)
        callback = struct.pack("<BBHI", 0, 1, 2 if failure else 0, 0 if failure else 16) + handler
        callback += le(1, 16) + le(lt + 4, 8) + le(at, 4) + bytes(4)
        callback += second_address + first + h(delivered) + first + le(status, 4)
        callback += le(0, 4) + le(37, 16) + le(7, 4) + le(11, 16) if failure else b"\x99" * 16
        assert transcript[pos + 2] == callback, "complete VM-produced callback differs"
        if failure:
            # The failed delivery leaves the state of the receiver's init.
            receiver = le(1, 8) + bytes(120)
        else:
            sender[8:16], sender[20:24], sender[24:40], sender[40:72] = le(1, 8), le(16, 4), b"\x99" * 16, h(delivered)
            receiver = le(2, 8) + first + le(37, 16) + le(1, 4) + le(7, 4) + le(11, 16) + method + le(16, 4) + b"\x42" * 4
            causal_events(h(delivered), lt + 3, at, 2, 0)
        account(first, selections[0], 100 if failure else 63, sender_shells,
                {7: 40 if failure else 29}, bytes(sender) + user, lt + 5, deploys + 4)
        # The receiver keeps the value of its deploy less the two payouts and
        # pays rent from its deploy to the forward. Its delivery at lt + 3
        # produced the callback at lt + 4.
        account(second_address, selections[receiver_index], 35 if failure else 72,
                1_000_000 - 10 - (39 + 3 * 20 + 128), {7: 11 if failure else 22}, receiver, lt + 4, deploys + 4)
    return expected
