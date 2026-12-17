import copy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "check-resource-budget.py"
REFERENCE = {
    "schema": 1, "workload_id": "test-v1", "stand_sha256": "a" * 64,
    "profile_sha256": "b" * 64, "journey_calls": 2, "replay_inputs": 10,
    "call_methods": {"wallet.send": 2}, "max_decoded_hex_args_bytes": 100,
    "roles": {"wallet": {"guest_executions": 4, "declared_max_bytes": 393216,
                         "peak_linear_bytes": 131072, "max_reported_fuel": 100,
                         "max_guest_input_bytes": 200}},
}
POLICY = {
    "minimum_memory_headroom_percent": 25, "maximum_memory_increase_bytes": 0,
    "maximum_fuel_increase_percent": 5, "maximum_input_increase_bytes": 0,
}


class ResourceBudgetTests(unittest.TestCase):
    def setUp(self):
        self.candidate = copy.deepcopy(REFERENCE)
        self.policy = copy.deepcopy(POLICY)

    def invoke(self, expected, raw_candidate=None):
        with tempfile.TemporaryDirectory() as work:
            args = []
            for name, value in (("reference", REFERENCE), ("candidate", self.candidate), ("policy", self.policy)):
                path = Path(work) / f"{name}.json"
                raw = raw_candidate if name == "candidate" and raw_candidate is not None else json.dumps(value)
                path.write_bytes(raw if isinstance(raw, bytes) else raw.encode("utf-8"))
                args += [f"--{name}", str(path)]
            run = subprocess.run([sys.executable, "-B", str(SCRIPT), *args], capture_output=True,
                                 text=True, timeout=10)
        self.assertEqual(run.returncode, expected, run.stderr + run.stdout)
        report = json.loads(run.stdout)
        self.assertEqual(report["status"], ("PASS", "FAIL", "INCONCLUSIVE")[expected])
        return report

    def test_oversized_valid_json_is_inconclusive(self):
        report = self.invoke(2, json.dumps(self.candidate) + " " * (1024 * 1024))
        self.assertIn("input exceeds 1 MiB", report["reason"])

    def test_invalid_utf8_is_inconclusive(self):
        report = self.invoke(2, b"\xff")
        self.assertIn("utf-8", report["reason"])

    def test_exact_fuel_boundary_passes(self):
        self.candidate["roles"]["wallet"]["max_reported_fuel"] = 105
        self.assertEqual(len(self.invoke(0)["checks"]), 5)

    def test_fuel_regression(self):
        self.candidate["roles"]["wallet"]["max_reported_fuel"] = 106
        self.assertEqual([x["metric"] for x in self.invoke(1)["checks"] if not x["passed"]],
                         ["max_reported_fuel"])

    def test_strict_memory_control(self):
        self.policy["minimum_memory_headroom_percent"] = 100
        self.assertEqual([x["metric"] for x in self.invoke(1)["checks"] if not x["passed"]],
                         ["memory_headroom_percent"])

    def test_input_growth(self):
        self.candidate["max_decoded_hex_args_bytes"] += 1
        self.candidate["roles"]["wallet"]["max_guest_input_bytes"] += 1
        self.assertEqual({x["metric"] for x in self.invoke(1)["checks"] if not x["passed"]},
                         {"max_decoded_hex_args_bytes", "max_guest_input_bytes"})

    def test_missing_input_metric_when_budgeted(self):
        del self.candidate["roles"]["wallet"]["max_guest_input_bytes"]
        self.assertIn("max_guest_input_bytes", self.invoke(2)["reason"])

    def test_input_check_is_optional(self):
        del self.policy["maximum_input_increase_bytes"]
        del self.candidate["max_decoded_hex_args_bytes"]
        del self.candidate["roles"]["wallet"]["max_guest_input_bytes"]
        self.assertEqual(len(self.invoke(0)["checks"]), 3)

    def test_incompatible_workload(self):
        self.candidate["workload_id"] = "test-v2"
        self.assertIn("workload_id", self.invoke(2)["reason"])

    def test_incompatible_runtime_profile(self):
        self.candidate["profile_sha256"] = "c" * 64
        self.assertIn("profile_sha256", self.invoke(2)["reason"])

    def test_same_call_count_different_methods(self):
        self.candidate["call_methods"] = {"other": 2}
        self.assertIn("call_methods", self.invoke(2)["reason"])

    def test_cannot_inflate_memory_cap(self):
        self.candidate["roles"]["wallet"]["declared_max_bytes"] *= 2
        self.assertIn("declared_max_bytes", self.invoke(2)["reason"])

    def test_bool_is_not_a_measurement(self):
        self.candidate["roles"]["wallet"]["max_reported_fuel"] = True
        self.assertIn("max_reported_fuel", self.invoke(2)["reason"])

    def test_unknown_policy_key(self):
        self.policy["minimum_memory_headroom_perecent"] = 1
        self.assertIn("policy", self.invoke(2)["reason"])

    def test_duplicate_json_key(self):
        self.assertIn("duplicate JSON key", self.invoke(2, '{"schema": 1, "schema": 2}')["reason"])
