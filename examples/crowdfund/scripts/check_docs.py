#!/usr/bin/env python3
"""Check README.md and docs/SPEC.md against the real contract source --
fails on a mismatch. Wired into check.py.

Checks:
  1. Every status-code constant in contracts/crowdfund/src/ids.rs that
     SPEC.md/README.md mentions by name is cited with the SAME numeric
     code, wherever it is named.
  2. core/src/lib.rs's own MAX_PLEDGERS value matches docs/SPEC.md's
     own statement of it verbatim -- parsed directly, no hardcoded
     fallback value, and no silently-passed branch (HEADER_BYTES/
     ROW_BYTES are covered by check 6's own arithmetic evaluation
     instead of a second hardcoded copy of the same numbers here).
  3. Every named method in contracts/crowdfund/avm-contract.toml
     ([[abi.methods]] name=...) is mentioned in docs/SPEC.md's own
     Methods section.
  4. The crowdfund.fees_added event is declared in avm-contract.toml
     and mentioned in docs/SPEC.md's own Events section.
  5. Every method/event hex id declared in contracts/crowdfund/src/
     ids.rs (the u64 constants, not the u32 status codes) appears in
     docs/SPEC.md with that SAME hex id. Failure to parse any such
     constant out of ids.rs at all is itself an error -- a parser
     regression must not silently pass with zero checks performed.
  6. core/src/lib.rs's own HEADER_BYTES and ROW_BYTES arithmetic
     expressions (e.g. "4 + 16 + 4 + ...") are parsed and evaluated
     directly, not read from the trailing "// NNN" comment alone, and
     cross-checked against both that comment and the byte figures
     docs/SPEC.md states for the header/row layout. An unparsed
     expression is an error, not a silent pass. The init_data field
     list docs/SPEC.md states for "Init parameters" is summed and
     cross-checked against contracts/crowdfund/avm-contract.toml's own
     init_data type length.
  7. Any literal test-count claim ("N tests", "N passed", "N failed")
     in docs/SPEC.md or README.md must match
     scripts/.test_counts.json if that file is present (written by a
     real `cargo test` run); if the file is absent, any such claim is
     itself an error, since an unverifiable count is exactly the stale
     number this check exists to catch. The clean fix is to remove the
     count from prose, not to maintain it by hand.
  8. A banned-phrase scan over every tracked text file in this example
     tree (not just the two docs): process-labels (including bare
     gate-label-shaped tokens like "M3"/"C1"/"R1" in prose, excluding
     this repo's own "campaign M2"-style naming), superseded version
     identifiers, superseded measurements and assistant-attribution
     strings must not appear anywhere. "audited" is allowed only
     immediately preceded by "not ".
  9. Every `docs/<file>.md:N` or `:N-M` citation in docs/SPEC.md/
     README.md must resolve to a real file and real line(s) in the
     bundled SDK docs at the repo root (two levels above this
     example). For a handful of specific topics (CITATION_KEYWORDS),
     the cited range must also still contain the keyword the prose
     attributes to it -- a citation pointing at real lines that no
     longer say what the prose claims is a drifted citation too, not
     just one pointing past the end of a file.
  10. README.md and docs/SPEC.md (only -- not scripts/e2e.py or the
      test suite) must not contain process-narrative words
      ("earlier", "previously", "originally", "retracted", "formerly")
      that read as revision history rather than a stated fact.

This is a doc/code consistency check, not a style or prose check: it
only fails on a concrete numeric, naming, or banned-phrase mismatch.
"""
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
# The bundled SDK docs this example's own SPEC.md/README.md cite as
# "docs/<file>.md:N" live at the repo root, two levels above
# examples/crowdfund (ROOT here) -- not inside this example's own tree.
SDK_DOCS_ROOT = ROOT.parent.parent / "docs"


def read(path):
    return (ROOT / path).read_text()


