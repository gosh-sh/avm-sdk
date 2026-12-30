#!/usr/bin/env python3
"""Build and package only clean, qualified exact heads; never publish automatically."""

import argparse
import gzip
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tomllib

from manual_gates import clean, head, normalize_scratch_environment
from release import ARCHIVE, BINARIES, ROOT, artifact_records, digest, engine_library_artifact, file_digest, json_object, parse_profile, require, verify_archive

RUST_NOTICE_SHA256 = {
    "COPYRIGHT.html": "5b0c93fc4e6d4b072eaa521b1762d1e746f4c368f65e81a0e5308e2772dac85e",
    "COPYRIGHT-library.html": "68129500b616d5838629e68f55ff3aed5e096dacf60ce9eb41bbe599a563afa6",
}
# Stable public names of the build's private locations: the binaries' path
# remapping and every published provenance path use them.
PUBLIC_ROOTS = {"cargo": "/avm/cargo", "sdk": "/avm/sdk", "source": "/avm/source",
                "target": "/avm/target", "toolchain": "/avm/toolchain"}
BUNDLE_VERSION = "0.8.0-pre.2"
RUNTIME_SOURCE_COMMIT = "bb759b4d0f4a3422f078e1fe89a96de660afb211"
HOST_GUEST_TREE = "f587af290d211dff2836dab1265ec4bf695bb1c8"  # SDK 0.8.0, runtime source
BUNDLED_GUEST_TREE = "97c32374f4dcb2fcef3f0f7a36e2996504bac411"  # SDK 0.8.0


def capture(argv, cwd):
    return subprocess.check_output(argv, cwd=cwd, text=True).strip()


def json_bytes(value):
    return (json.dumps(value, sort_keys=True, indent=2) + "\n").encode()


def tracked_files(root, prefix):
    names = subprocess.check_output(["git", "-C", str(root), "ls-files", "-z", "--", prefix]).decode().split("\0")
    return {name: (root / name).read_bytes() for name in names if name}


def native_linker_inputs(compiler, driver, source):
    directory = compiler.parent.parent / "lib/rustlib/x86_64-unknown-linux-gnu/bin"
    linker, shim = directory / "rust-lld", directory / "gcc-ld/ld.lld"
    require(linker.is_file() and shim.is_file(), "pinned native rust-lld or driver shim is missing")
    # Rust's cc driver normally uses bundled LLD and may retry without it. Supply
    # the selection again as user link arguments, which survive that retry and
    # fail closed if this driver cannot use the pinned linker.
    args = ["-B" + str(shim.parent), "-fuse-ld=lld"]
    selected = capture([str(driver), *args, "-print-prog-name=ld.lld"], source)
    require(Path(selected).resolve() == shim.resolve(), "native driver did not select the pinned LLD shim")
    return {"driver": str(driver), "driver_sha256": file_digest(driver),
            "driver_version": capture([str(driver), "--version"], source),
            "path": str(linker), "sha256": file_digest(linker),
            "version": capture([str(linker), "-flavor", "gnu", "--version"], source),
            "shim": str(shim), "shim_sha256": file_digest(shim),
            "rustflags": ["-Clink-arg=" + arg for arg in args]}


def toolchain_notices(sysroot, rustc_verbose):
    """Preserve Rust 1.98.0's own notices, including non-Cargo library vendors."""
    sysroot = sysroot.resolve()
    texts, files = [], {}
    for name, expected in sorted(RUST_NOTICE_SHA256.items()):
        relative = "share/doc/rust/" + name
        path = sysroot / relative
        require(path.is_file() and path.resolve().is_relative_to(sysroot), "missing pinned Rust toolchain notice")
        data = path.read_bytes()
        require(digest(data) == expected, "Rust 1.98.0 notice differs from its reviewed input")
        destination = "licenses/toolchain/" + name
        files[destination] = data
        texts.append({"file": destination, "sha256": expected, "sysroot_path": relative})
    return {"rustc_verbose": rustc_verbose,
            "scope": "COPYRIGHT-library.html covers the Rust standard library and its vendors, whose code can be linked into these executables. COPYRIGHT.html preserves the broader build-toolchain notices; the compiler and every listed component are not thereby claimed to be distributed. Original per-file and dependency scopes apply.",
            "texts": texts}, files


