#!/usr/bin/env python3
"""morf-doctor: rustc-style diagnostics and Svelte-style auto-migrator for MORF v8.

Zero external dependencies (Python 3 stdlib only). Scans Rust plugin repositories
(KURV, KONTRA, BUFFR, MORF) using a token-aware Rust lexer so comments and string
literals are never modified or falsely flagged.

Usage:
    morf_doctor.py [--check] [--explain] [--fix] [--dry-run] [--include-vendored] [paths...]
"""

from __future__ import annotations

import argparse
import difflib
import os
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Dict, Iterable, List, Optional, Sequence, Tuple

SKIP_DIRS = frozenset({".git", "target", "node_modules", ".graft"})
VENDORED_DIRS = frozenset({"vendor", ".build-inputs"})

# MORF001: Folded crate paths -> consolidated v8 module paths.
FOLDED_CRATES: Dict[str, str] = {
    "morf_material": "morf_scene::material",
    "morf_motion": "morf_layout::motion",
}

# MORF002: Magic pixel spacing literals -> SpacingToken variants.
SPACING_TOKENS: Dict[int, str] = {
    4: "SpacingToken::Xs",
    8: "SpacingToken::S",
    12: "SpacingToken::M",
    16: "SpacingToken::L",
    24: "SpacingToken::Xl",
}

ESCAPE_HATCH_MARKERS = (
    "morf-doctor: escape-hatch",
    "morf-doctor:escape-hatch",
    "allow(morf::raw_layout)",
    "morf_escape_hatch",
)


# ---------------------------------------------------------------------------
# Token-aware Rust lexer
# ---------------------------------------------------------------------------

@dataclass(frozen=True)
class Token:
    kind: str  # IDENT, NUMBER, STRING, CHAR, LIFETIME, PUNCT, COMMENT, WS
    text: str
    start: int
    end: int
    line: int
    col: int


def _is_ident_start(ch: str) -> bool:
    return ch.isalpha() or ch == "_"


def _is_ident_cont(ch: str) -> bool:
    return ch.isalnum() or ch == "_"


