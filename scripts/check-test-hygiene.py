#!/usr/bin/env python3
"""Tier-1 test hygiene gate for rgctl (see issue #294 and PRACTICES.md).

Enforces four mechanical rules in < 1s with shrinking allowlists in
`scripts/test-hygiene-allowlist.json`:

1. 0-LOC inline `#[cfg(test)]` policy on production `.rs` files in `src/` and
   `crates/*/src/` (excluding `src/tests/` and `crates/rgctl-test-suite/`).
   Only `#[cfg(test)] #[path = "tests/..."] mod ...;` hooks are permitted.
   Legacy files may only shrink or be removed from the allowlist.
2. Root `Cargo.toml` must keep `autotests = false` and declare only approved
   grouped `[[test]]` harnesses (`cli_contracts`, `scale_perf`, `graph_correctness`).
3. No new deprecated `rgctl gql` invocations in tests (`PRACTICES.md` P15).
4. No new subprocess `discover` spawns in in-process test crates
   (`crates/rgctl-test-suite/` and `crates/*/src/tests/`).

Pass `--write-allowlist` (maintainers only when burning down debt) to regenerate
`scripts/test-hygiene-allowlist.json` from the current tree.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
ALLOWLIST_PATH = REPO_ROOT / "scripts" / "test-hygiene-allowlist.json"
APPROVED_ROOT_TESTS = ["cli_contracts", "scale_perf", "graph_correctness"]
APPROVED_SUITE_TESTS = ["conformance", "algorithms", "metamorphic"]

GQL_SUBCMD_RE = re.compile(r'"gql"')
SUBPROCESS_DISCOVER_RE = re.compile(
    r'Command::new\([^)]*\)\s*(?:\.[a-zA-Z0-9_]+\([^)]*\)\s*)*\.(?:arg\(\s*"discover"\s*\)|args\(\s*\[\s*"discover")',
    re.S,
)


def is_external_mod_hook(lines: list[str], start: int) -> tuple[bool, int]:
    """Return (is_hook, next_index) if `#[cfg(test)]` at `start` only declares `mod <name>;`."""
    # Check inline tail on the same line (e.g. `#[cfg(test)] mod tests;`)
    same_line = re.sub(r"^#\[cfg\([^)]*\)\]\s*", "", lines[start].strip())
    if same_line:
        if re.match(r"^(?:pub(?:\([^)]*\))?\s+)?mod\s+[a-zA-Z0-9_]+\s*;\s*$", same_line):
            return True, start + 1
        return False, start
    j = start + 1
    while j < len(lines):
        s = lines[j].strip()
        if not s or s.startswith("//") or s.startswith("#["):
            j += 1
            continue
        if re.match(r"^(?:pub(?:\([^)]*\))?\s+)?mod\s+[a-zA-Z0-9_]+\s*;\s*$", s):
            return True, j + 1
        return False, start
    return False, start


def _skip_rust_char_literal(line: str, k: int) -> int | None:
    """If `line[k]` starts a Rust char literal (not a lifetime like `'a`), return index after closing `'`."""
    n = len(line)
    if k + 2 >= n or line[k] != "'":
        return None
    if line[k + 1] == "\\":
        # Escaped char literal: '\'', '\n', '\x7f', '\u{1234}'
        end = line.find("'", k + 2)
        if end != -1 and end - k <= 12:
            return end + 1
        return None
    if line[k + 2] == "'":
        return k + 3
    return None


def count_inline_cfg_test_lines(path: Path) -> int:
    """Count lines inside inline `#[cfg(test)]` bodies (0 if only `#[path] mod ...;` hooks)."""
    text = path.read_text(encoding="utf-8", errors="replace")
    lines = text.splitlines()
    total = len(lines)
    inline_lines = 0
    i = 0
    while i < total:
        stripped = lines[i].strip()
        if stripped.startswith("#[cfg(test)]") or stripped.startswith("#[cfg(all(test,"):
            is_hook, next_i = is_external_mod_hook(lines, i)
            if is_hook:
                i = next_i
                continue
            # Scan from line `i` (stripping the leading #[cfg(...)] attr) so single-line
            # `#[cfg(test)] mod foo { ... }` and multi-line blocks are both handled.
            j = i
            brace_depth = 0
            saw_brace = False
            in_raw_str = False
            raw_hashes = 0
            while j < total:
                line = (
                    re.sub(r"^\s*#\[cfg\([^)]*\)\]\s*", "", lines[j])
                    if j == i
                    else lines[j]
                )
                k = 0
                n = len(line)
                in_str = False
                while k < n:
                    ch = line[k]
                    if in_raw_str:
                        if ch == '"':
                            end_hashes = 0
                            while k + 1 + end_hashes < n and line[k + 1 + end_hashes] == "#":
                                end_hashes += 1
                            if end_hashes >= raw_hashes:
                                in_raw_str = False
                                k += 1 + raw_hashes
                                continue
                        k += 1
                        continue
                    if in_str:
                        if ch == "\\":
                            k += 2
                            continue
                        if ch == '"':
                            in_str = False
                        k += 1
                        continue
                    if ch == "/" and k + 1 < n and line[k + 1] == "/":
                        break
                    if ch == "'":
                        after_char = _skip_rust_char_literal(line, k)
                        if after_char is not None:
                            k = after_char
                            continue
                    if ch == "r" and k + 1 < n and line[k + 1] in ('"', "#"):
                        m = re.match(r'r(#*)"', line[k:])
                        if m:
                            in_raw_str = True
                            raw_hashes = len(m.group(1))
                            k += len(m.group(0))
                            continue
                    if ch == '"':
                        in_str = True
                        k += 1
                        continue
                    if ch == "{":
                        saw_brace = True
                        brace_depth += 1
                    elif ch == "}":
                        brace_depth -= 1
                    k += 1
                j += 1
                if saw_brace and brace_depth <= 0:
                    break
                if not saw_brace and line.strip().endswith(";"):
                    break
            inline_lines += j - i
            i = j
            continue
        i += 1
    return inline_lines


def scan_repo() -> dict:
    inline_tests: dict[str, int] = {}
    gql_tests: list[str] = []
    subprocess_discover_in_unit: list[str] = []

    # 1. Production Rust files for inline #[cfg(test)]
    for top in ("src", "crates"):
        base = REPO_ROOT / top
        if not base.is_dir():
            continue
        for root, dirs, files in os.walk(base):
            rel_root = Path(root).relative_to(REPO_ROOT)
            parts = rel_root.parts
            # Skip non-production dirs
            if "target" in parts or "tests" in parts or "benches" in parts:
                continue
            if len(parts) >= 2 and parts[0] == "crates" and parts[1] == "rgctl-test-suite":
                continue
            for fn in sorted(files):
                if not fn.endswith(".rs"):
                    continue
                p = Path(root) / fn
                rel = p.relative_to(REPO_ROOT).as_posix()
                cnt = count_inline_cfg_test_lines(p)
                if cnt > 0:
                    inline_tests[rel] = cnt

    # 2. Test files for deprecated `rgctl gql` and in-process subprocess `discover`
    test_roots = [REPO_ROOT / "tests", REPO_ROOT / "crates" / "rgctl-test-suite" / "tests"]
    for tr in test_roots:
        if not tr.is_dir():
            continue
        for root, dirs, files in os.walk(tr):
            if "fixtures" in Path(root).parts:
                continue
            for fn in sorted(files):
                if not fn.endswith(".rs"):
                    continue
                p = Path(root) / fn
                rel = p.relative_to(REPO_ROOT).as_posix()
                text = p.read_text(encoding="utf-8", errors="replace")
                if GQL_SUBCMD_RE.search(text):
                    gql_tests.append(rel)
                if rel.startswith("crates/rgctl-test-suite/") and SUBPROCESS_DISCOVER_RE.search(text):
                    subprocess_discover_in_unit.append(rel)

    return {
        "inline_cfg_test_max_lines": dict(sorted(inline_tests.items())),
        "approved_root_tests": APPROVED_ROOT_TESTS,
        "approved_suite_tests": APPROVED_SUITE_TESTS,
        "gql_test_allowlist": sorted(gql_tests),
        "in_process_subprocess_discover_allowlist": sorted(subprocess_discover_in_unit),
    }


def check_cargo_manifest_tests(manifest_rel: str, approved: list[str]) -> list[str]:
    errors: list[str] = []
    cargo_toml = (REPO_ROOT / manifest_rel).read_text(encoding="utf-8")
    if "autotests = false" not in cargo_toml:
        errors.append(f"{manifest_rel} must set `autotests = false` under [package].")
    names = re.findall(r'\[\[test\]\]\s*\n\s*name\s*=\s*"([^"]+)"', cargo_toml)
    extra = sorted(set(names) - set(approved))
    if extra:
        errors.append(
            f"{manifest_rel} declares unapproved [[test]] binaries: {extra}. "
            f"Approved grouped harnesses: {approved}. Add new suites as submodules instead."
        )
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description="Check rgctl test layout hygiene.")
    parser.add_argument(
        "--write-allowlist",
        action="store_true",
        help="Regenerate scripts/test-hygiene-allowlist.json from current repository state.",
    )
    args = parser.parse_args()

    current = scan_repo()
    if args.write_allowlist:
        ALLOWLIST_PATH.write_text(json.dumps(current, indent=2) + "\n", encoding="utf-8")
        print(
            f"Wrote {ALLOWLIST_PATH.relative_to(REPO_ROOT)} "
            f"(inline_legacy={len(current['inline_cfg_test_max_lines'])}, "
            f"gql_legacy={len(current['gql_test_allowlist'])}, "
            f"subprocess_legacy={len(current['in_process_subprocess_discover_allowlist'])})."
        )
        return 0

    if not ALLOWLIST_PATH.is_file():
        print(f"ERROR: missing {ALLOWLIST_PATH}", file=sys.stderr)
        return 1

    allow = json.loads(ALLOWLIST_PATH.read_text(encoding="utf-8"))
    errors: list[str] = []

    # Rule 1: 0-LOC inline #[cfg(test)] policy (shrinking allowlist)
    allowed_inline: dict[str, int] = allow.get("inline_cfg_test_max_lines", {})
    for rel, cnt in current["inline_cfg_test_max_lines"].items():
        cap = allowed_inline.get(rel, 0)
        if cnt > cap:
            if cap == 0:
                errors.append(
                    f"[inline-test] {rel}: has {cnt} inline #[cfg(test)] lines (policy is 0 LOC). "
                    f"Move unit tests to `src/tests/<stem>_tests.rs` via `#[cfg(test)] #[path = \"tests/<stem>_tests.rs\"] mod tests;`."
                )
            else:
                errors.append(
                    f"[inline-test] {rel}: inline #[cfg(test)] grew from {cap} -> {cnt} lines. "
                    f"Extract tests to `src/tests/<stem>_tests.rs` instead of growing inline blocks."
                )

    # Rule 2: Root Cargo.toml & crates/rgctl-test-suite/Cargo.toml [[test]] cap + autotests = false
    errors.extend(
        check_cargo_manifest_tests(
            "Cargo.toml", allow.get("approved_root_tests", APPROVED_ROOT_TESTS)
        )
    )
    errors.extend(
        check_cargo_manifest_tests(
            "crates/rgctl-test-suite/Cargo.toml",
            allow.get("approved_suite_tests", APPROVED_SUITE_TESTS),
        )
    )

    # Rule 3: No new deprecated `rgctl gql` usage in tests (PRACTICES.md P15)
    allowed_gql = set(allow.get("gql_test_allowlist", []))
    for rel in current["gql_test_allowlist"]:
        if rel not in allowed_gql:
            errors.append(
                f"[no-gql/P15] {rel}: invokes deprecated `rgctl gql`. "
                f"Use canonical `-f json` verbs or typed snapshot APIs instead."
            )

    # Rule 4: No new subprocess `discover` inside crates/rgctl-test-suite/
    allowed_sub = set(allow.get("in_process_subprocess_discover_allowlist", []))
    for rel in current["in_process_subprocess_discover_allowlist"]:
        if rel not in allowed_sub:
            errors.append(
                f"[in-process] {rel}: spawns `rgctl discover` subprocess inside `rgctl-test-suite`. "
                f"Use in-process `Extractor`/`GraphBuilder` or move CLI binary tests to `tests/cli_contracts/`."
            )

    if errors:
        print("Test hygiene check FAILED:", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print(
        "Test hygiene check PASSED "
        f"(root_tests={len(allow.get('approved_root_tests', APPROVED_ROOT_TESTS))}, "
        f"legacy_inline_files={len(current['inline_cfg_test_max_lines'])}, "
        f"legacy_gql_files={len(current['gql_test_allowlist'])})."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
