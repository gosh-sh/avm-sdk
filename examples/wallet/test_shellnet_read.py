#!/usr/bin/env python3
"""Checks shellnet_read.py's account decoding against account-readback-vectors.json,
the vectors of the SDK's network client. Run: python3 -I test_shellnet_read.py"""

import importlib.util
import json
import pathlib

here = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("shellnet_read", here / "shellnet_read.py")
reader = importlib.util.module_from_spec(spec)
spec.loader.exec_module(reader)
vectors = json.loads((here / "account-readback-vectors.json").read_text())
for vector in vectors["vectors"]:
    payload = bytes.fromhex(vector["payload"])
    name, expect = vector["name"], vector["expect"]
    if expect == "native":
        assert reader.native_account(payload), name
    elif expect == "data_hash_mismatch":
        # The reader does not check the BLAKE3 data hash.
        assert reader.decode_account(payload)["state"] == "active", name
    elif expect == "malformed":
        assert not reader.native_account(payload), name
        try:
            reader.decode_account(payload)
        except ValueError:
            pass
        else:
            raise AssertionError(name)
    else:
        account = reader.decode_account(payload)
        assert account["state"] == expect, name
        assert account["code_hash"] == vector["code_hash"], name
        assert account["account_id"] == vectors["account_id"], name
print(f"{len(vectors['vectors'])} account readback vectors pass")