def tokenize_rust(source: str) -> List[Token]:
    """Lex Rust source into tokens with exact offsets, line, and 1-based column.

    Handles line/doc comments, nested block comments, raw strings (r#"..."#),
    byte strings, normal strings with escapes, char literals vs lifetimes,
    numeric literals (including floats like `4.`, `8.0`, `12.0f64`), and
    multi-character punctuation (`::`, `->`, `=>`, `..`).
    """
    tokens: List[Token] = []
    n = len(source)
    i = 0
    line = 1
    col = 1

    def advance(count: int) -> None:
        nonlocal i, line, col
        for _ in range(count):
            ch = source[i]
            i += 1
            if ch == "\n":
                line += 1
                col = 1
            else:
                col += 1

    while i < n:
        start = i
        start_line = line
        start_col = col
        ch = source[i]

        # Whitespace
        if ch.isspace():
            while i < n and source[i].isspace():
                advance(1)
            tokens.append(Token("WS", source[start:i], start, i, start_line, start_col))
            continue

        # Line comment: // ...
        if ch == "/" and i + 1 < n and source[i + 1] == "/":
            while i < n and source[i] != "\n":
                advance(1)
            tokens.append(Token("COMMENT", source[start:i], start, i, start_line, start_col))
            continue

        # Nested block comment: /* ... */
        if ch == "/" and i + 1 < n and source[i + 1] == "*":
            advance(2)
            depth = 1
            while i < n and depth > 0:
                if source[i] == "/" and i + 1 < n and source[i + 1] == "*":
                    depth += 1
                    advance(2)
                elif source[i] == "*" and i + 1 < n and source[i + 1] == "/":
                    depth -= 1
                    advance(2)
                else:
                    advance(1)
            tokens.append(Token("COMMENT", source[start:i], start, i, start_line, start_col))
            continue

        # Raw strings: r"...", r#"..."#, br#"..."#, cr#"..."#
        raw_prefix = 0
        if ch == "r":
            raw_prefix = 1
        elif ch in ("b", "c") and i + 1 < n and source[i + 1] == "r":
            raw_prefix = 2
        if raw_prefix:
            j = i + raw_prefix
            hashes = 0
            while j < n and source[j] == "#":
                hashes += 1
                j += 1
            if j < n and source[j] == '"':
                advance(j - i + 1)
                closing = '"' + ("#" * hashes)
                while i < n:
                    if source.startswith(closing, i):
                        advance(len(closing))
                        break
                    advance(1)
                tokens.append(Token("STRING", source[start:i], start, i, start_line, start_col))
                continue

        # Byte/C string literals: b"...", c"..."
        if ch in ("b", "c") and i + 1 < n and source[i + 1] == '"':
            advance(2)
            while i < n:
                if source[i] == "\\" and i + 1 < n:
                    advance(2)
                elif source[i] == '"':
                    advance(1)
                    break
                else:
                    advance(1)
            tokens.append(Token("STRING", source[start:i], start, i, start_line, start_col))
            continue

        # Byte char literal: b'x' or b'\n'
        if ch == "b" and i + 1 < n and source[i + 1] == "'":
            advance(2)
            while i < n:
                if source[i] == "\\" and i + 1 < n:
                    advance(2)
                elif source[i] == "'":
                    advance(1)
                    break
                else:
                    advance(1)
            tokens.append(Token("CHAR", source[start:i], start, i, start_line, start_col))
            continue

        # Normal string literal: "..."
        if ch == '"':
            advance(1)
            while i < n:
                if source[i] == "\\" and i + 1 < n:
                    advance(2)
                elif source[i] == '"':
                    advance(1)
                    break
                else:
                    advance(1)
            tokens.append(Token("STRING", source[start:i], start, i, start_line, start_col))
            continue

        # Char literal vs lifetime: 'a', '\'', '\u{...}', 'static, 'a
        if ch == "'":
            if i + 1 < n and source[i + 1] == "\\":
                advance(2)
                while i < n and source[i] != "'" and source[i] != "\n":
                    advance(1)
                if i < n and source[i] == "'":
                    advance(1)
                tokens.append(Token("CHAR", source[start:i], start, i, start_line, start_col))
                continue
            if i + 2 < n and source[i + 2] == "'" and source[i + 1] != "\n":
                advance(3)
                tokens.append(Token("CHAR", source[start:i], start, i, start_line, start_col))
                continue
            if i + 1 < n and _is_ident_start(source[i + 1]):
                advance(2)
                while i < n and _is_ident_cont(source[i]):
                    advance(1)
                tokens.append(Token("LIFETIME", source[start:i], start, i, start_line, start_col))
                continue
            advance(1)
            tokens.append(Token("PUNCT", "'", start, i, start_line, start_col))
            continue

        # Identifier or raw identifier (r#ident)
        if ch == "r" and i + 2 < n and source[i + 1] == "#" and _is_ident_start(source[i + 2]):
            advance(3)
            while i < n and _is_ident_cont(source[i]):
                advance(1)
            tokens.append(Token("IDENT", source[start:i], start, i, start_line, start_col))
            continue

        if _is_ident_start(ch):
            advance(1)
            while i < n and _is_ident_cont(source[i]):
                advance(1)
            tokens.append(Token("IDENT", source[start:i], start, i, start_line, start_col))
            continue

        # Number literal (handles `4.`, `8.0`, `12.0_f64`, `0xff`, `1e3`)
        if ch.isdigit():
            advance(1)
            if ch == "0" and i < n and source[i] in ("x", "X", "b", "B", "o", "O"):
                advance(1)
                while i < n and (source[i].isalnum() or source[i] == "_"):
                    advance(1)
            else:
                while i < n and (source[i].isdigit() or source[i] == "_"):
                    advance(1)
                # Fractional part: `.` unless `..` or `.ident` (method call like `4.max(2)`)
                if (
                    i < n
                    and source[i] == "."
                    and not (i + 1 < n and source[i + 1] == ".")
                    and not (i + 1 < n and _is_ident_start(source[i + 1]))
                ):
                    advance(1)
                    while i < n and (source[i].isdigit() or source[i] == "_"):
                        advance(1)
                # Exponent part
                if i < n and source[i] in ("e", "E"):
                    j = i + 1
                    if j < n and source[j] in ("+", "-"):
                        j += 1
                    if j < n and source[j].isdigit():
                        advance(j - i)
                        while i < n and (source[i].isdigit() or source[i] == "_"):
                            advance(1)
                # Optional type suffix (e.g. f32, f64, _f64, i32)
                if i < n and _is_ident_start(source[i]):
                    while i < n and _is_ident_cont(source[i]):
                        advance(1)
            tokens.append(Token("NUMBER", source[start:i], start, i, start_line, start_col))
            continue

        # Multi-character punctuation
        if i + 1 < n and source[i : i + 2] in ("::", "->", "=>", "..", "==", "!=", "<=", ">=", "&&", "||"):
            punct = source[i : i + 2]
            advance(2)
            tokens.append(Token("PUNCT", punct, start, i, start_line, start_col))
            continue

        # Single-character punctuation
        advance(1)
        tokens.append(Token("PUNCT", ch, start, i, start_line, start_col))

    return tokens


