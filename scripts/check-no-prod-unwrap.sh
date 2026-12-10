#!/usr/bin/env bash
# Ratchet check: fail if any production Rust source under rust/src/ uses `.unwrap()` or `.expect(`.
# Excludes rust/src/tests.rs and inline `#[cfg(test)]` items/blocks, while handling `#[cfg(test)] mod tests;`
# without skipping the rest of the file.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC_DIR="${REPO_ROOT}/rust/src"

python3 - "$SRC_DIR" <<'PY'
import glob
import os
import re
import sys

src_dir = sys.argv[1]
files = sorted(glob.glob(os.path.join(src_dir, "**", "*.rs"), recursive=True))
violations = []

PATTERN = re.compile(r"\.(?:unwrap|expect)\s*\(")

def strip_comments_and_strings(text: str) -> list[str]:
    """Return per-line code with comments and string/char literals blanked out (preserving line numbers)."""
    out = []
    i = 0
    n = len(text)
    in_block_comment = 0
    while i < n:
        ch = text[i]
        nxt = text[i + 1] if i + 1 < n else ""
        if in_block_comment > 0:
            if ch == "/" and nxt == "*":
                in_block_comment += 1
                out.append("  ")
                i += 2
            elif ch == "*" and nxt == "/":
                in_block_comment -= 1
                out.append("  ")
                i += 2
            elif ch == "\n":
                out.append("\n")
                i += 1
            else:
                out.append(" ")
                i += 1
            continue
        if ch == "/" and nxt == "/":
            while i < n and text[i] != "\n":
                out.append(" ")
                i += 1
            continue
        if ch == "/" and nxt == "*":
            in_block_comment = 1
            out.append("  ")
            i += 2
            continue
        # Raw string literal: r#"..."# or r"..."
        if ch == "r" and (nxt == '"' or nxt == "#"):
            j = i + 1
            hashes = 0
            while j < n and text[j] == "#":
                hashes += 1
                j += 1
            if j < n and text[j] == '"':
                out.append(" " * (j - i + 1))
                i = j + 1
                end_seq = '"' + ("#" * hashes)
                while i < n:
                    if text.startswith(end_seq, i):
                        out.append(" " * len(end_seq))
                        i += len(end_seq)
                        break
                    out.append("\n" if text[i] == "\n" else " ")
                    i += 1
                continue
        # Regular string literal
        if ch == '"':
            out.append(" ")
            i += 1
            while i < n:
                if text[i] == "\\" and i + 1 < n:
                    out.append("\n" if text[i + 1] == "\n" else "  ")
                    i += 2
                    continue
                if text[i] == '"':
                    out.append(" ")
                    i += 1
                    break
                out.append("\n" if text[i] == "\n" else " ")
                i += 1
            continue
        out.append(ch)
        i += 1
    return "".join(out).splitlines()

for path in files:
    rel = os.path.relpath(path, src_dir)
    if rel == "tests.rs" or rel.endswith("/tests.rs"):
        continue
    with open(path, "r", encoding="utf-8") as f:
        raw_lines = f.read().splitlines()
    code_lines = strip_comments_and_strings("\n".join(raw_lines))

    # Track `#[cfg(test)]` attributes attached to the next item/block only.
    pending_cfg_test = False
    skip_brace_depth = None
    brace_depth = 0

    for lineno, (raw, code) in enumerate(zip(raw_lines, code_lines), 1):
        stripped = code.strip()
        if skip_brace_depth is None and re.search(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]", stripped):
            pending_cfg_test = True

        opens = code.count("{")
        closes = code.count("}")

        if pending_cfg_test and skip_brace_depth is None:
            # Check if this line ends an external item declaration like `mod tests;` or `use ...;`
            if ";" in stripped and "{" not in stripped:
                pending_cfg_test = False
                brace_depth += opens - closes
                continue
            if "{" in stripped:
                skip_brace_depth = brace_depth
                pending_cfg_test = False
                brace_depth += opens - closes
                if brace_depth <= skip_brace_depth:
                    skip_brace_depth = None
                continue
            # Otherwise attribute is above a function/mod signature whose `{` or `;` is on a following line
            brace_depth += opens - closes
            continue

        if skip_brace_depth is not None:
            brace_depth += opens - closes
            if brace_depth <= skip_brace_depth:
                skip_brace_depth = None
            continue

        brace_depth += opens - closes
        if PATTERN.search(code):
            violations.append(f"rust/src/{rel}:{lineno}: {raw.strip()}")

if violations:
    print("FAIL: production .unwrap()/.expect() detected:", file=sys.stderr)
    for v in violations:
        print(f"  {v}", file=sys.stderr)
    sys.exit(1)

print(f"OK: 0 production .unwrap()/.expect() across {len(files) - 1} source files.")
PY