def reviewed_notice(package, notices):
    index_path = notices / "index.json"
    entries = json.loads(index_path.read_bytes())["packages"] if index_path.is_file() else {}
    entry = entries.get(package["id"])
    require(entry is not None, f"missing third-party license text: {package['id']}")
    directory = Path(package["manifest_path"]).parent
    vcs = json.loads((directory / ".cargo_vcs_info.json").read_bytes())
    require(vcs == entry["vcs"], "upstream notice belongs to a different crate commit or scope")
    require(package["license"] == entry["license_expression"] and package["repository"] == entry["repository_metadata"], "upstream notice grant or repository mismatch")
    paths = set()
    for text in entry["files"]:
        path = (notices / text["file"]).resolve()
        require(path.is_relative_to(notices.resolve()) and path.is_file(), "upstream notice path is invalid")
        require(file_digest(path) == text["sha256"], "upstream notice text changed")
        paths.add(path)
    require(paths, "empty upstream license grant")
    return paths


def license_paths(package, source, notices=None):
    directory = Path(package["manifest_path"]).parent.resolve()
    allowed = directory
    if package["source"] is None:
        allowed = source.resolve()
        require(directory.is_relative_to(allowed), "unrecorded path dependency outside node source")
    elif package["source"].startswith("git+"):
        for parent in (directory, *directory.parents):
            if (parent / ".git").exists():
                allowed = parent
                break
    paths = set()
    if package.get("license_file"):
        path = Path(package["license_file"])
        paths.add(path if path.is_absolute() else directory / path)
    roots = ("license", "licence", "notice", "copying", "copyright")
    for path in directory.rglob("*"):
        relative = path.relative_to(directory)
        if any(part in (".git", "target", "__pycache__") for part in relative.parts):
            continue
        name = path.name.lower()
        notice_name = any(name == root or any(name.startswith(root + suffix) for suffix in (".", "-", "_")) for root in roots)
        notice_directory = any(part.lower() in ("license", "licence", "licenses", "licences") for part in relative.parts[:-1])
        if path.is_file() and (notice_name or notice_directory):
            paths.add(path)
    if not paths and allowed != directory and package["source"] is not None:
        # A Git workspace can keep a shared grant at its checkout root.
        paths.update(path for path in allowed.iterdir() if path.is_file() and any(path.name.lower().startswith(root) for root in roots))
    if not paths and (package["source"] or "").startswith("registry+"):
        notices = notices or Path(__file__).resolve().parents[1] / "licenses/upstream"
        return reviewed_notice(package, notices)
    require(paths, f"missing third-party license text: {package['id']}")
    resolved = {path.resolve() for path in paths}
    require(all(path.is_relative_to(allowed) and path.is_file() for path in resolved), "license path escapes recorded source inputs or is absent")
    return resolved


def verify_registry_source(package, locked, cache=None):
    if not (package["source"] or "").startswith("registry+"):
        return
    matches = [p for p in locked if (p["name"], p["version"], p.get("source")) ==
               (package["name"], package["version"], package["source"])]
    require(len(matches) == 1, "registry package is absent or ambiguous in the pinned lock")
    directory = Path(package["manifest_path"]).parent.resolve()
    cache = cache or Path(os.environ["CARGO_HOME"]) / "registry/cache"
    prefix = package["name"] + "-" + package["version"]
    archive = cache / directory.parent.name / (prefix + ".crate")
    require(file_digest(archive) == matches[0]["checksum"], "cached registry archive differs from the lock checksum")
    expected = set()
    with tarfile.open(archive, "r:gz") as contents:
        for member in contents:
            require(member.isdir() or member.isfile(), "registry source contains a link or special file")
            if not member.isfile():
                continue
            path = Path(member.name)
            require(path.parts[0] == prefix and not path.is_absolute() and ".." not in path.parts, "invalid registry source path")
            relative = path.relative_to(prefix)
            require(relative not in expected, "duplicate registry source file")
            expected.add(relative)
            actual = directory / relative
            require(actual.resolve().is_relative_to(directory) and not actual.is_symlink(), "registry source file escaped its archive")
            with contents.extractfile(member) as stream:
                require(file_digest(actual) == digest(stream.read()), "registry source differs from the locked archive: " + str(relative))
    members = list(directory.rglob("*"))
    require(not any(p.is_symlink() for p in members), "registry source contains an added symlink")
    actual = {p.relative_to(directory) for p in members if p.is_file()}
    require(actual - {Path(".cargo-ok"), Path(".cargo-checksum.json")} == expected, "registry source inventory differs from its locked archive")


