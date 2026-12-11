#!/usr/bin/env python3
"""Read an AVM account or AVM events from a shellnet Block Manager.

usage: shellnet_read.py account <reader-url> <dapp_id:account_id>
       shellnet_read.py events <reader-url> <dapp_id:account_id> <event_name> [<cursor>]
       shellnet_read.py cursor <reader-url> <dapp_id:account_id> <event_name>

`account` prints the account read back by `GET /v2/account` as JSON: its
state (`absent`, `no_code`, `active` or `frozen`), its balances by ECC id,
its code hash and its last transaction logical time. It rejects a payload
that does not follow the documented layout, but it does not check the data
hash, which is BLAKE3 and not in the Python standard library. `events`
prints the `blockchain { avm_events }` rows of one source address and event
name that the Block Manager serves now, all pages, after `cursor` when given;
`cursor` prints the cursor of the last such row, or null, to read only the
rows that come after it. Paging is not a guarantee of complete delivery: an
event that the Block Manager archives later below the cursor is not returned
after it.

`python3 -I test_shellnet_read.py` checks the account decoding against
`account-readback-vectors.json`, the vectors of the SDK's network client.
"""

import base64
import json
import sys
import urllib.parse
import urllib.request


# Every SDK HTTP request names the SDK: shellnet's front answers 403 to the
# default Python user agent.
USER_AGENT = "avm-sdk/0.7.0"


def fetch(url, body=None, timeout=30):
    headers = {"Accept": "application/json", "User-Agent": USER_AGENT}
    if body is not None:
        headers["Content-Type"] = "application/json"
    request = urllib.request.Request(url, data=body, headers=headers)
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()


def decode_account(payload):
    """The AVM account payload of `/v2/account`: the tag 02000000, then fixed-width
    little-endian fields; an option is a 0 byte or a 1 byte and its value, a
    list is its u64 length and its items."""
    offset = 0

    def take(size):
        nonlocal offset
        if offset + size > len(payload):
            raise ValueError("truncated AVM account payload")
        offset += size
        return payload[offset - size:offset]

    def number(size):
        return int.from_bytes(take(size), "little")

    def option(read):
        tag = number(1)
        if tag not in (0, 1):
            raise ValueError("malformed AVM account payload")
        return read() if tag else None

    def malformed(consistent):
        if not consistent:
            raise ValueError("malformed AVM account payload")

    if take(4) != b"\x02\x00\x00\x00":
        raise ValueError("not an AVM account payload")
    account_hash = take(32).hex()
    account_id = take(32).hex()
    storage_bytes = number(4)
    storage_last_paid = number(4)
    storage_due = option(lambda: number(16))
    last_trans_lt = number(8)
    balances = {str(number(4)): str(number(16)) for _ in range(number(8))}
    init_code_hash = option(lambda: take(32).hex())
    state = number(4)
    malformed(state in (0, 1, 2))
    if state == 2:
        take(32)  # the frozen account hash
    code_hash = option(lambda: take(32).hex())
    data_hash = option(lambda: take(32))  # BLAKE3 of the data, not checked here
    data = option(lambda: take(number(8)))
    # The code hash is present exactly for a state other than 0 (a frozen
    # account keeps it) and equals the init code hash; the data hash and the
    # data are present; nothing follows the data.
    malformed(offset == len(payload) and init_code_hash == code_hash
              and (state != 0) == (code_hash is not None)
              and data_hash is not None and data is not None)
    return {
        "state": {0: "no_code", 1: "active", 2: "frozen"}[state],
        "account_hash": account_hash, "account_id": account_id,
        "balances": balances, "code_hash": code_hash,
        "last_trans_lt": last_trans_lt, "storage_bytes": storage_bytes,
        "storage_last_paid": storage_last_paid,
        "storage_due_payment": None if storage_due is None else str(storage_due),
        "data": None if data is None else data.hex(),
    }


