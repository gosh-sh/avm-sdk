"""A gate group reads the shared SDK copy and never makes the name its own."""
from pathlib import Path
import symtable
import unittest

RUNNER = Path(__file__).resolve().parents[1] / "manual_gates.py"


class GateNamesTests(unittest.TestCase):
    def test_the_tools_group_reads_the_shared_copy(self):
        table = symtable.symtable(RUNNER.read_text(), str(RUNNER), "exec")
        for name in ("main", "applications", "tools_and_bounty"):
            table = next(child for child in table.get_children() if child.get_name() == name)
        self.assertTrue(table.lookup("consumer_sdk").is_free())


if __name__ == "__main__":
    unittest.main()
