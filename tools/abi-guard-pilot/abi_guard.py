#!/usr/bin/env python3
"""Offline compatibility gate for AVM SDK 0.6.8 ABI exports."""
import argparse
from dataclasses import dataclass
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile

LIMIT = 2 ** 20
ROWS = 4096
MAX_DEPTH = 64
PRIMITIVE = {
    "bool": 1, "u8": 1, "i8": 1, "u16": 2, "i16": 2, "u32": 4, "i32": 4,
    "u64": 8, "i64": 8, "u128": 16, "i128": 16, "address": 64,
    "bytes": None, "string": None,
}
SCOPE = "ABI declarations only; no runtime behavior, opaque byte layout, authorization or state migration proof"


def need(ok, message):
    if not ok:
        raise ValueError(message)


def object_keys(obj, keys, label):
    need(isinstance(obj, dict) and set(obj) == set(keys.split()), f"{label}: unexpected fields")


def bounded(n, limit, label, floor=0):
    need(type(n) is int and floor <= n <= limit, f"{label}: invalid integer")
    return n


def name(s, label, limit=256):
    need(isinstance(s, str) and 1 <= len(s) <= limit and s.isprintable(), f"{label}: invalid text")
    return s


def hex_value(s, pattern, label):
    need(isinstance(s, str) and re.fullmatch(pattern, s) is not None, f"{label}: invalid hex")
    return s.lower()


def table(rows, id_key, label):
    need(isinstance(rows, list) and len(rows) <= ROWS, f"{label}: invalid table")
    out, names = {}, set()
    for row in rows:
        need(isinstance(row, dict), f"{label}: invalid row")
        key = row.get(id_key)
        if id_key in ("method_id", "event_id"):
            key = hex_value(key, r"0x[0-9a-fA-F]{16}", label + " ID")
        else:
            key = bounded(key, 2**32-1 if id_key == "status_code" else 65535, label+" ID",
                          1 if id_key in ("type_id", "field_id") else 0)
        label_name = name(row.get("name"), label)
        # Multiple bodies can share a human-facing description. IDs never can.
        unique_names = id_key != "type_id"
        need(key not in out and (not unique_names or label_name not in names),
             f"{label}: duplicate identifier or name")
        names.add(label_name)
        out[key] = row
    return out


class Schema:
    def __init__(self, value):
        object_keys(value, "abi_hash errors events init_input_type_id methods state_root_type_id state_schema_id types", "ABI export")
        self.abi_hash = hex_value(value["abi_hash"], r"[0-9a-fA-F]{64}", "ABI hash")
        self.state_schema = hex_value(value["state_schema_id"], r"[0-9a-fA-F]{64}", "state schema ID")
        self.types = table(value["types"], "type_id", "type")
        self.methods = table(value["methods"], "method_id", "method")
        self.events = table(value["events"], "event_id", "event")
        self.errors = table(value["errors"], "status_code", "error")
        self.memo = {}
        self.heights = {}
        self.opaque = {0}
        self.init = value["init_input_type_id"]
        self.state = value["state_root_type_id"]
        for type_id in self.types:
            self.shape(type_id)
        self.shape(self.init)
        self.shape(self.state)
        for obj in self.methods.values():
            object_keys(obj, "input_fixed_size input_type_id method_id name output_type_id", "method")
            _, size = self.shape(obj["input_type_id"])
            self.shape(obj["output_type_id"])
            need(obj["input_fixed_size"] is None or type(obj["input_fixed_size"]) is int,
                 "method: invalid fixed size")
            need(size == obj["input_fixed_size"], "method: inconsistent fixed input size")
        for obj in self.events.values():
            object_keys(obj, "event_id fields name", "event")
            self.fields(obj["fields"], set())
        for obj in self.errors.values():
            object_keys(obj, "message name status_code", "error declaration")
            need(isinstance(obj["message"], str) and len(obj["message"]) <= 4096, "invalid error message")

    def fields(self, rows, stack):
        ordered = table(rows, "field_id", "field")
        out = []
        for i, f in sorted(ordered.items()):
            object_keys(f, "field_id name type_id", "field")
            digest, size = self.shape(f["type_id"], stack)
            out.append((i, f["name"], digest, size))
        return out

    def shape(self, type_id, stack=None):
        bounded(type_id, 65535, "type reference")
        stack = set() if stack is None else stack
        need(len(stack) <= MAX_DEPTH and type_id not in stack, "recursive or excessively deep type")
        if type_id == 0:
            return ("opaque-type-zero", None)
        if type_id in self.memo:
            need(len(stack) + self.heights[type_id] <= MAX_DEPTH, "excessively deep type")
            return self.memo[type_id]
        need(type_id in self.types, f"undefined type ID: {type_id}")
        row = self.types[type_id]
        object_keys(row, "body fixed_size kind name type_id", "type")
        kind, body = row["kind"], row["body"]
        nested = stack | {type_id}
        need(isinstance(kind, str), "invalid type kind")
        depth = 1
        if kind in PRIMITIVE:
            object_keys(body, "", kind)
            size, normalized = PRIMITIVE[kind], []
            if kind == "bytes":
                self.opaque.add(type_id)
        elif kind == "fixed_bytes":
            object_keys(body, "len", kind)
            size = bounded(body["len"], 2**32-1, "fixed_bytes length")
            normalized = [size]
            self.opaque.add(type_id)
        elif kind == "struct":
            object_keys(body, "fields", kind)
            fields = self.fields(body["fields"], nested)
            refs = [f["type_id"] for f in body["fields"]]
            depth += max((self.heights.get(i, 0) for i in refs), default=0)
            if any(i in self.opaque for i in refs):
                self.opaque.add(type_id)
            size = None if any(v[3] is None for v in fields) else sum(v[3] for v in fields)
            normalized = [v[:3] for v in fields]
        else:
            raise ValueError(f"unsupported ABI type kind {kind!r}; do not treat as compatible")
        need(len(stack) + depth <= MAX_DEPTH, "excessively deep type")
        fixed = row["fixed_size"]
        need(fixed is None or (type(fixed) is int and 0 <= fixed < 2**32), "invalid fixed_size")
        need(fixed == size, f"inconsistent fixed_size for type {type_id}")
        encoded = json.dumps([kind, normalized], ensure_ascii=True, separators=(",", ":")).encode()
        self.memo[type_id] = (hashlib.sha256(encoded).hexdigest(), size)
        self.heights[type_id] = depth
        return self.memo[type_id]

    def signature(self, type_id):
        return self.shape(type_id)[0]

    def event_fields(self, obj):
        return [v[:3] for v in self.fields(obj["fields"], set())]