def check_status_codes(errors):
    ids_rs = read("contracts/crowdfund/src/ids.rs")
    spec = read("docs/SPEC.md")
    readme = read("README.md")
    codes = dict(re.findall(r"pub const (\w+): u32 = (\d+);", ids_rs))
    if not codes:
        errors.append("contracts/crowdfund/src/ids.rs: no `pub const NAME: u32 = NNNN;` status "
                       "codes found at all (parser or file problem)")
    for name, code in codes.items():
        # SPEC.md cites codes as "NAME_IN_CAPS(nnnn)" or "`NAME`(nnnn)" in
        # the Methods table/text; accept either the exact constant name
        # or its ids.rs spelling, case-sensitive to the constant itself.
        pattern = re.compile(re.escape(name) + r"\D{0,3}(\d{4})")
        for label, text in (("docs/SPEC.md", spec), ("README.md", readme)):
            for match in pattern.finditer(text):
                found_code = match.group(1)
                if found_code != code:
                    errors.append(
                        f"{label} cites {name} as {found_code}, but "
                        f"contracts/crowdfund/src/ids.rs defines {name} = {code}"
                    )


def check_core_constants(errors):
    """MAX_PLEDGERS must be found in core/src/lib.rs and stated verbatim
    in docs/SPEC.md -- no hardcoded fallback value, and no silently-passed
    branch: a value this check cannot find or cannot confirm in the docs
    is an error, not a skip. HEADER_BYTES/ROW_BYTES are checked by
    check_layout_arithmetic's own evaluation instead of a second,
    separately-hardcoded copy of the same numbers here."""
    core_rs = read("core/src/lib.rs")
    spec = read("docs/SPEC.md")

    m = re.search(r"pub const MAX_PLEDGERS: usize = (\d+);", core_rs)
    if not m:
        errors.append("core/src/lib.rs: could not find `pub const MAX_PLEDGERS: usize = NNN;`")
        return
    real_value = m.group(1)
    if f"MAX_PLEDGERS = {real_value}" not in spec:
        errors.append(f"docs/SPEC.md does not state MAX_PLEDGERS = {real_value} verbatim")


def check_methods_declared(errors):
    toml_text = read("contracts/crowdfund/avm-contract.toml")
    spec = read("docs/SPEC.md")
    method_names = re.findall(r'\[\[abi\.methods\]\]\s*\nname = "([^"]+)"', toml_text)
    if not method_names:
        errors.append("avm-contract.toml: no [[abi.methods]] entries found at all (parser or file problem)")
    for name in method_names:
        if name == "crowdfund.deploy":
            continue  # init, not a dispatched business method -- not in the Methods table
        if name not in spec:
            errors.append(f"docs/SPEC.md does not mention method '{name}' declared in avm-contract.toml")


def check_events_declared(errors):
    toml_text = read("contracts/crowdfund/avm-contract.toml")
    spec = read("docs/SPEC.md")
    event_names = re.findall(r'\[\[abi\.events\]\]\s*\nname = "([^"]+)"', toml_text)
    for name in event_names:
        if name not in spec:
            errors.append(f"docs/SPEC.md does not mention event '{name}' declared in avm-contract.toml")


def check_hex_ids(errors):
    """Every u64 hex-id constant in ids.rs (method/event selectors, not
    the u32 status codes above) must appear in docs/SPEC.md with that
    exact hex value. Zero constants parsed is an error, not a pass --
    a change to ids.rs's own generated format must not silently defeat
    this check."""
    ids_rs = read("contracts/crowdfund/src/ids.rs")
    spec = read("docs/SPEC.md")
    hex_ids = re.findall(r"pub const (\w+): u64 = (0x[0-9a-fA-F]+);", ids_rs)
    if not hex_ids:
        errors.append("contracts/crowdfund/src/ids.rs: no `pub const NAME: u64 = 0x...;` "
                       "hex-id constants found at all (parser or file problem)")
        return
    for name, hex_value in hex_ids:
        if name == "DEPLOY":
            continue  # not a dispatched method_id; off-chain deploy tooling only, per its own comment
        normalized = hex_value.lower()
        if normalized not in spec.lower():
            errors.append(
                f"docs/SPEC.md does not cite {name}'s hex id {hex_value} "
                f"(contracts/crowdfund/src/ids.rs)"
            )


