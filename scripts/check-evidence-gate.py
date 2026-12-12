#!/usr/bin/env python3
"""Self-contained structural, lint, floor, web-boundary, and WASM dep-closure gate driven by evidence.toml."""

import argparse
import fnmatch
import json
import os
import re
import subprocess
import sys
import tomllib
from pathlib import Path


def parse_args(argv):
    p = argparse.ArgumentParser(description="Enforce evidence.toml invariants without unpublished binaries.")
    p.add_argument("--config", default="evidence.toml", help="Path to evidence.toml")
    p.add_argument("--base", default="HEAD^1", help="Git base ref (accepted for interface parity)")
    p.add_argument("--format", choices=["text", "jsonl"], default="jsonl")
    p.add_argument("--skip-dep-closures", action="store_true", help="Skip cargo tree wasm32 closure checks")
    return p.parse_args(argv)


def expand_braces(pattern: str) -> list[str]:
    m = re.search(r"\{([^{}]+)\}", pattern)
    if not m:
        return [pattern]
    out = []
    for part in m.group(1).split(","):
        out.extend(expand_braces(pattern[: m.start()] + part + pattern[m.end() :]))
    return out


def glob_match(rel: str, patterns: list[str]) -> bool:
    for pat in patterns:
        for exp in expand_braces(pat):
            if "**/" in exp:
                # Match zero or more directories
                regex = "^" + re.escape(exp).replace(r"\*\*/", "(?:.*/)?").replace(r"\*", "[^/]*") + "$"
                if re.match(regex, rel):
                    return True
            elif exp.endswith("/**"):
                prefix = exp[:-3]
                if rel == prefix or rel.startswith(prefix + "/"):
                    return True
            elif fnmatch.fnmatch(rel, exp):
                return True
    return False


def is_test_rs(rel: str) -> bool:
    name = os.path.basename(rel)
    parts = rel.split("/")
    if name == "tests.rs" or name.endswith("_tests.rs") or name.endswith("_test.rs"):
        return True
    if "tests" in parts or "benches" in parts or "examples" in parts:
        return True
    if rel.startswith("maplibre/src/headless/map/suites/tests/"):
        return True
    return False


def strip_cfg_test_tail(text: str) -> str:
    """Return Rust source excluding #[cfg(test)] mod tests { ... } blocks and line comments."""
    lines = text.splitlines()
    out = []
    i = 0
    n = len(lines)
    while i < n:
        stripped = lines[i].strip()
        if stripped.startswith("#[cfg(test)]") or stripped.startswith("#[cfg(all(test,"):
            # Skip attribute + following item block
            j = i + 1
            while j < n and (lines[j].strip().startswith("#[") or lines[j].strip() == ""):
                j += 1
            if j < n and lines[j].rstrip().endswith(";"):
                i = j + 1
                continue
            depth = 0
            seen_brace = False
            while j < n:
                for ch in lines[j]:
                    if ch == "{":
                        depth += 1
                        seen_brace = True
                    elif ch == "}":
                        depth -= 1
                j += 1
                if seen_brace and depth <= 0:
                    break
            i = j
            continue
        out.append(lines[i])
        i += 1
    return "\n".join(out)


def strip_rs_comments_and_strings(src: str) -> str:
    out = []
    i = 0
    n = len(src)
    while i < n:
        c = src[i]
        if c == "/" and i + 1 < n and src[i + 1] == "/":
            while i < n and src[i] != "\n":
                i += 1
        elif c == "/" and i + 1 < n and src[i + 1] == "*":
            depth = 1
            i += 2
            while i < n and depth > 0:
                if src[i : i + 2] == "/*":
                    depth += 1
                    i += 2
                elif src[i : i + 2] == "*/":
                    depth -= 1
                    i += 2
                else:
                    if src[i] == "\n":
                        out.append("\n")
                    i += 1
        elif c == '"':
            out.append('""')
            i += 1
            while i < n:
                if src[i] == "\\" and i + 1 < n:
                    i += 2
                elif src[i] == '"':
                    i += 1
                    break
                else:
                    if src[i] == "\n":
                        out.append("\n")
                    i += 1
        else:
            out.append(c)
            i += 1
    return "".join(out)