def identity(source, sdk):
    clean(source)
    clean(sdk)
    source_commit = head(source)
    require(source_commit == RUNTIME_SOURCE_COMMIT, "runtime source does not match the release pin")
    profile = source / "specs/avm-vm/wasmtime-release-profile.v1"
    require(profile.read_bytes() == (sdk / "profiles/wasmtime-release-profile.v1").read_bytes(), "source/SDK profile mismatch")
    lock = source / "Cargo.lock"
    require(capture(["git", "ls-files", "--error-unmatch", "Cargo.lock"], source) == "Cargo.lock", "runtime lock must be committed")
    fields = parse_profile(profile.read_bytes())
    require(fields["cargo_lock_sha256"] == file_digest(lock), "profile does not bind the actual runtime lock")
    locked = tomllib.loads(lock.read_text())["package"]
    for name, key in [("wasmtime", "wasmtime"), ("cranelift-codegen", "cranelift_codegen"), ("wasmparser", "wasmparser")]:
        matches = [p for p in locked if p["name"] == name and p["version"] == fields[key + "_version"]]
        require(len(matches) == 1 and matches[0].get("checksum") == fields[key + "_sha256"], f"profile crate checksum mismatch: {name}")
    host_guest = capture(["git", "rev-parse", "HEAD:node/libs/avm-contract-sdk"], source)
    bundled_guest = capture(["git", "rev-parse", "HEAD:crates/avm-contract-sdk"], sdk)
    require(host_guest == HOST_GUEST_TREE, "runtime guest tree differs from SDK 0.8.0")
    require(bundled_guest == BUNDLED_GUEST_TREE, "bundled guest tree differs from SDK 0.8.0")
    return dict(source_commit=source_commit, sdk_commit=head(sdk), profile_sha256=file_digest(profile), lock_sha256=file_digest(lock))