def native_account(payload):
    """Whether `payload` is a native account's bag of cells whose header and
    length agree: one root, no absent cells, and exactly the root list, the
    optional index, the cells and the optional checksum after the header."""
    if len(payload) < 6 or payload[:4] != b"\xb5\xee\x9c\x72":
        return False
    flags, offset = payload[4], payload[5]
    size = flags & 7
    if flags & 0x18 or not 1 <= size <= 4 or not 1 <= offset <= 8:
        return False
    header = payload[6:6 + 3 * size + offset]
    rest = payload[6 + 3 * size + offset:]
    if len(header) != 3 * size + offset or len(rest) < size:
        return False
    cells, roots, absent = (int.from_bytes(header[at * size:(at + 1) * size], "big") for at in range(3))
    cells_size = int.from_bytes(header[3 * size:], "big")
    index = cells * offset if flags & 0x80 else 0
    checksum = 4 if flags & 0x40 else 0
    root = int.from_bytes(rest[:size], "big")
    return (cells >= 1 and roots == 1 and absent == 0 and root < cells
            and len(rest) == size + index + cells_size + checksum)


def account(reader, address):
    dapp_id, account_id = address.split(":")
    query = urllib.parse.urlencode({"account_id": account_id, "dapp_id": dapp_id})
    status, body = fetch(f"{reader.rstrip('/')}/v2/account?{query}")
    if status == 404:
        return {"state": "absent"}
    if status != 200:
        raise SystemExit(f"GET /v2/account: HTTP {status}: {body[:200]!r}")
    payload = base64.b64decode(json.loads(body)["boc"], validate=True)
    if payload.startswith(b"\xb5\xee\x9c\x72"):
        # A TVM account of the same id answers when no AVM account exists.
        if not native_account(payload):
            raise SystemExit("GET /v2/account: malformed native account payload")
        return {"state": "absent"}
    result = decode_account(payload)
    if result["account_id"] != account_id:
        raise SystemExit(f"GET /v2/account: the payload is of account {result['account_id']}")
    return result


def event_pages(reader, address, event_name, after):
    """The pages of the events of one source address and event name after
    `after` that the Block Manager serves now, in ascending chain order: a list
    of (rows, end cursor). Every row must be of that address and name and come
    after the one before it, and a page with more to come must end at its last
    row, so a repeated or malformed cursor stops the read."""
    dapp_id, account_id = address.split(":")
    query = ("query($dapp: String, $account: String, $name: String, $after: String) {"
             " blockchain { avm_events(src_dapp_id: $dapp, src_account: $account,"
             " event_name: $name, first: 50, after: $after) { pageInfo { hasNextPage endCursor }"
             " edges { node { chain_order time kind event_name event_class src_dapp_id"
             " src_account topics fields { name type value } } } } } }")
    pages = []
    while True:
        variables = {"dapp": dapp_id, "account": account_id, "name": event_name, "after": after}
        body = json.dumps({"query": query, "variables": variables})
        status, answer = fetch(f"{reader.rstrip('/')}/graphql", body.encode())
        if status != 200:
            raise SystemExit(f"POST /graphql: HTTP {status}: {answer[:200]!r}")
        answer = json.loads(answer)
        if answer.get("errors"):
            raise SystemExit(f"POST /graphql: {answer['errors']}")
        page = answer["data"]["blockchain"]["avm_events"]
        rows = [edge["node"] for edge in page["edges"]]
        if any(row["src_dapp_id"] != dapp_id or row["src_account"] != account_id
               or row["event_name"] != event_name for row in rows):
            raise SystemExit("POST /graphql: an event of another source address or name")
        last = after
        for row in rows:
            if not isinstance(row["chain_order"], str) or (last is not None and row["chain_order"] <= last):
                raise SystemExit("POST /graphql: an event out of chain order")
            last = row["chain_order"]
        pages.append((rows, last))
        if not page["pageInfo"]["hasNextPage"]:
            return pages
        if not rows or page["pageInfo"]["endCursor"] != last:
            raise SystemExit("POST /graphql: a page that does not advance the cursor")
        after = last


def events(reader, address, event_name, after=None):
    return [row for rows, _ in event_pages(reader, address, event_name, after) for row in rows]


def cursor(reader, address, event_name):
    return event_pages(reader, address, event_name, None)[-1][1]


def main(arguments):
    if len(arguments) == 3 and arguments[0] == "account":
        result = account(arguments[1], arguments[2])
    elif len(arguments) in (4, 5) and arguments[0] == "events":
        result = events(*arguments[1:])
    elif len(arguments) == 4 and arguments[0] == "cursor":
        result = cursor(*arguments[1:])
    else:
        raise SystemExit(__doc__)
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main(sys.argv[1:])