def tracked_files(root: Path) -> list[str]:
    out = subprocess.check_output(["git", "-C", str(root), "ls-files"], text=True)
    return [line for line in out.splitlines() if line and (root / line).is_file()]


def check_structure(root: Path, cfg: dict, files: list[str], exclude: list[str]) -> list[str]:
    st = cfg.get("structure", {})
    if not st.get("enabled", False):
        return []
    max_rs = int(st.get("max_rs_lines", 500))
    max_lib = int(st.get("max_lib_rs_lines", 100))
    require_doc = bool(st.get("require_lib_rs_doc", False))
    forbid_mod = bool(st.get("forbid_mod_rs", False))
    forbid_names = set(st.get("forbid_generic_filenames", []))
    allowlist = st.get("file_size_allowlist", {})
    violations = []

    for rel in files:
        if glob_match(rel, exclude):
            continue
        name = os.path.basename(rel)
        if st.get("forbid_stray_artifacts") and (
            re.match(r"^frame_.*\.png$", name) or name.endswith((".bak", ".orig"))
        ):
            violations.append(f"stray artifact tracked: {rel}")
        if not rel.endswith(".rs"):
            continue
        if forbid_mod and name == "mod.rs":
            violations.append(f"forbidden mod.rs: {rel}")
        if name in forbid_names and not is_test_rs(rel):
            violations.append(f"forbidden generic filename: {rel}")
        text = (root / rel).read_text(encoding="utf-8", errors="replace")
        line_count = len(text.splitlines())
        limit = allowlist.get(rel, max_lib if name == "lib.rs" else max_rs)
        if line_count > limit:
            violations.append(f"{rel}: {line_count} lines exceeds limit {limit}")
        if require_doc and name == "lib.rs":
            if not any(l.lstrip().startswith("//!") for l in text.splitlines()[:25]):
                violations.append(f"{rel}: missing crate-level //! doc comment")
    return violations


def check_lints(root: Path, cfg: dict, files: list[str], exclude: list[str]) -> list[str]:
    lints = cfg.get("lints", {})
    violations = []
    if lints.get("require_workspace_lints_inheritance"):
        ws = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
        for member in ws.get("workspace", {}).get("members", []):
            manifest = root / member / "Cargo.toml"
            if manifest.is_file():
                mdata = tomllib.loads(manifest.read_text(encoding="utf-8"))
                if not mdata.get("lints", {}).get("workspace", False):
                    violations.append(f"{member}/Cargo.toml missing [lints] workspace = true")
    if lints.get("forbid_bare_allow"):
        allow_tests = bool(lints.get("allow_in_tests", True))
        for rel in files:
            if not rel.endswith(".rs") or glob_match(rel, exclude):
                continue
            if allow_tests and is_test_rs(rel):
                continue
            text = (root / rel).read_text(encoding="utf-8", errors="replace")
            if allow_tests:
                text = strip_cfg_test_tail(text)
            cleaned = strip_rs_comments_and_strings(text)
            for idx, line in enumerate(cleaned.splitlines(), 1):
                if re.search(r"#!?\s*\[\s*allow\s*\(", line):
                    violations.append(f"{rel}:{idx}: bare #[allow(...)] forbidden outside tests")
    return violations


def check_json_ceilings(root: Path, cfg: dict) -> list[str]:
    violations = []
    for item in cfg.get("floors", {}).get("json_ceilings", []):
        path = root / item["path"]
        data = json.loads(path.read_text(encoding="utf-8"))
        ptr = item["json_pointer"].lstrip("/").split("/")
        cur = data
        for seg in ptr:
            cur = cur[seg]
        count = len(cur)
        if count > int(item["max"]):
            violations.append(f"{item['name']}: {count} exceeds ceiling {item['max']} ({item['path']})")
    return violations