def check_layout_arithmetic(errors):
    """Evaluate HEADER_BYTES/ROW_BYTES as arithmetic, not just their
    trailing comment, and cross-check against both that comment and
    docs/SPEC.md's own stated byte figures. Also sums docs/SPEC.md's
    own init_data field list and cross-checks it against
    avm-contract.toml's init_data type length."""
    core_rs = read("core/src/lib.rs")
    spec = read("docs/SPEC.md")
    toml_text = read("contracts/crowdfund/avm-contract.toml")

    def eval_expr(name):
        m = re.search(rf"pub const {name}: usize = ([^;]+);", core_rs)
        if not m:
            errors.append(f"core/src/lib.rs: could not find `pub const {name}: usize = ...;` to parse")
            return None
        expr = m.group(1)
        if not re.fullmatch(r"[0-9+\s]+", expr):
            errors.append(
                f"core/src/lib.rs: {name}'s initializer `{expr.strip()}` is not a plain "
                f"sum-of-literals expression this check knows how to evaluate -- update "
                f"check_layout_arithmetic to parse the new form, do not remove the check"
            )
            return None
        return sum(int(term) for term in expr.split("+"))

    comment_vals = {
        "HEADER_BYTES": re.search(r"HEADER_BYTES: usize = [^;]*;\s*//\s*(\d+)", core_rs),
        "ROW_BYTES": re.search(r"ROW_BYTES: usize = [^;]*;\s*//\s*(\d+)", core_rs),
    }
    for name in ("HEADER_BYTES", "ROW_BYTES"):
        evaluated = eval_expr(name)
        if evaluated is None:
            continue
        m = comment_vals[name]
        if not m:
            errors.append(f"core/src/lib.rs: {name} has no trailing `// NNN` comment to cross-check against")
            continue
        commented = int(m.group(1))
        if evaluated != commented:
            errors.append(
                f"core/src/lib.rs: {name}'s initializer evaluates to {evaluated}, "
                f"but its own trailing comment says {commented}"
            )
            continue
        if f"{evaluated} bytes" not in spec:
            errors.append(
                f"docs/SPEC.md never states \"{evaluated} bytes\" for {name} "
                f"(core/src/lib.rs evaluates it to {evaluated})"
            )

    # init_data: parse docs/SPEC.md's own `name:type` field list (the
    # "funding_currency_id:u32 | goal:u128 | ..." line) and sum known
    # type widths, then cross-check against avm-contract.toml's
    # init_data type `len`. An unparsed type name is an error.
    toml_len_match = re.search(r'name = "init_data"\nlen = (\d+)', toml_text)
    if not toml_len_match:
        errors.append("contracts/crowdfund/avm-contract.toml: could not find init_data's own `len = NNN`")
        return
    toml_len = int(toml_len_match.group(1))
    if "## Init parameters" not in spec:
        errors.append("docs/SPEC.md has no \"Init parameters\" section to check init_data's field list against")
        return
    params_section = spec.split("## Init parameters")[1].split("##")[0]
    field_list_match = re.search(r"`([a-z_]+:\w+(?:\(\d+\))?(?:\s*\|\s*[a-z_]+:\w+(?:\(\d+\))?)+)`", params_section)
    if not field_list_match:
        errors.append(
            "docs/SPEC.md's \"Init parameters\" section has no parseable "
            "`name:type | name:type | ...` field list to sum against init_data's own length"
        )
        return
    TYPE_WIDTHS = {"u32": 4, "u64": 8, "u128": 16}
    total = 0
    unparsed = []
    for field in field_list_match.group(1).split("|"):
        field = field.strip()
        m = re.match(r"[a-z_]+:(\w+)(?:\((\d+)\))?$", field)
        if not m:
            unparsed.append(field)
            continue
        type_name, explicit_width = m.group(1), m.group(2)
        if explicit_width is not None:
            total += int(explicit_width)
        elif type_name in TYPE_WIDTHS:
            total += TYPE_WIDTHS[type_name]
        else:
            unparsed.append(field)
    if unparsed:
        errors.append(
            f"docs/SPEC.md's \"Init parameters\" field list has field(s) this check cannot "
            f"size: {unparsed} -- update TYPE_WIDTHS or the field's own `(NN)` annotation, "
            f"do not remove the check"
        )
    elif total != toml_len:
        errors.append(
            f"docs/SPEC.md's \"Init parameters\" field sizes sum to {total}, but "
            f"avm-contract.toml's own init_data type declares len = {toml_len}"
        )


