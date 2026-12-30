"""`--bm-endpoint` keeps an outcome that no node named apart from a failure."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "avm-local-stand.sh"


class BlockManagerOutcomes(unittest.TestCase):
    def send(self, command, status, endpoint="http://node.test"):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            (root / "scripts").mkdir()
            (root / "bin").mkdir()
            wrapper = root / "scripts" / SCRIPT.name
            wrapper.write_bytes(SCRIPT.read_bytes())
            stand = root / "bin/avm-local-stand"
            stand.write_text(f"""#!{sys.executable} -I
import json, sys
print(json.dumps(sys.argv[1:]))
sys.exit({status})
""")
            stand.chmod(0o755)
            arguments = [command, "--endpoint", endpoint, "--bm-endpoint", "http://bm.test"]
            result = subprocess.run(["bash", wrapper, *arguments], capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, status, result.stderr)
            self.assertEqual(json.loads(result.stdout), arguments)

    def test_unknown_outcome_keeps_its_exit_status(self):
        for command in ("network-call", "network-deploy"):
            self.send(command, 3)

    def test_lost_connection_of_the_message_passes_the_error_exit_status(self):
        self.send("network-call", 2)

    def test_https_endpoint_keeps_the_block_manager(self):
        for command in ("network-call", "network-deploy"):
            self.send(command, 0, "https://node.test")


if __name__ == "__main__":
    unittest.main()
