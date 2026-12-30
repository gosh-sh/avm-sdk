"""The shipped runtime profile is the node's runtime profile, byte for byte."""

import hashlib
from pathlib import Path
import unittest

PROFILE = Path(__file__).resolve().parents[2] / "profiles/wasmtime-release-profile.v1"
# The sha256 of the node's specs/avm-vm/wasmtime-release-profile.v1. That
# profile binds the node's Cargo.lock (cargo_lock_sha256), so a node lock
# change rebinds it; this copy and this digest follow the node.
NODE_PROFILE_SHA256 = "3750bee71ddc0ecb2a42c28e342a11d2f7a800a31f50bd8023ca4afd08775dff"


class NodeProfileTests(unittest.TestCase):
    def test_shipped_profile_is_the_node_profile(self):
        self.assertEqual(hashlib.sha256(PROFILE.read_bytes()).hexdigest(), NODE_PROFILE_SHA256)
        docs = PROFILE.parents[1] / "docs"
        notes = (docs / "release-notes.md").read_text().split("\n# ", 1)[0]
        version = next(line.split("=", 1)[1] for line in PROFILE.read_text().splitlines()
                       if line.startswith("wasmtime_version="))
        self.assertIn("Wasmtime " + version, notes)
        for option in ("--no-package-owner", "--bm-endpoint"):
            self.assertIn(option, notes)
            self.assertIn(option, (docs / "cli-reference.md").read_text())
        self.assertIn("1.2", notes)
        self.assertIn("set_fee_unit", (docs / "host-libraries.md").read_text())


if __name__ == "__main__":
    unittest.main()