def _code_tokens(tokens: Sequence[Token]) -> List[Token]:
    return [t for t in tokens if t.kind not in ("WS", "COMMENT")]


def _match_paren_group(code: Sequence[Token], open_idx: int) -> Optional[int]:
    """Return index of matching `)` for `code[open_idx]` == `(`, or None."""
    if open_idx >= len(code) or code[open_idx].text != "(":
        return None
    depth = 0
    for idx in range(open_idx, len(code)):
        t = code[idx].text
        if t in ("(", "[", "{"):
            depth += 1
        elif t in (")", "]", "}"):
            depth -= 1
            if depth == 0:
                return idx if t == ")" else None
    return None


def _split_top_level_args(code: Sequence[Token], open_idx: int, close_idx: int) -> List[List[Token]]:
    """Split tokens strictly inside `(` .. `)` by top-level commas."""
    args: List[List[Token]] = []
    current: List[Token] = []
    depth = 0
    for idx in range(open_idx + 1, close_idx):
        tok = code[idx]
        if tok.text in ("(", "[", "{"):
            depth += 1
            current.append(tok)
        elif tok.text in (")", "]", "}"):
            depth -= 1
            current.append(tok)
        elif tok.text == "," and depth == 0:
            args.append(current)
            current = []
        else:
            current.append(tok)
    if current:
        args.append(current)
    return args


def _parse_numeric_literal(toks: Sequence[Token]) -> Optional[float]:
    """Parse a single (optionally negated) Rust numeric literal into a float."""
    if not toks:
        return None
    sign = 1.0
    if len(toks) == 2 and toks[0].text == "-" and toks[1].kind == "NUMBER":
        sign = -1.0
        num_tok = toks[1]
    elif len(toks) == 1 and toks[0].kind == "NUMBER":
        num_tok = toks[0]
    else:
        return None

    raw = num_tok.text.replace("_", "")
    # Strip trailing Rust numeric type suffix (f32, f64, i32, u32, usize, etc.)
    for suffix in ("f64", "f32", "i64", "i32", "i16", "i8", "isize", "u64", "u32", "u16", "u8", "usize"):
        if raw.endswith(suffix):
            raw = raw[: -len(suffix)]
            break
    if not raw or raw.startswith(("0x", "0X", "0b", "0B", "0o", "0O")):
        return None
    try:
        return sign * float(raw)
    except ValueError:
        return None


# ---------------------------------------------------------------------------
# Diagnostics & auto-fix model
# ---------------------------------------------------------------------------

@dataclass(frozen=True)
class Edit:
    start: int
    end: int
    replacement: str


@dataclass(frozen=True)
class Diagnostic:
    code: str        # MORF001..MORF004
    severity: str    # "error" | "warning"
    path: Path
    line: int
    col: int
    span_start: int
    span_end: int
    message: str
    help_text: str
    note_text: Optional[str] = None
    edit: Optional[Edit] = None


def _is_escape_hatch_file(path: Path, source: str, tokens: Sequence[Token]) -> bool:
    """Return True if a file is explicitly marked as a raw-layout escape hatch."""
    parts = [p.lower() for p in path.parts]
    if any("escape_hatch" in p for p in parts):
        return True
    # Check comments and inner attributes in the file header / source.
    for tok in tokens:
        if tok.kind == "COMMENT":
            lower = tok.text.lower()
            if any(m in lower for m in ESCAPE_HATCH_MARKERS):
                return True
    if "allow(morf::raw_layout)" in source or "morf_escape_hatch" in source:
        return True
    return False