TEST_COUNT_PATTERN = re.compile(r"(\d+)\s+tests?\b.{0,20}?\b(run|passed|failed)", re.IGNORECASE)


def check_test_counts(errors):
    """Any literal test-count claim in the docs must match a real
    cargo-test run recorded in scripts/.test_counts.json; absent that
    file, any such claim is an error -- an unverifiable number is
    exactly what this check exists to catch. Removing the count from
    prose (as this checkout currently does) passes trivially."""
    spec = read("docs/SPEC.md")
    readme = read("README.md")
    counts_path = ROOT / "scripts/.test_counts.json"
    baseline = json.loads(counts_path.read_text()) if counts_path.exists() else None
    for label, text in (("docs/SPEC.md", spec), ("README.md", readme)):
        for match in TEST_COUNT_PATTERN.finditer(text):
            claimed = int(match.group(1))
            if baseline is None:
                errors.append(
                    f"{label} states a literal test count ({match.group(0)!r}) but "
                    f"scripts/.test_counts.json does not exist to verify it against -- "
                    f"either remove the count or regenerate that file from a real `cargo test` run"
                )
                continue
            key = match.group(2).lower()
            real = baseline.get(key)
            if real is not None and real != claimed:
                errors.append(
                    f"{label} states {claimed} tests {key}, but scripts/.test_counts.json "
                    f"(from a real cargo test run) says {real}"
                )


CITATION_PATTERN = re.compile(r"docs/([a-z-]+\.md):(\d+)(?:-(\d+))?")
# For these four specific topics, the cited line range must actually
# contain the keyword the surrounding prose attributes to it. Keyed by a
# TRIGGER PHRASE expected shortly before the citation in the prose, not by
# the cited line number itself -- keying by line number would let a
# corrupted citation that shifts the cited range escape the check
# entirely (caught directly: an earlier version of this table kept the
# keyword under the ORIGINAL start line, so moving the citation to a
# different, still-valid-looking range silently skipped the keyword
# check instead of failing it).
CITATION_KEYWORDS = [
    ("callback budget", "fuel-and-fees.md", "fixed callback fee"),
    ("VM_ACCOUNT_FROZEN", "statuses-and-errors.md", "VM_ACCOUNT_FROZEN"),
    ("FullReplace", "runtime-limits.md", "FullReplace"),
    ("Which Routes Are Free", "fuel-and-fees.md", "Which Routes Are Free"),
]


def check_citations(errors):
    """Every `docs/<file>.md:N` or `:N-M` citation in SPEC.md/README.md
    must resolve to a real file and real line(s) in the bundled SDK docs
    at the repo root (two levels above this example). For the four
    specific topics in CITATION_KEYWORDS, whenever the text shortly
    before a citation to the matching file names the topic's own
    trigger phrase, the cited range must also contain the attributed
    keyword -- a citation pointing at real lines that no longer say
    what the prose claims is still a drifted citation and must fail,
    not just a citation pointing past the end of a file."""
    if not SDK_DOCS_ROOT.is_dir():
        errors.append(f"citation check: {SDK_DOCS_ROOT} does not exist -- "
                       f"cannot verify any docs/<file>.md citation")
        return
    spec = read("docs/SPEC.md")
    readme = read("README.md")
    for label, text in (("docs/SPEC.md", spec), ("README.md", readme)):
        for match in CITATION_PATTERN.finditer(text):
            fname, start, end = match.group(1), int(match.group(2)), match.group(3)
            end = int(end) if end else start
            doc_path = SDK_DOCS_ROOT / fname
            if not doc_path.is_file():
                errors.append(f"{label} cites docs/{fname}, which does not exist under {SDK_DOCS_ROOT}")
                continue
            lines = doc_path.read_text().splitlines()
            if end > len(lines) or start < 1:
                errors.append(
                    f"{label} cites docs/{fname}:{start}"
                    + (f"-{end}" if end != start else "")
                    + f", but that file only has {len(lines)} lines"
                )
                continue
            # Context is the whole surrounding paragraph (blank-line to
            # blank-line), not a fixed character window -- the trigger
            # phrase can land before OR after the citation within the
            # same paragraph depending on how the sentence is built.
            para_start = text.rfind("\n\n", 0, match.start())
            para_end = text.find("\n\n", match.end())
            context = text[(para_start if para_start != -1 else 0):
                            (para_end if para_end != -1 else len(text))].lower()
            for trigger, trigger_fname, keyword in CITATION_KEYWORDS:
                if trigger_fname != fname or trigger.lower() not in context:
                    continue
                cited_text = "\n".join(lines[start - 1:end])
                if keyword not in cited_text:
                    errors.append(
                        f"{label} cites docs/{fname}:{start}-{end} near {trigger!r}, "
                        f"but {keyword!r} does not appear in those lines in the current docs "
                        f"(citation likely drifted)"
                    )