def check_panic_floors(root: Path, cfg: dict, files: list[str], exclude: list[str]) -> list[str]:
    floors = cfg.get("floors", {})
    crate_ceilings = floors.get("per_crate_ceilings", {})
    file_ceilings = floors.get("per_file_ceilings", {})
    if not crate_ceilings and not file_ceilings:
        return []

    ws = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    member_map: list[tuple[str, str]] = []
    for member in ws.get("workspace", {}).get("members", []):
        m = tomllib.loads((root / member / "Cargo.toml").read_text(encoding="utf-8"))
        pkg = m.get("package", {}).get("name")
        if pkg:
            member_map.append((member.rstrip("/") + "/", pkg))
    member_map.sort(key=lambda kv: -len(kv[0]))

    patterns = {
        "unwrap": re.compile(r"\.unwrap\s*\("),
        "expect": re.compile(r"\.expect\s*\("),
        "panic": re.compile(r"\bpanic!\s*\("),
        "todo": re.compile(r"\btodo!\s*\("),
        "unimplemented": re.compile(r"\bunimplemented!\s*\("),
    }

    crate_totals: dict[str, dict[str, int]] = {}
    violations = []

    for rel in files:
        if not rel.endswith(".rs") or glob_match(rel, exclude) or is_test_rs(rel):
            continue
        crate = None
        for prefix, pkg in member_map:
            if rel.startswith(prefix):
                crate = pkg
                break
        if crate is None:
            continue
        text = (root / rel).read_text(encoding="utf-8", errors="replace")
        cleaned = strip_rs_comments_and_strings(strip_cfg_test_tail(text))
        counts = {k: len(rx.findall(cleaned)) for k, rx in patterns.items()}
        tot = crate_totals.setdefault(crate, {k: 0 for k in patterns})
        for k, v in counts.items():
            tot[k] += v
        if rel in file_ceilings:
            for k, lim in file_ceilings[rel].items():
                if counts.get(k, 0) > int(lim):
                    violations.append(f"{rel}: {k} count {counts[k]} exceeds ceiling {lim}")

    for crate, limits in crate_ceilings.items():
        tot = crate_totals.get(crate, {})
        for k, lim in limits.items():
            if tot.get(k, 0) > int(lim):
                violations.append(f"crate {crate}: {k} count {tot.get(k, 0)} exceeds ceiling {lim}")
    return violations


def check_web_boundaries(root: Path, cfg: dict, files: list[str]) -> list[str]:
    violations = []
    import_rx = re.compile(r"""(?:import|export)\s+[^'"]*?from\s+['"]([^'"]+)['"]|import\s*\(\s*['"]([^'"]+)['"]\s*\)""")
    for rule in cfg.get("web_boundaries", []):
        from_pats = [rule["from_glob"]]
        forbid_globs = rule.get("forbid_import_globs", [])
        for rel in files:
            if not glob_match(rel, from_pats):
                continue
            text = (root / rel).read_text(encoding="utf-8", errors="replace")
            base_dir = Path(rel).parent
            for m in import_rx.finditer(text):
                spec = m.group(1) or m.group(2)
                if not spec.startswith("."):
                    continue
                resolved = os.path.normpath(str(base_dir / spec)).replace("\\", "/")
                if glob_match(resolved, forbid_globs):
                    violations.append(f"{rule['id']}: {rel} imports forbidden {resolved}")
    return violations


def check_banned_patterns(root: Path, cfg: dict, files: list[str]) -> list[str]:
    violations = []
    lang_exts = {"ts": (".ts", ".tsx"), "js": (".js", ".mjs", ".cjs")}
    for rule in cfg.get("banned_patterns", []):
        exts = tuple(e for lang in rule.get("languages", []) for e in lang_exts.get(lang, ()))
        rx = re.compile(rule["pattern"])
        inc = rule.get("include_globs", [])
        exc = rule.get("exclude_globs", [])
        allow_tests = bool(rule.get("allow_in_tests", False))
        for rel in files:
            if exts and not rel.endswith(exts):
                continue
            if inc and not glob_match(rel, inc):
                continue
            if exc and glob_match(rel, exc):
                continue
            if allow_tests and ("/test/" in rel or rel.endswith((".test.mjs", ".test.js", ".test.ts"))):
                continue
            text = (root / rel).read_text(encoding="utf-8", errors="replace")
            for idx, line in enumerate(text.splitlines(), 1):
                code = re.sub(r"//.*$", "", line)
                if rx.search(code):
                    violations.append(f"{rule['id']}: {rel}:{idx}: matched forbidden pattern")
    return violations