def _line_suppressed_codes(tokens: Sequence[Token]) -> Dict[int, set[str]]:
    """Map line numbers to rule codes suppressed via `// morf-doctor: allow(MORF00X)`."""
    suppressed: Dict[int, set[str]] = {}
    for tok in tokens:
        if tok.kind != "COMMENT":
            continue
        text = tok.text
        idx = text.find("morf-doctor:")
        if idx == -1:
            continue
        rest = text[idx + len("morf-doctor:") :].strip()
        if rest.startswith("allow(") and ")" in rest:
            inside = rest[len("allow(") : rest.index(")")]
            codes = {c.strip().upper() for c in inside.split(",") if c.strip()}
            # Applies to the same line and the immediately following line.
            suppressed.setdefault(tok.line, set()).update(codes)
            suppressed.setdefault(tok.line + 1, set()).update(codes)
    return suppressed


def _extract_len_px_literal(arg: Sequence[Token]) -> Optional[float]:
    """Match `Len::Px(120.)` or `morf_layout::Len::Px(120.0)` and return the float."""
    if len(arg) < 5:
        return None
    # Find `Len :: Px (`
    for idx in range(len(arg) - 3):
        if (
            arg[idx].text == "Len"
            and arg[idx + 1].text == "::"
            and arg[idx + 2].text == "Px"
            and arg[idx + 3].text == "("
        ):
            close = _match_paren_group(arg, idx + 3)
            if close == len(arg) - 1:
                inner = arg[idx + 4 : close]
                return _parse_numeric_literal(inner)
    return None


def _is_role_or_fill_expr(arg: Sequence[Token]) -> Optional[str]:
    """Return the matched `Role::...` or `Fill::...` expression text if `arg` is one.

    Strictly returns None for geometry (`Rect::union(r)`), collections
    (`HashSet::union(&other)`), identifiers, or any non-Role/Fill expression.
    """
    if len(arg) < 3:
        return None
    # Walk an optional leading path prefix: `morf_scene :: Role :: Surface` or `Role :: Surface`
    idx = 0
    if arg[idx].text == "::":
        idx += 1
    while idx + 2 < len(arg):
        if arg[idx].kind == "IDENT" and arg[idx + 1].text == "::":
            if arg[idx].text in ("Role", "Fill") and arg[idx + 2].kind == "IDENT":
                return f"{arg[idx].text}::{arg[idx + 2].text}"
            idx += 2
        else:
            break
    return None


# ---------------------------------------------------------------------------
# Rule checkers
# ---------------------------------------------------------------------------