# Phrases built only from letters get a \b...\b wrapper so they match as
# whole words, not as substrings of an unrelated, legitimately-still-used
# identifier (e.g. "TTL" must not flag `scripts/e2e.py`'s own `MAX_TTL`
# constant -- underscore is a word character, so `\bTTL\b` never matches
# inside `MAX_TTL`). Numeric/hash/version phrases keep a plain substring
# match since they are not meant to appear as part of any other token.
_ALPHA_ONLY = re.compile(r"^[A-Za-z.]+$")
BANNED_PHRASES = [
    "0.4.0", "0.5.", "0.6.5", "d89a8e7", "state version 9", "1,048,576", "TTL",
    "local-free", "826,733", "82.67", "626,927", "62.69", "57,361", "521",
    "secure", "production-ready", "Claude", "Anthropic", "assistant", "claude.ai",
    "session_", "observed, not documented", "510x", "literal-formula",
    "generous margin over", "PR body", "delivery fee",
]
BANNED_PHRASE_PATTERNS = [
    re.compile(r"\b" + re.escape(phrase) + r"\b") if _ALPHA_ONLY.match(phrase) and phrase.isalpha()
    else re.compile(re.escape(phrase))
    for phrase in BANNED_PHRASES
]
# Gate-label-shaped standalone tokens (uppercase letter + digits, e.g. "V2",
# "D3", "S3", "C5a", "R1", "M3") are case-sensitive on purpose: this
# checkout's own salt strings use the SAME letters lowercase
# ("campaign-m3", "payee-o-...") for unrelated reasons and must not be
# flagged -- only the uppercase, gate-label-shaped form is banned.
BANNED_LABEL_PATTERNS = [
    re.compile(r"\bGate [A-Z]"), re.compile(r"\bGATE "), re.compile(r"\bengagement\b"),
    re.compile(r"\bthis gate\b"), re.compile(r"\bPart 0\b"), re.compile(r"\bPart A\b"),
    re.compile(r"\bPart [0-9A-Z]\b"), re.compile(r"\bthis submission\b"),
    re.compile(r"\bround \d+\b"),
    # Excludes this repo's own legitimate campaign-letter naming convention
    # ("campaign M2", "leg (M2)", documented in SPEC.md's own "Verification"
    # section as campaigns A through P) via a negative lookbehind for an
    # immediately preceding "campaign " or "(" -- without it these would
    # also flag every real campaign reference, not just leftover labels.
    re.compile(r"(?<!campaign )(?<!\()\b[VDSR][0-9]+\b"),
    re.compile(r"(?<!campaign )(?<!\()\bC[0-9]+[a-z]?\b"),
    re.compile(r"(?<!campaign )(?<!\()\bM[0-9]+\b"),
]
SCAN_EXTENSIONS = {".rs", ".py", ".md", ".toml", ".txt"}
SKIP_DIR_NAMES = {"target", "__pycache__", ".git"}
# This checker's own source must define the banned phrases/patterns to scan
# for; excluding it from its own scan is the same reflex as a profanity
# filter not flagging its own wordlist. No other file gets this exemption.
SELF_PATH = Path(__file__).resolve()

