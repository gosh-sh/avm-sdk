"""Every bundled example has a release gate under the AVM 1.1 and the AVM 1.2 rules."""
import ast
from pathlib import Path
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
from manual_gates import EXAMPLE_GATES, require_example_gates

# The examples that one of the versions cannot run, with the reason.
NOT_UNDER_1_1 = {"contract-close": "a contract can close itself only from AVM 1.2"}
# These gates run both versions themselves or fix the version in their script.
OWN_VERSION = {"external-example-peers": "scripts/tests/external_example_peers.py",
               "sdk-close": "examples/contract-close/close.sh"}


def application_gates():
    """The calls of `run` in the application groups by gate name."""
    tree = ast.parse((SCRIPTS / "manual_gates.py").read_text())
    applications = next(node for node in ast.walk(tree)
                        if isinstance(node, ast.FunctionDef) and node.name == "applications")
    gates = {}
    for group in (node for node in applications.body if isinstance(node, ast.FunctionDef)):
        names = {node.targets[0].id: node.value.value for node in ast.walk(group)
                 if isinstance(node, ast.Assign) and isinstance(node.targets[0], ast.Name)
                 and isinstance(node.value, ast.Constant)}
        for node in ast.walk(group):
            if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "run":
                label = node.args[0]
                name = (names[label.left.id] + label.right.value if isinstance(label, ast.BinOp)
                        else label.value)
                gates[name] = ast.unparse(node)
    return gates


class ExampleGatesTests(unittest.TestCase):
    def test_every_bundled_example_has_a_gate_under_both_versions(self):
        require_example_gates(SCRIPTS.parent)
        self.assertEqual({example for example, gates in EXAMPLE_GATES.items() if gates[0] is None},
                         set(NOT_UNDER_1_1))
        self.assertTrue(all(gates[1] for gates in EXAMPLE_GATES.values()))

    def test_every_named_gate_runs_under_its_version(self):
        calls = application_gates()
        for example, gates in EXAMPLE_GATES.items():
            for version, gate in zip(("1.1", "1.2"), gates):
                if gate is None:
                    continue
                with self.subTest(example=example, version=version):
                    self.assertIn(gate, calls)
                    if gate in OWN_VERSION:
                        self.assertIn(version, (SCRIPTS.parent / OWN_VERSION[gate]).read_text())
                        continue
                    selected = any(option in calls[gate] for option in
                                   ("'--avm-version', '1.2'", "'AVM_VERSION': '1.2'"))
                    self.assertEqual(selected, version == "1.2")

    def test_an_example_without_a_gate_or_a_gate_that_did_not_pass_stops_the_runner(self):
        with tempfile.TemporaryDirectory() as directory:
            for example in EXAMPLE_GATES:
                (Path(directory) / "examples" / example).mkdir(parents=True)
            passed = {prefix + gate for gates in EXAMPLE_GATES.values() for gate in gates if gate
                      for prefix in ("", "node-")}
            require_example_gates(Path(directory), passed)
            with self.assertRaisesRegex(Exception, "wallet-application-checks-1.2"):
                require_example_gates(Path(directory), passed - {"wallet-application-checks-1.2"})
            (Path(directory) / "examples/new-example").mkdir()
            with self.assertRaisesRegex(Exception, "new-example"):
                require_example_gates(Path(directory))


if __name__ == "__main__":
    unittest.main()