def analyze_source(path: Path, source: str, enabled_rules: Optional[set[str]] = None) -> List[Diagnostic]:
    """Run all MORF v8 doctor rules against a single Rust source file."""
    tokens = tokenize_rust(source)
    code = _code_tokens(tokens)
    suppressed = _line_suppressed_codes(tokens)
    escape_hatch = _is_escape_hatch_file(path, source, tokens)
    diagnostics: List[Diagnostic] = []

    def want(rule_code: str, line: int) -> bool:
        if enabled_rules is not None and rule_code not in enabled_rules:
            return False
        if rule_code in suppressed.get(line, ()):
            return False
        return True

    n = len(code)
    for i, tok in enumerate(code):
        # -------------------------------------------------------------------
        # MORF001: Folded crate paths (`morf_material::`, `morf_motion::`)
        # -------------------------------------------------------------------
        if (
            tok.kind == "IDENT"
            and tok.text in FOLDED_CRATES
            and i + 1 < n
            and code[i + 1].text == "::"
            and not (i > 0 and code[i - 1].text in ("::", "."))
        ):
            if want("MORF001", tok.line):
                target = FOLDED_CRATES[tok.text]
                span_end = code[i + 1].end
                diagnostics.append(
                    Diagnostic(
                        code="MORF001",
                        severity="error",
                        path=path,
                        line=tok.line,
                        col=tok.col,
                        span_start=tok.start,
                        span_end=span_end,
                        message=f"folded crate path `{tok.text}::` was consolidated into `{target}::` in MORF v8",
                        help_text=f"replace `{tok.text}::` with `{target}::` (auto-fixable with `--fix`)",
                        note_text=(
                            "MORF v8 folds standalone `morf_material` and `morf_motion` crates into `morf_scene`. "
                            "Run `morf_doctor.py --fix` to rewrite paths automatically."
                        ),
                        edit=Edit(start=tok.start, end=tok.end, replacement=target),
                    )
                )
            continue

        # Method-call rules require `.ident(...)`
        if tok.text != "." or i + 2 >= n:
            continue
        method_tok = code[i + 1]
        if method_tok.kind != "IDENT":
            continue
        if code[i + 2].text != "(":
            continue
        close_idx = _match_paren_group(code, i + 2)
        if close_idx is None:
            continue

        method = method_tok.text
        args = _split_top_level_args(code, i + 2, close_idx)
        call_end = code[close_idx].end
        call_src = source[tok.start : call_end]

        # -------------------------------------------------------------------
        # MORF002: Raw magic pixel spacing `.gap(4|8|12|16|24)` / `.pad(...)`
        # -------------------------------------------------------------------
        if method in ("gap", "pad"):
            if len(args) == 1 and args[0]:
                arg0 = args[0]
                # Case A: single numeric literal `.gap(8.)` or `.pad(16.0)`
                val = _parse_numeric_literal(arg0)
                if val is not None and val == int(val) and int(val) in SPACING_TOKENS:
                    if want("MORF002", method_tok.line):
                        replacement_token = SPACING_TOKENS[int(val)]
                        arg_start = arg0[0].start
                        arg_end = arg0[-1].end
                        diagnostics.append(
                            Diagnostic(
                                code="MORF002",
                                severity="warning",
                                path=path,
                                line=tok.line,
                                col=tok.col,
                                span_start=tok.start,
                                span_end=call_end,
                                message=f"raw magic pixel spacing `{call_src}` should use a semantic `SpacingToken`",
                                help_text=f"replace `{call_src}` with `.{method}({replacement_token})` (auto-fixable with `--fix`)",
                                note_text=(
                                    "MORF v8 spacing scale maps 4/8/12/16/24 px to "
                                    "`SpacingToken::{Xs, S, M, L, Xl}` so layouts adapt cleanly to theme density."
                                ),
                                edit=Edit(start=arg_start, end=arg_end, replacement=replacement_token),
                            )
                        )
                # Case B: tuple padding `.pad((8., 16.))`
                elif method == "pad" and len(arg0) >= 5 and arg0[0].text == "(" and arg0[-1].text == ")":
                    tuple_items = _split_top_level_args(arg0, 0, len(arg0) - 1)
                    if len(tuple_items) == 2:
                        replacements: List[Optional[str]] = []
                        for item in tuple_items:
                            v = _parse_numeric_literal(item)
                            if v is not None and v == int(v) and int(v) in SPACING_TOKENS:
                                replacements.append(SPACING_TOKENS[int(v)])
                            else:
                                replacements.append(None)
                        if any(r is not None for r in replacements) and want("MORF002", method_tok.line):
                            new_a = replacements[0] or source[tuple_items[0][0].start : tuple_items[0][-1].end]
                            new_b = replacements[1] or source[tuple_items[1][0].start : tuple_items[1][-1].end]
                            new_tuple = f"({new_a}, {new_b})"
                            diagnostics.append(
                                Diagnostic(
                                    code="MORF002",
                                    severity="warning",
                                    path=path,
                                    line=tok.line,
                                    col=tok.col,
                                    span_start=tok.start,
                                    span_end=call_end,
                                    message=f"raw magic pixel spacing `{call_src}` should use semantic `SpacingToken` values",
                                    help_text=f"replace `{call_src}` with `.pad({new_tuple})` (auto-fixable with `--fix`)",
                                    note_text=(
                                        "MORF v8 spacing scale maps 4/8/12/16/24 px to "
                                        "`SpacingToken::{Xs, S, M, L, Xl}`."
                                    ),
                                    edit=Edit(start=arg0[0].start, end=arg0[-1].end, replacement=new_tuple),
                                )
                            )
            continue

        # -------------------------------------------------------------------
        # MORF003: Raw pixel geometry `.w(px)`, `.h(px)`, `.offset(x, y)`.
        # Zero (a collapsed node) and `.pin(Pin::to(..))` (anchored floats)
        # are layout vocabulary, not magic pixels.
        # -------------------------------------------------------------------
        if method in ("w", "h", "offset") and not escape_hatch:
            px_val = None
            if method in ("w", "h") and len(args) == 1:
                px_val = _parse_numeric_literal(args[0])
                if px_val is None:
                    px_val = _extract_len_px_literal(args[0])
            raw = (px_val is not None and px_val != 0.0) or (method == "offset" and len(args) == 2)
            if raw and want("MORF003", method_tok.line):
                diagnostics.append(
                    Diagnostic(
                        code="MORF003",
                        severity="error",
                        path=path,
                        line=tok.line,
                        col=tok.col,
                        span_start=tok.start,
                        span_end=call_end,
                        message=f"raw pixel geometry `{call_src}` is disallowed outside escape-hatch files",
                        help_text=(
                            "size from content, `Len::Pct`/`.full()`, or spacing tokens; "
                            "place with alignment or `.pin(Pin::to(..))`"
                        ),
                        note_text=(
                            "If raw pixels are truly required, move them to an `escape_hatch` module "
                            "or add `// morf-doctor: escape-hatch`."
                        ),
                    )
                )
            continue

        # -------------------------------------------------------------------
        # MORF004: `.union(Role::...|Fill::...)` (NEVER Rect::union / HashSet::union)
        # -------------------------------------------------------------------
        if method == "union" and len(args) == 1:
            paint_expr = _is_role_or_fill_expr(args[0])
            if paint_expr is not None and want("MORF004", method_tok.line):
                diagnostics.append(
                    Diagnostic(
                        code="MORF004",
                        severity="warning",
                        path=path,
                        line=tok.line,
                        col=tok.col,
                        span_start=tok.start,
                        span_end=call_end,
                        message=f"CSG silhouette `{call_src}` detected; verify whether material welding is preferred",
                        help_text=(
                            f"keep `{call_src}` only if you need a single merged CSG vector silhouette; "
                            "otherwise switch to `.weld(Weld::all())` on the container and `.unweld()` on opt-out children"
                        ),
                        note_text=(
                            "`.union(Role::...|Fill::...)` merges child shapes into one CSG silhouette path. "
                            "For smooth GPU/material fillets that preserve per-element styling and hit-testing, "
                            "prefer `.weld(Weld::all())` with `.unweld()` on excluded children."
                        ),
                    )
                )

    return diagnostics