def first_layout_difference(old, before, new, after, path):
    if old.signature(before) == new.signature(after):
        return None
    if not before or not after:
        return f"{path}: opaque type ID 0 changed to or from a typed declaration."
    left, right = old.types[before], new.types[after]
    if left["kind"] != right["kind"]:
        return f"{path}: {left['kind']} → {right['kind']}."
    if left["kind"] == "fixed_bytes":
        return f"{path}: fixed length {left['fixed_size']} → {right['fixed_size']}."
    if left["kind"] == "struct":
        return first_field_difference(old, left["body"]["fields"], new, right["body"]["fields"], path)
    return f"{path}: declared layout differs."


def first_field_difference(old, before, new, after, path):
    left = {x["field_id"]: x for x in before}
    right = {x["field_id"]: x for x in after}
    for i in sorted(left.keys() | right.keys()):
        a, b = left.get(i), right.get(i)
        label = f"{path}.field[{i}]"
        if a is None:
            return f"{label}: added {b['name']}."
        if b is None:
            return f"{label}: removed {a['name']}."
        if a["name"] != b["name"]:
            return f"{label}: {a['name']} → {b['name']} (name or wire position changed)."
        delta = first_layout_difference(old, a["type_id"], new, b["type_id"], label+"."+a["name"])
        if delta:
            return delta
    return None


@dataclass(frozen=True)
class Change:
    level: str
    code: str
    path: str
    detail: str