def check_steering(root: Path, cfg: dict) -> list[str]:
    st = cfg.get("steering", {})
    if not st.get("enabled", False):
        return []
    max_lines = int(st.get("root_max_lines", 60))
    violations = []
    for fname in st.get("root_files", []):
        p = root / fname
        if not p.is_file():
            violations.append(f"missing steering file: {fname}")
            continue
        lines = len(p.read_text(encoding="utf-8").splitlines())
        if lines > max_lines:
            violations.append(f"{fname}: {lines} lines exceeds limit {max_lines}")
    return violations


def check_dep_closures(root: Path, cfg: dict) -> list[str]:
    violations = []
    for rule in cfg.get("architecture", {}).get("dep_closures", []):
        cmd = [
            "cargo", "tree",
            "-p", rule["package"],
            "--target", rule["target"],
            "-e", "normal",
            "--prefix", "none",
        ]
        feats = rule.get("features", [])
        if feats:
            cmd.extend(["--features", ",".join(feats)])
        res = subprocess.run(cmd, cwd=str(root), capture_output=True, text=True)
        if res.returncode != 0:
            violations.append(f"{rule['id']}: cargo tree failed: {res.stderr.strip()[:200]}")
            continue
        present = {line.split()[0] for line in res.stdout.splitlines() if line.strip()}
        for crate, reason in rule.get("forbid_crates", {}).items():
            if crate in present:
                violations.append(f"{rule['id']}: forbidden crate `{crate}` in graph ({reason})")
    return violations


def emit(fmt: str, payload: dict):
    if fmt == "jsonl":
        print(json.dumps(payload, separators=(",", ":")))
    else:
        print(f"[{payload['code']}] {payload.get('check', '')} {payload.get('detail', '')}")
        for v in payload.get("violations", []):
            print(f"  - {v}")


def main(argv=None) -> int:
    args = parse_args(argv or sys.argv[1:])
    root = Path.cwd()
    cfg = tomllib.loads((root / args.config).read_text(encoding="utf-8"))
    exclude = cfg.get("workspace", {}).get("exclude_paths", [])
    files = tracked_files(root)

    checks = [
        ("structure", lambda: check_structure(root, cfg, files, exclude)),
        ("lints", lambda: check_lints(root, cfg, files, exclude)),
        ("floors.json_ceilings", lambda: check_json_ceilings(root, cfg)),
        ("floors.panic_ceilings", lambda: check_panic_floors(root, cfg, files, exclude)),
        ("web_boundaries", lambda: check_web_boundaries(root, cfg, files)),
        ("banned_patterns", lambda: check_banned_patterns(root, cfg, files)),
        ("steering", lambda: check_steering(root, cfg)),
    ]
    if not args.skip_dep_closures:
        checks.append(("architecture.dep_closures", lambda: check_dep_closures(root, cfg)))

    passed = 0
    failed = 0
    for name, fn in checks:
        violations = fn()
        if violations:
            failed += 1
            emit(args.format, {"code": "GATE_CHECK_FAILED", "check": name, "violations": violations})
        else:
            passed += 1
            emit(args.format, {"code": "GATE_CHECK_PASSED", "check": name})

    if failed:
        emit(args.format, {"code": "GATE_FAILED", "passed": passed, "failed": failed})
        return 1
    emit(args.format, {"code": "GATE_OK", "passed": passed})
    return 0


if __name__ == "__main__":
    sys.exit(main())