def build(source, sdk, output, gates):
    require(os.environ.get("AVM_SDK_QUALIFICATION") == "1"
            or os.environ.get("AVM_SDK_POD_QUALIFICATION") == "1", "use a bounded qualification launcher")
    cpus = len(os.sched_getaffinity(0))
    require(cpus >= 2 and os.environ.get("CARGO_BUILD_JOBS") == str(cpus),
            "build requires at least 2 allowed CPUs and jobs equal to their count")
    ids = identity(source, sdk)
    qualification = json.loads(gates.read_bytes())
    require(qualification.get("passed") is True and qualification.get("gates"), "combined source gates have not passed")
    for field in ("source_commit", "sdk_commit"):
        require(qualification[field] == ids[field], "gates do not belong to these exact heads")
    for gate in qualification["gates"]:
        require(gate["passed"] and gate["exit_code"] == 0, "known-red source gate")
        require(file_digest(gates.parent / (gate["name"] + ".log")) == gate["log_sha256"], "gate log missing or changed")
    output.mkdir(parents=True, exist_ok=False)
    target = Path(os.environ["CARGO_TARGET_DIR"]).resolve()
    require(not target.is_relative_to(source) and not target.is_relative_to(sdk), "target directory must be outside source")
    profile = parse_profile((source / "specs/avm-vm/wasmtime-release-profile.v1").read_bytes())
    rustc = capture(["rustc", "-vV"], source)
    cargo = capture(["cargo", "-vV"], source)
    compiler = Path(capture(["rustc", "--print", "sysroot"], source)) / "bin/rustc"
    require(capture([str(compiler), "-vV"], source) == rustc, "effective compiler/sysroot mismatch")
    require(f"release: {profile['rustc_version']}" in rustc.splitlines() and f"commit-hash: {profile['rustc_commit']}" in rustc.splitlines(), "rustc identity mismatch")
    require(f"release: {profile['cargo_version']}" in cargo.splitlines() and f"commit-hash: {profile['cargo_commit']}" in cargo.splitlines(), "Cargo identity mismatch")
    linker = Path(shutil.which("cc")).resolve()
    native_linker = native_linker_inputs(compiler, linker, source)
    # Private locations; the executables and package() publish them only by PUBLIC_ROOTS.
    roots = {"cargo": str(Path(os.environ["CARGO_HOME"])), "sdk": str(Path(__file__).resolve().parents[1]),
             "source": str(source), "target": str(target), "toolchain": str(compiler.parent.parent)}
    # Keep host feature detection dynamic. Compiling the host itself for v3 can
    # constant-fold is_x86_feature_detected! and bypass the engine's CPU rejection.
    # The accepted profile separately fixes Cranelift's guest target to v3.
    # rustc applies the last matching remapping: the Cargo home goes first, so a
    # source or target directory inside it still maps by its own root.
    flags = "--cfg tokio_unstable -Ctarget-cpu=x86-64 " + " ".join(
        f"--remap-path-prefix={roots[name]}={PUBLIC_ROOTS[name]}" for name in ("cargo", "source", "target"))
    flags += " " + " ".join(native_linker["rustflags"])
    environment = os.environ.copy()
    environment.update(RUSTFLAGS=flags, CARGO_INCREMENTAL="0", SOURCE_DATE_EPOCH="0",
                       RUSTC=str(compiler),
                       CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=str(linker),
                       RUSTC_WRAPPER="", RUSTC_WORKSPACE_WRAPPER="")
    environment.pop("CARGO_ENCODED_RUSTFLAGS", None)
    environment.pop("CARGO_BUILD_RUSTFLAGS", None)
    environment.pop("RUSTC_BOOTSTRAP", None)
    argv = ["cargo", "build", "--locked", "--offline", "--release", "--message-format=json", "-p", "avm-contract-build", "--bin", "avm-contract-build", "-p", "avm-test-harness", "--bin", "avm-local-stand"]
    with (output / "cargo-artifacts.jsonl").open("wb") as stdout, (output / "build.log").open("wb") as stderr:
        process = subprocess.run(argv, cwd=source, env=environment, stdout=stdout, stderr=stderr)
    require(process.returncode == 0, "release binary build failed; retained build.log")
    # Cargo reports in completion order; keep the same records in a canonical
    # order, with build-finished last, so identical inputs give identical bytes.
    *records, finished = (output / "cargo-artifacts.jsonl").read_bytes().splitlines(keepends=True)
    (output / "cargo-artifacts.jsonl").write_bytes(b"".join(sorted(records)) + finished)
    ids_after = identity(source, sdk)
    require(ids_after == ids, "build inputs changed")
    messages = [json.loads(line) for line in (output / "cargo-artifacts.jsonl").read_text().splitlines() if line.startswith("{")]
    artifacts = [entry for entry in messages if entry.get("reason") == "compiler-artifact"]
    executed = {}
    (output / "bin").mkdir()
    platform = {}
    for name in BINARIES:
        entries = [item for item in artifacts if item.get("target", {}).get("name") == name and item.get("executable")]
        require(len(entries) == 1, "missing or ambiguous Cargo executable receipt")
        binary = Path(entries[0]["executable"])
        require(binary.is_relative_to(target), "Cargo output outside selected target")
        shutil.copyfile(binary, output / "bin" / name)
        (output / "bin" / name).chmod(0o755)
        executed["bin/" + name] = file_digest(binary)
        elf = capture(["readelf", "--version-info", str(binary)], source)
        glibc = sorted(set(re.findall(r"GLIBC_([0-9]+\.[0-9]+)", elf)), key=lambda v: tuple(map(int, v.split("."))))
        dynamic = capture(["readelf", "-d", str(binary)], source)
        platform[name] = {"minimum_glibc": glibc[-1] if glibc else None,
                          "needed": re.findall(r"Shared library: \[([^]]+)\]", dynamic)}
    metadata = json.loads(capture(["cargo", "metadata", "--locked", "--offline", "--format-version", "1"], source))
    actual_ids = {item["package_id"] for item in artifacts}
    packages = [package for package in metadata["packages"] if package["id"] in actual_ids]
    require({p["id"] for p in packages} == actual_ids, "artifact package absent from locked metadata")
    locked = tomllib.loads((source / "Cargo.lock").read_text())["package"]
    for package in packages:
        verify_registry_source(package, locked)
    wasmtime_ids = {p["id"] for p in packages if p["name"] == "wasmtime"}
    require(len(wasmtime_ids) == 1, "ambiguous or absent built Wasmtime")
    wasmtime_build = engine_library_artifact(artifacts, next(iter(wasmtime_ids)))
    engine_features = sorted(wasmtime_build["features"])
    require(set(profile["wasmtime_required_features"].split(",")) <= set(engine_features),
            "built Wasmtime lacks a required explicit-config feature")
    require("component-model-async" not in engine_features, "unqualified component async build feature")
    require(engine_features == qualification.get("engine_qualification", {}).get("sdk_wasmtime_features"),
            "packaged Wasmtime features differ from the qualified SDK graph")
    rust_notices, license_files = toolchain_notices(compiler.parent.parent, rustc)
    notices = []
    for package in sorted(packages, key=lambda p: p["id"]):
        directory = Path(package["manifest_path"]).parent
        paths = license_paths(package, source)
        texts = []
        for index, path in enumerate(sorted(paths)):
            data = path.read_bytes()
            name = f"licenses/third-party/{digest(package['id'].encode())[:16]}-{index}.txt"
            license_files[name] = data
            texts.append({"file": name, "sha256": digest(data), "upstream_path": os.path.relpath(path, directory)})
        notices.append({"name": package["name"], "version": package["version"], "package_id": package["id"],
                        "source": package["source"], "license_expression": package["license"], "texts": texts})
    for name, data in license_files.items():
        path = output / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    (output / "THIRD-PARTY-NOTICES.json").write_bytes(json_bytes({"scope": "Packages reported by Cargo compiler-artifact for these two host executables, including build dependencies; each retains its own grant. Rust standard-library and toolchain notices are recorded separately.", "packages": notices, "rust_toolchain": rust_notices}))
    receipt = {"schema": "gosh.avm-sdk.build.v1", **ids, "binaries": executed,
               "target": "x86_64-unknown-linux-gnu", "cpu": "x86-64-v3", "native_target_cpu": "x86-64", "platform": platform,
               "rustc_verbose": rustc, "cargo_verbose": cargo,
               "rustc_binary_sha256": file_digest(compiler),
               "native_linker": native_linker,
               "argv": argv, "rustflags": flags, "source_date_epoch": 0,
               "compiler_artifacts_sha256": file_digest(output / "cargo-artifacts.jsonl"),
               "resolved_features": {item["package_id"]: sorted(item["features"]) for item in artifacts},
               "engine_builds": {name: {"package_id": wasmtime_build["package_id"],
                                         "features": engine_features,
                                         "scope": "Actual shared Wasmtime artifact linked by this combined Cargo build"}
                                 for name in BINARIES},
               "source_gates_sha256": file_digest(gates), "path_roots": roots}
    (output / "build.json").write_bytes(json_bytes(receipt))
    print(json.dumps({"built": ids, "binaries": executed}))