# ---------------------------------------------------------------------------
# Auto-fix engine (non-overlapping span edits)
# ---------------------------------------------------------------------------

def apply_fixes(source: str, diagnostics: Sequence[Diagnostic]) -> Tuple[str, int]:
    """Apply all auto-fixable edits from `diagnostics` to `source`.

    Edits are applied back-to-front after verifying non-overlap so offsets stay
    exact and untouched formatting/comments survive verbatim.
    """
    edits = [d.edit for d in diagnostics if d.edit is not None]
    if not edits:
        return source, 0

    # Sort ascending to filter overlaps, then apply descending.
    edits_sorted = sorted(edits, key=lambda e: (e.start, e.end))
    non_overlapping: List[Edit] = []
    last_end = -1
    for e in edits_sorted:
        if e.start >= last_end:
            non_overlapping.append(e)
            last_end = e.end

    out = source
    for e in reversed(non_overlapping):
        out = out[: e.start] + e.replacement + out[e.end :]
    return out, len(non_overlapping)


# ---------------------------------------------------------------------------
# rustc-style diagnostic formatter
# ---------------------------------------------------------------------------

def format_diagnostic(diag: Diagnostic, source_lines: Sequence[str], explain: bool = False) -> str:
    """Format a single diagnostic in `rustc` style."""
    line_idx = max(0, diag.line - 1)
    src_line = source_lines[line_idx] if line_idx < len(source_lines) else ""
    line_num_str = str(diag.line)
    gutter = " " * len(line_num_str)

    # Highlight span on the starting line.
    col_zero = max(0, diag.col - 1)
    span_len = max(1, diag.span_end - diag.span_start)
    # Clamp underline to single line if the call spans multiple lines.
    if line_idx < len(source_lines):
        remaining = max(1, len(src_line) - col_zero)
        span_len = min(span_len, remaining)
    caret = (" " * col_zero) + ("^" * span_len)

    lines = [
        f"{diag.severity}[{diag.code}]: {diag.message}",
        f"{gutter}--> {diag.path}:{diag.line}:{diag.col}",
        f"{gutter} |",
        f"{line_num_str} | {src_line}",
        f"{gutter} | {caret}",
        f"{gutter} |",
        f"{gutter} = help: {diag.help_text}",
    ]
    if explain and diag.note_text:
        lines.append(f"{gutter} = note: {diag.note_text}")
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# File discovery & CLI entry point
# ---------------------------------------------------------------------------

