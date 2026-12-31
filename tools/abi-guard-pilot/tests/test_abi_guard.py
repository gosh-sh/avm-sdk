import copy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from abi_guard import Schema, compare, load

APP = Path(__file__).resolve().parents[1] / "abi_guard.py"


def scalar(kind, size, i, name=None):
    return dict(body={}, fixed_size=size, kind=kind, name=name or kind, type_id=i)


def fields():
    return [dict(field_id=1, name="amount", type_id=1), dict(field_id=2, name="fee", type_id=1)]


def fixture():
    return dict(abi_hash="a"*64, state_schema_id="b"*64, state_root_type_id=2, init_input_type_id=2,
                types=[scalar("u64", 8, 1),
                       dict(body=dict(fields=fields()), fixed_size=16, kind="struct", name="pair", type_id=2)],
                methods=[dict(input_type_id=2, input_fixed_size=16, output_type_id=1,
                              name="demo.run", method_id="0x"+"1"*16)],
                events=[dict(fields=fields(), name="demo.done", event_id="0x"+"2"*16)],
                errors=[dict(name="wrong_input", message="Bad input", status_code=100)])


def compare_edit(edit):
    baseline, candidate = fixture(), fixture()
    edit(candidate)
    return compare(Schema(baseline), Schema(candidate))


def codes(report):
    return {x["code"] for x in report["changes"]}


class Comparison(unittest.TestCase):
    def test_identical(self):
        r = compare_edit(lambda x: None)
        self.assertEqual(r["status"], "compatible_in_scope")
        self.assertEqual(r["changes"], [])

    def test_canonical_reordering_does_not_change_fields(self):
        def edit(x):
            x["types"].reverse()
            next(t for t in x["types"] if t["type_id"] == 2)["body"]["fields"].reverse()
            x["events"][0]["fields"].reverse()
            x["abi_hash"] = "c"*64
        r = compare_edit(edit)
        self.assertEqual(codes(r), {"ABI_HASH_CHANGED"})
        self.assertEqual(r["status"], "compatible_in_scope")

    def test_local_type_id_renumbering_and_renaming(self):
        def edit(x):
            old = x["types"][0]
            old["type_id"], old["name"] = 9, "alias"
            for f in x["events"][0]["fields"] + x["types"][1]["body"]["fields"]:
                f["type_id"] = 9
            x["methods"][0]["output_type_id"] = 9
        self.assertEqual(compare_edit(edit)["changes"], [])

    def test_same_size_semantic_type_change(self):
        def edit(x):
            x["types"][0]["kind"] = "i64"
        r = compare_edit(edit)
        self.assertEqual(r["status"], "breaking")
        self.assertTrue({"METHOD_INPUT_CHANGED", "METHOD_OUTPUT_CHANGED", "EVENT_FIELDS_CHANGED",
                         "INIT_LAYOUT_CHANGED", "STATE_LAYOUT_CHANGED"} <= codes(r))
        self.assertTrue(any("u64 → i64" in c["detail"] for c in r["changes"]))

    def test_reassigning_field_ids_with_same_types_detects_wire_order(self):
        def edit(x):
            a, b = x["types"][1]["body"]["fields"]
            a["field_id"], b["field_id"] = b["field_id"], a["field_id"]
        r = compare_edit(edit)
        change = next(c for c in r["changes"] if c["code"] == "METHOD_INPUT_CHANGED")
        self.assertIn("field[1]", change["detail"])
        self.assertIn("amount → fee", change["detail"])

    def test_removed_method_and_reassigned_id(self):
        self.assertEqual(codes(compare_edit(lambda x: x["methods"].clear())), {"METHOD_REMOVED"})
        r = compare_edit(lambda x: x["methods"][0].update(method_id="0x"+"3"*16))
        self.assertEqual(codes(r), {"METHOD_ID_CHANGED"})

    def test_method_api_name_changed_same_id(self):
        r = compare_edit(lambda x: x["methods"][0].update(name="demo.next"))
        self.assertEqual(codes(r), {"METHOD_NAME_CHANGED"})

    def test_event_id_and_error_code_changes(self):
        def edit(x):
            x["events"][0]["event_id"] = "0x"+"9"*16
            x["errors"][0]["status_code"] = 101
        self.assertEqual(codes(compare_edit(edit)), {"EVENT_ID_CHANGED", "ERROR_ID_CHANGED"})

    def test_event_field_added_is_conservative(self):
        r = compare_edit(lambda x: x["events"][0]["fields"].append(dict(field_id=3, name="total", type_id=1)))
        self.assertEqual(codes(r), {"EVENT_FIELDS_CHANGED"})

    def test_additive_method_and_event(self):
        def edit(x):
            x["methods"].append(dict(input_type_id=1, input_fixed_size=8, output_type_id=0,
                                     name="demo.extra", method_id="0x"+"4"*16))
            x["events"].append(dict(fields=[], name="demo.extra", event_id="0x"+"5"*16))
        r = compare_edit(edit)
        self.assertEqual(r["status"], "compatible_in_scope")
        self.assertEqual(codes(r), {"METHOD_ADDED", "EVENT_ADDED"})
        self.assertIn("method.demo.extra.output", r["opaque_surfaces"]["candidate"])

    def test_error_added_and_state_id_require_review(self):
        def edit(x):
            x["errors"].append(dict(name="new_input", message="", status_code=101))
            x["state_schema_id"] = "d"*64
        r = compare_edit(edit)
        self.assertEqual(r["status"], "review")
        self.assertEqual(codes(r), {"ERROR_ADDED", "STATE_SCHEMA_ID_CHANGED"})

    def test_error_message_only_informational(self):
        r = compare_edit(lambda x: x["errors"][0].update(message="Clarified description"))
        self.assertEqual(r["status"], "compatible_in_scope")
        self.assertEqual(codes(r), {"ERROR_MESSAGE_CHANGED"})

    def test_nested_fixed_bytes_reported_as_opaque(self):
        def edit(x):
            x["types"][0].update(kind="fixed_bytes", body={"len":8})
        result = compare_edit(edit)
        self.assertEqual(result["status"], "breaking")
        self.assertIn("method.demo.run.input", result["opaque_surfaces"]["candidate"])
        self.assertIn("state", result["opaque_surfaces"]["candidate"])