def public_provenance(build_root, receipt):
    """Derive the published build records; the private originals stay in build_root."""
    roots = receipt.get("path_roots")
    require(isinstance(roots, dict) and roots.keys() == PUBLIC_ROOTS.keys()
            and all(isinstance(path, str) and Path(path).is_absolute() for path in roots.values())
            and len(set(roots.values())) == len(roots), "build receipt lacks its private path roots")
    names = {path: PUBLIC_ROOTS[name] for name, path in roots.items()}
    # One pass, deepest root first, so a public name is never rewritten again.
    pattern = re.compile("|".join(re.escape(path) for path in sorted(names, key=len, reverse=True)))

    def public(value):
        if isinstance(value, str):
            return pattern.sub(lambda match: names[match.group()], value)
        if isinstance(value, list):
            return [public(item) for item in value]
        if isinstance(value, dict):
            result = {public(key): public(item) for key, item in value.items()}
            require(len(result) == len(value), "public build paths collide")
            return result
        return value

    records = [json_object(line) for line in (build_root / "cargo-artifacts.jsonl").read_bytes().splitlines() if line.strip()]
    # Keep build() order rules: canonical record order, build-finished last.
    *rows, finished = [(json.dumps(public(row), sort_keys=True) + "\n").encode() for row in records]
    artifacts = b"".join(sorted(rows)) + finished
    directories = {row["package_id"]: os.path.dirname(row["manifest_path"]) for row in records if "manifest_path" in row}
    notices = json_object((build_root / "THIRD-PARTY-NOTICES.json").read_bytes())
    texts = []
    for package in notices["packages"]:
        # Name texts and their origins by public locations, as build() does by private ones.
        directory = directories[package["package_id"]]
        prefix = "licenses/third-party/" + digest(public(package["package_id"]).encode())[:16]
        for index, text in enumerate(package["texts"]):
            origin = os.path.normpath(os.path.join(directory, text["upstream_path"]))
            text["upstream_path"] = os.path.relpath(public(origin), public(directory))
            texts.append((text, f"{prefix}-{index}.txt"))
    texts += [(text, text["file"]) for text in notices["rust_toolchain"]["texts"]]
    files = {}
    for text, name in texts:
        path = build_root / text["file"]
        require(path.is_file() and not path.is_symlink() and path.resolve().is_relative_to((build_root / "licenses").resolve()),
                "packaged license text is absent, a symlink or outside the build")
        files[name] = path.read_bytes()
        text["file"] = name
    notices = public(notices)
    notices["packages"].sort(key=lambda package: package["package_id"])
    published = public(receipt)
    published["compiler_artifacts_sha256"] = digest(artifacts)
    files.update({"provenance/build.json": json_bytes(published), "provenance/cargo-artifacts.jsonl": artifacts,
                  "THIRD-PARTY-NOTICES.json": json_bytes(notices)})
    return files