def discover_rust_files(paths: Sequence[Path], include_vendored: bool = False) -> List[Path]:
    """Walk given files/directories and return sorted `.rs` file paths."""
    result: List[Path] = []
    skip = SKIP_DIRS if include_vendored else (SKIP_DIRS | VENDORED_DIRS)

    for p in paths:
        if p.is_file():
            if p.suffix == ".rs":
                result.append(p)
        elif p.is_dir():
            for root, dirs, files in os.walk(p):
                dirs[:] = sorted(d for d in dirs if d not in skip)
                for fname in sorted(files):
                    if fname.endswith(".rs"):
                        result.append(Path(root) / fname)
    return result


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="morf-doctor",
        description="rustc-style diagnostics and Svelte-style auto-migrator for MORF v8.",
    )
    parser.add_argument(
        "paths",
        nargs="*",
        default=["."],
        help="Rust files or repository directories to scan (default: current directory).",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="CI gate mode: do not modify files; exit non-zero if any error diagnostics are found.",
    )
    parser.add_argument(
        "--explain",
        action="store_true",
        help="Print detailed rustc-style diagnostics with rationale notes and exact migration hints.",
    )
    parser.add_argument(
        "--fix",
        action="store_true",
        help="Apply safe token-aware auto-migrations (MORF001, MORF002) in place.",
    )
    parser.add_argument(
        "--dry-run",
        "-n",
        action="store_true",
        help="With --fix, print unified diff previews without writing files.",
    )
    parser.add_argument(
        "--include-vendored",
        action="store_true",
        help="Also scan vendor/ and .build-inputs/ directories.",
    )
    parser.add_argument(
        "--rule",
        action="append",
        dest="rules",
        help="Only run specified rule code(s) (e.g. --rule MORF001 --rule MORF002).",
    )
    return parser


def run_cli(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)

    if args.check and args.fix:
        print("error: `--check` and `--fix` cannot be used together", file=sys.stderr)
        return 2

    input_paths = [Path(p) for p in args.paths]
    missing = [p for p in input_paths if not p.exists()]
    if missing:
        for m in missing:
            print(f"error: path not found: {m}", file=sys.stderr)
        return 2

    enabled_rules = {r.upper() for r in args.rules} if args.rules else None
    files = discover_rust_files(input_paths, include_vendored=args.include_vendored)

    total_errors = 0
    total_warnings = 0
    total_fixes = 0
    files_changed = 0

    for file_path in files:
        try:
            source = file_path.read_text(encoding="utf-8")
        except OSError as exc:
            print(f"error: failed to read {file_path}: {exc}", file=sys.stderr)
            total_errors += 1
            continue

        diags = analyze_source(file_path, source, enabled_rules=enabled_rules)
        if not diags:
            continue

        source_lines = source.splitlines()

        if args.fix:
            fixed_source, edit_count = apply_fixes(source, diags)
            if edit_count > 0 and fixed_source != source:
                files_changed += 1
                total_fixes += edit_count
                if args.dry_run:
                    diff = difflib.unified_diff(
                        source.splitlines(keepends=True),
                        fixed_source.splitlines(keepends=True),
                        fromfile=f"a/{file_path}",
                        tofile=f"b/{file_path}",
                    )
                    sys.stdout.writelines(diff)
                else:
                    file_path.write_text(fixed_source, encoding="utf-8")
                    print(f"fixed {file_path} ({edit_count} edit{'s' if edit_count != 1 else ''})")

            # Still report remaining non-auto-fixable diagnostics (MORF003, MORF004).
            remaining = [d for d in diags if d.edit is None]
            for d in remaining:
                if d.severity == "error":
                    total_errors += 1
                else:
                    total_warnings += 1
                print(format_diagnostic(d, source_lines, explain=args.explain))
                print()
        else:
            for d in diags:
                if d.severity == "error":
                    total_errors += 1
                else:
                    total_warnings += 1
                print(format_diagnostic(d, source_lines, explain=args.explain))
                print()

    if args.fix:
        verb = "would fix" if args.dry_run else "fixed"
        print(
            f"morf-doctor: scanned {len(files)} file(s), {verb} {total_fixes} issue(s) "
            f"across {files_changed} file(s); {total_errors} error(s), {total_warnings} warning(s) remaining"
        )
    else:
        print(
            f"morf-doctor: scanned {len(files)} file(s); "
            f"{total_errors} error(s), {total_warnings} warning(s)"
        )

    if args.check and total_errors > 0:
        return 1
    return 0


def main() -> None:
    sys.exit(run_cli())


if __name__ == "__main__":
    main()