class Malformed(unittest.TestCase):
    def test_unknown_type_fails_closed_even_if_unreferenced(self):
        data = fixture()
        data["types"].append(scalar("unknown_future", None, 3))
        with self.assertRaisesRegex(ValueError, "unsupported ABI type"):
            Schema(data)

    def test_duplicate_identifiers_and_names(self):
        for table in ("types", "methods", "events", "errors"):
            with self.subTest(table=table), self.assertRaisesRegex(ValueError, "duplicate"):
                data = fixture()
                data[table].append(copy.deepcopy(data[table][0]))
                Schema(data)

    def test_missing_type_and_size_mismatch(self):
        for field, value, message in (("input_type_id", 9, "undefined"), ("input_fixed_size", 15, "inconsistent"),
                                       ("input_type_id", True, "invalid integer")):
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, message):
                data = fixture()
                data["methods"][0][field] = value
                Schema(data)

    def test_cycle_is_refused(self):
        data = fixture()
        data["types"][1]["body"]["fields"][0]["type_id"] = 2
        with self.assertRaisesRegex(ValueError, "recursive"):
            Schema(data)

    def test_cached_depth_cannot_bypass_limit(self):
        data = fixture()
        for idx in range(3, 68):
            data["types"].append(dict(type_id=idx, name=f"s{idx}", kind="struct", fixed_size=16,
                                body=dict(fields=[dict(field_id=1, name="member", type_id=idx-1)])))
        with self.assertRaisesRegex(ValueError, "deep"):
            Schema(data)


class CLI(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.directory = Path(temp.name)
        self.baseline = self.directory / "old.json"
        self.candidate = self.directory / "new.json"
        self.baseline.write_text(json.dumps(fixture()))
        self.candidate.write_text(json.dumps(fixture()))

    def run_guard(self, *args, status=0, baseline=None):
        p = subprocess.run([sys.executable, str(APP), str(baseline or self.baseline), str(self.candidate),
                            "--json", *args], capture_output=True, text=True, timeout=5)
        self.assertEqual(p.returncode, status, p.stderr + p.stdout)
        return json.loads(p.stdout)

    def edit(self, fun):
        data = fixture()
        fun(data)
        self.candidate.write_text(json.dumps(data))

    def test_json_is_deterministic(self):
        self.assertEqual(self.run_guard(), self.run_guard())

    def test_breaking_exit_one(self):
        self.edit(lambda d: d["methods"].clear())
        self.assertEqual(self.run_guard(status=1)["status"], "breaking")

    def test_review_optional_nonzero_exit(self):
        self.edit(lambda d: d.update(state_schema_id="c"*64))
        self.assertEqual(self.run_guard()["status"], "review")
        self.assertEqual(self.run_guard("--deny-review", status=1)["status"], "review")

    def test_duplicate_json_keys_inconclusive(self):
        self.candidate.write_text('{"methods":[],"methods":[]}')
        self.assertIn("duplicate JSON key", self.run_guard(status=2)["error"])

    def test_oversize_inconclusive(self):
        self.candidate.write_bytes(b" "*((2**20)+1))
        self.assertIn("1 MiB", self.run_guard(status=2)["error"])

    def test_acab_requires_explicit_builder(self):
        f = self.directory / "raw.acab"
        f.write_bytes(b"ACAB")
        self.assertIn("requires --sdk-builder", self.run_guard(status=2, baseline=f)["error"])


if __name__ == "__main__":
    unittest.main()

class PinTests(unittest.TestCase):
    def test_baseline_raw_pin(self):
        import hashlib
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / "baseline.json"
            original = json.dumps(fixture()).encode()
            path.write_bytes(original)
            pin = hashlib.sha256(original).hexdigest()
            load(path, None, pin)
            path.write_bytes(original + b" ")
            with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
                load(path, None, pin)

    def test_acab_pin_checked_before_decoder(self):
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / "baseline.acab"
            path.write_bytes(b"fixture")
            with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
                load(path, None, "0" * 64)