def sdk_payload(sdk):
    files = {}
    for prefix in ("crates/avm-contract-sdk", "host", "examples", "docs", "scripts", "licenses/upstream", "README.md", "LICENSE.md", "Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "rustfmt.toml", ".cargo/config.toml", "profiles"):
        files.update(tracked_files(sdk, prefix))
    return files


def package(source, sdk, build_root, output):
    ids = identity(source, sdk)
    receipt_bytes = (build_root / "build.json").read_bytes()
    receipt = json.loads(receipt_bytes)
    require(all(receipt.get(key) == value for key, value in ids.items()), "build receipt belongs to different inputs")
    require(file_digest(build_root / "cargo-artifacts.jsonl") == receipt["compiler_artifacts_sha256"], "Cargo artifact evidence changed")
    built = artifact_records((build_root / "cargo-artifacts.jsonl").read_bytes())
    files = sdk_payload(sdk)
    for name in BINARIES:
        data = (build_root / "bin" / name).read_bytes()
        require(digest(data) == receipt["binaries"]["bin/" + name], "binary changed since actual Cargo build")
        require(file_digest(Path(built[name]["executable"])) == digest(data), "package binary differs from Cargo's actual executable")
        files["bin/" + name] = data
    files.update(public_provenance(build_root, receipt))
    files["licenses/Acki-Nacki-Node-LICENSE.md"] = (source / "LICENSE.md").read_bytes()
    files["provenance/runtime.Cargo.lock"] = (source / "Cargo.lock").read_bytes()
    tag = f"avm-dev-{ids['source_commit'][:12]}-sdk-{ids['sdk_commit'][:12]}"
    manifest = {
        "schema": "gosh.avm-sdk.release.v2", "bundle_version": BUNDLE_VERSION, "guest_version": "0.1.1", "release_tag": tag,
        "ackinacki_repository": "gosh-sh/acki-nacki", "ackinacki_commit": ids["source_commit"],
        "sdk_repository": "gosh-sh/avm-sdk", "sdk_commit": ids["sdk_commit"],
        "wasmtime_profile_sha256": ids["profile_sha256"], "runtime_lock_sha256": ids["lock_sha256"],
        "build_receipt_sha256": digest(files["provenance/build.json"]), "third_party_notices_sha256": digest(files["THIRD-PARTY-NOTICES.json"]),
        "rust_toolchain": "1.98.0", "target": receipt["target"], "cpu": receipt["cpu"], "platform": receipt["platform"],
        "license_scope": {"guest_and_sdk": "LICENSE.md", "host_tools": "licenses/Acki-Nacki-Node-LICENSE.md", "dependencies": "THIRD-PARTY-NOTICES.json"},
    }
    # No published file, the executables included, may name a private build location.
    private = {form.encode() for path in receipt["path_roots"].values() for form in (path, json.dumps(path)[1:-1])}
    for name, data in files.items():
        require(not any(form in data for form in private), "private build path in published " + name)
    archive = write_package(files, manifest, output)
    print(json.dumps({"packaged": tag, "sha256": file_digest(archive),
                      "private_build_receipt_sha256": digest(receipt_bytes),
                      "published_build_receipt_sha256": digest(files["provenance/build.json"])}))


def repackage(sdk, archive, checksum, base_tag, expected_sha, output):
    """Package the SDK sources with the verified host tools of the 0.7.6 bundle (built for 0.7.5)."""
    clean(sdk)
    require(file_digest(archive) == expected_sha, "base archive differs from the qualified release")
    base = verify_archive(archive, checksum, base_tag)
    manifest = json_object(base["BUILD-MANIFEST.json"])
    require(manifest["bundle_version"] == "0.7.6", "expected a verified 0.7.6 base bundle")
    require(manifest["sdk_commit"] == capture(["git", "rev-parse", "HEAD^"], sdk),
            "base bundle must match the SDK parent")
    files = sdk_payload(sdk)
    profile = "profiles/wasmtime-release-profile.v1"
    require(files[profile] == base[profile], "reused host tools cannot change the runtime profile")
    for name, data in base.items():
        if (name.startswith(("bin/", "provenance/", "licenses/third-party/", "licenses/toolchain/"))
                or name in {"licenses/Acki-Nacki-Node-LICENSE.md", "THIRD-PARTY-NOTICES.json"}):
            files[name] = data
    receipt = json_object(base["provenance/build.json"])
    # A base that already reuses host tools keeps naming the release that built them.
    reuse = receipt.setdefault("host_tools_reuse", {
        "release_tag": base_tag,
        "archive_sha256": expected_sha,
        "build_receipt_sha256": manifest["build_receipt_sha256"],
        "sdk_commit": receipt["sdk_commit"],
    })
    sdk_commit = head(sdk)
    receipt["sdk_commit"] = sdk_commit
    files["provenance/build.json"] = json_bytes(receipt)
    tag = f"avm-dev-{manifest['ackinacki_commit'][:12]}-sdk-{sdk_commit[:12]}"
    manifest.update(bundle_version=BUNDLE_VERSION, release_tag=tag, sdk_commit=sdk_commit,
                    build_receipt_sha256=digest(files["provenance/build.json"]))
    result = write_package(files, manifest, output)
    print(json.dumps({"packaged": tag, "sha256": file_digest(result), "host_tools_reused_from": reuse["release_tag"]}))


def write_package(files, manifest, output):
    files["BUILD-MANIFEST.json"] = json_bytes(manifest)
    files["SHA256SUMS"] = "".join(f"{digest(data)}  {name}\n" for name, data in sorted(files.items())).encode()
    output.mkdir(parents=True, exist_ok=False)
    archive = output / ARCHIVE
    with archive.open("xb") as destination, gzip.GzipFile(filename="", fileobj=destination, mode="wb", mtime=0) as compressed:
        with tarfile.open(fileobj=compressed, mode="w", format=tarfile.USTAR_FORMAT) as bundle:
            for name, data in sorted(files.items()):
                item = tarfile.TarInfo(ROOT + "/" + name)
                item.size = len(data)
                item.mode = 0o755 if name.startswith("bin/") or name.endswith(".sh") else 0o644
                item.uid = item.gid = item.mtime = 0
                item.uname = item.gname = ""
                bundle.addfile(item, io.BytesIO(data))
    checksum = output / (ARCHIVE + ".sha256")
    checksum.write_text(f"{file_digest(archive)}  {ARCHIVE}\n")
    verify_archive(archive, checksum, manifest["release_tag"])
    return archive


def main():
    normalize_scratch_environment()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("check-inputs", "build", "package", "repackage"))
    parser.add_argument("--source", type=Path)
    parser.add_argument("--sdk", required=True, type=Path)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--gates", type=Path)
    parser.add_argument("--build-root", type=Path)
    parser.add_argument("--base-archive", type=Path)
    parser.add_argument("--base-checksum", type=Path)
    parser.add_argument("--base-tag")
    parser.add_argument("--base-sha256")
    args = parser.parse_args()
    if args.command == "check-inputs":
        require(args.source, "--source is required")
        print(json.dumps(identity(args.source.resolve(), args.sdk.resolve()), sort_keys=True))
        return
    require(args.output, "--output is required")
    if args.command == "build":
        require(args.source and args.gates, "--source and --gates are required")
        build(args.source.resolve(), args.sdk.resolve(), args.output.resolve(), args.gates.resolve())
    elif args.command == "package":
        require(args.source and args.build_root, "--source and --build-root are required")
        package(args.source.resolve(), args.sdk.resolve(), args.build_root.resolve(), args.output.resolve())
    else:
        require(args.base_archive and args.base_checksum and args.base_tag and args.base_sha256,
                "--base-archive, --base-checksum, --base-tag and --base-sha256 are required")
        repackage(args.sdk.resolve(), args.base_archive.resolve(), args.base_checksum.resolve(),
                  args.base_tag, args.base_sha256, args.output.resolve())


if __name__ == "__main__":
    main()
