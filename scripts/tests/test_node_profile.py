"""The shipped runtime profile is the node's runtime profile, byte for byte."""

import hashlib
from pathlib import Path
import unittest

PROFILE = Path(__file__).resolve().parents[2] / "profiles/wasmtime-release-profile.v1"
# The sha256 of the node's specs/avm-vm/wasmtime-release-profile.v1. That
# profile binds the node's Cargo.lock (cargo_lock_sha256), so a node lock
# change rebinds it; this copy and this digest follow the node.
NODE_PROFILE_SHA256 = "0e36e6ce01596e053766ce7ab04f3bdb0fdbb05f96db3da3ed6326be4422ae68"


class NodeProfileTests(unittest.TestCase):
    def test_shipped_profile_is_the_node_profile(self):
        self.assertEqual(hashlib.sha256(PROFILE.read_bytes()).hexdigest(), NODE_PROFILE_SHA256)


if __name__ == "__main__":
    unittest.main()