def compare(old, new):
    changes = []
    def add(level, code, path, detail):
        changes.append(Change(level, code, path, detail))

    for noun, before, after in (("method", old.methods, new.methods), ("event", old.events, new.events),
                                ("error", old.errors, new.errors)):
        new_names = {obj["name"]: key for key, obj in after.items()}
        old_names = {obj["name"] for obj in before.values()}
        for key, obj in sorted(before.items()):
            path = f"{noun}.{obj['name']}"
            if key not in after:
                code = "ID_CHANGED" if obj["name"] in new_names else "REMOVED"
                add("breaking", noun.upper()+"_"+code, path,
                    f"{key} → {new_names[obj['name']]}" if code == "ID_CHANGED" else f"Removed ID {key}.")
                continue
            other = after[key]
            if obj["name"] != other["name"]:
                add("breaking", noun.upper()+"_NAME_CHANGED", path,
                    f"ID {key} now exposes name {other['name']}.")
            if noun == "method":
                for role in ("input", "output"):
                    f = f"{role}_type_id"
                    delta = first_layout_difference(old, obj[f], new, other[f], role)
                    if delta:
                        add("breaking", "METHOD_"+role.upper()+"_CHANGED", path, delta)
            elif noun == "event":
                delta = first_field_difference(old, obj["fields"], new, other["fields"], "event")
                if delta:
                    add("breaking", "EVENT_FIELDS_CHANGED", path, delta)
            elif obj["message"] != other["message"]:
                add("info", "ERROR_MESSAGE_CHANGED", path, "Display text changed; status code is unchanged.")
        for key, obj in sorted(after.items()):
            if key not in before and obj["name"] not in old_names:
                add("additive" if noun != "error" else "review", noun.upper()+"_ADDED",
                    f"{noun}.{obj['name']}", f"New ID {key}.")

    for attr, path in (("init", "init"), ("state", "state")):
        delta = first_layout_difference(old, getattr(old, attr), new, getattr(new, attr), path)
        if delta:
            add("breaking", path.upper()+"_LAYOUT_CHANGED", path, delta)
    if old.state_schema != new.state_schema:
        add("review", "STATE_SCHEMA_ID_CHANGED", "state", "A maintainer must assess state migration.")
    if old.abi_hash != new.abi_hash:
        add("info", "ABI_HASH_CHANGED", "metadata", "ABI identity changed; not by itself a compatibility verdict.")
    status = ("breaking" if any(c.level == "breaking" for c in changes)
              else "review" if any(c.level == "review" for c in changes) else "compatible_in_scope")
    def opaque_surfaces(schema):
        paths = []
        for obj in schema.methods.values():
            paths.extend(f"method.{obj['name']}.{role}" for role in ("input", "output")
                         if obj[f"{role}_type_id"] in schema.opaque)
        for obj in schema.events.values():
            paths.extend(f"event.{obj['name']}.{field['name']}" for field in obj["fields"]
                         if field["type_id"] in schema.opaque)
        paths.extend(root for root in ("init", "state") if getattr(schema, root) in schema.opaque)
        return sorted(paths)

    return {"status": status, "scope": SCOPE, "old_abi_hash": old.abi_hash, "new_abi_hash": new.abi_hash,
            "opaque_surfaces": {"baseline": opaque_surfaces(old), "candidate": opaque_surfaces(new)},
            "changes": [vars(c) for c in sorted(changes, key=lambda x: (x.path, x.code))]}


def unique(items):
    result = {}
    for key, value in items:
        need(key not in result, f"duplicate JSON key {key}")
        result[key] = value
    return result


def read_limited(file):
    with file.open("rb") as stream:
        raw = stream.read(LIMIT+1)
    need(len(raw) <= LIMIT, "input or decoded output exceeds 1 MiB")
    return raw


def load(file, sdk_builder, expected_sha256=None):
    def invalid(value):
        raise ValueError(f"unsupported JSON number {value}")
    need(file.is_file(), f"not a regular input file: {file}")
    source = read_limited(file)
    if expected_sha256 is not None:
        import hashlib
        need(re.fullmatch(r"[a-fA-F0-9]{64}", expected_sha256) is not None, "invalid baseline SHA-256 pin")
        need(hashlib.sha256(source).hexdigest() == expected_sha256.lower(), "baseline SHA-256 mismatch")
    if file.suffix == ".acab":
        need(sdk_builder is not None, "ACAB requires --sdk-builder pointing to a trusted local SDK executable")
        with tempfile.TemporaryDirectory() as work:
            snapshot = Path(work) / "input.acab"
            snapshot.write_bytes(source)
            stdout = Path(work) / "abi.json"
            stderr = Path(work) / "error.log"
            with stdout.open("wb") as out, stderr.open("wb") as err:
                p = subprocess.run([str(sdk_builder.resolve()), "abi", "--acab", str(snapshot), "--json"],
                                   stdout=out, stderr=err, timeout=15, check=False, cwd=work)
            need(p.returncode == 0, f"SDK failed to decode {file.name} (exit {p.returncode})")
            raw = read_limited(stdout)
    else:
        raw = source
    return Schema(json.loads(raw, object_pairs_hook=unique, parse_constant=invalid))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--baseline-sha256", help="expected SHA-256 of the baseline file bytes")
    parser.add_argument("--sdk-builder", type=Path)
    parser.add_argument("--deny-review", action="store_true", help="also fail CI on required manual review")
    parser.add_argument("--json", action="store_true", help="produce a machine-readable report")
    args = parser.parse_args()
    try:
        result = compare(load(args.baseline, args.sdk_builder, args.baseline_sha256), load(args.candidate, args.sdk_builder))
    except (ValueError, OSError, TypeError, RecursionError, subprocess.SubprocessError) as exc:
        if args.json:
            print(json.dumps({"status": "inconclusive", "error": str(exc), "scope": SCOPE}))
        else:
            print(f"inconclusive: {exc}", file=sys.stderr)
        return 2
    if args.json:
        print(json.dumps(result, indent=2, sort_keys=True))
    else:
        print(f'{result["status"]}: {SCOPE}')
        visible = sum(len(items) for items in result["opaque_surfaces"].values())
        if visible:
            print(f"{visible} opaque surface entries across inputs: internal layouts are not checked.")
        for c in result["changes"]:
            print(f'{c["level"]} {c["code"]} {c["path"]}: {c["detail"]}')
    return 1 if result["status"] == "breaking" or (args.deny_review and result["status"] == "review") else 0


if __name__ == "__main__":
    sys.exit(main())