# Process-narrative words ("the earlier claim...", "this was previously...",
# "this round of testing...", "the harness's own clock...") read as a
# revision history or a description of how the measurement was taken,
# rather than a stated fact -- banned in the two PROSE docs only
# (README.md, docs/SPEC.md), not in scripts/e2e.py or the test suite, where
# some of the same words are legitimate ("the earlier of the two
# timestamps", "\boriginal\b" is deliberately word-bounded so it never
# matches "originates"/"origin_time", both real identifiers in this
# codebase). "I" is matched case-SENSITIVE (the first-person pronoun only;
# a case-insensitive \bi\b would also flag unrelated lowercase tokens that
# are not this checkout's concern here).
NARRATIVE_WORD_PATTERN = re.compile(
    r"\b(earlier|previously|originally|retracted|formerly|new data|original claim|original|"
    r"round of testing|this round|report as|re-measured|remeasured|methodology tried|harness|"
    r"was tried|turned out|we|again|corrects? the|corrected the|prior|root cause|fully account|"
    r"attempt in this checkout|wrong|artifact)\b",
    re.IGNORECASE,
)
NARRATIVE_WORD_PATTERN_CASE_SENSITIVE = re.compile(r"\bI\b")
# "mistak" is a deliberate word-start-only stem (no trailing \b) so it also
# catches "mistake"/"mistaken"/"mistakes"/"mistaking", not just the bare
# 6-letter token the shared \b...\b group above would require.
NARRATIVE_WORD_STEM_PATTERN = re.compile(r"\bmistak", re.IGNORECASE)
NARRATIVE_WORD_FILES = ("README.md", "docs/SPEC.md")


def check_narrative_words(errors):
    for rel in NARRATIVE_WORD_FILES:
        text = read(rel)
        for pattern in (NARRATIVE_WORD_PATTERN, NARRATIVE_WORD_PATTERN_CASE_SENSITIVE,
                        NARRATIVE_WORD_STEM_PATTERN):
            for match in pattern.finditer(text):
                context = text[max(0, match.start() - 30):match.end() + 10].replace("\n", " ")
                errors.append(f"{rel}: process-narrative word {match.group(0)!r} found: ...{context}...")


def check_banned_phrases(errors):
    for path in sorted(ROOT.rglob("*")):
        if not path.is_file() or path.suffix not in SCAN_EXTENSIONS:
            continue
        if any(part in SKIP_DIR_NAMES for part in path.parts):
            continue
        if path.resolve() == SELF_PATH:
            continue
        rel = path.relative_to(ROOT)
        text = path.read_text(errors="replace")
        for phrase, pattern in zip(BANNED_PHRASES, BANNED_PHRASE_PATTERNS):
            for match in pattern.finditer(text):
                errors.append(f"{rel}: banned phrase {phrase!r} found")
        # "audited" is allowed only immediately preceded by "not " --
        # covers both a standalone "Not audited." sentence and "not
        # audited" appearing inside a longer sentence (as this repo's own
        # educational-disclaimer wording does); anything else ("thoroughly
        # audited", "audited code", bare "audited") is banned.
        for match in re.finditer(r"\baudited\b", text, re.IGNORECASE):
            preceding = text[max(0, match.start() - 4):match.start()].lower()
            if preceding != "not ":
                context = text[max(0, match.start() - 20):match.end() + 5].replace("\n", " ")
                errors.append(f"{rel}: 'audited' found without an immediately preceding 'not ': ...{context}...")
        for pattern in BANNED_LABEL_PATTERNS:
            for match in pattern.finditer(text):
                errors.append(f"{rel}: banned process-label pattern {pattern.pattern!r} matched {match.group(0)!r}")


def main():
    errors = []
    check_status_codes(errors)
    check_core_constants(errors)
    check_methods_declared(errors)
    check_events_declared(errors)
    check_hex_ids(errors)
    check_layout_arithmetic(errors)
    check_test_counts(errors)
    check_citations(errors)
    check_banned_phrases(errors)
    check_narrative_words(errors)
    if errors:
        print("DOC/CODE MISMATCH:")
        for e in errors:
            print(f"  - {e}")
        return 1
    print("PASS: README.md and docs/SPEC.md are consistent with the contract source")
    return 0


if __name__ == "__main__":
    sys.exit(main())
