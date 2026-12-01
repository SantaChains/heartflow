#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Audit a heartflow session transcript (sessions/<id>.jsonl).

Reusable post-hoc analysis of a recorded session: tool-call sequence with
redundancy signals, token economics, compaction markers. Born from the
2026-12-01 audit that traced a 64-iteration truncation back to a
re-read loop (69% redundant calls) caused by replay-projection stubs.

Usage (run via uv, no bare python on this machine):
    uv run scripts/audit_session.py <session.jsonl> calls   # tool sequence + redundancy
    uv run scripts/audit_session.py <session.jsonl> tokens  # token totals + compaction timeline
    uv run scripts/audit_session.py <session.jsonl> all     # both (default)
"""

import json
import sys
from collections import Counter
from pathlib import Path

USAGE = __doc__.strip()


def load(path):
    lines = []
    text = Path(path).read_text(encoding="utf-8", errors="replace")
    for i, raw in enumerate(text.splitlines(), 1):
        raw = raw.strip()
        if not raw:
            continue
        try:
            lines.append((i, json.loads(raw)))
        except json.JSONDecodeError as e:
            print(f"[line {i}] JSON parse error: {e}")
    return lines


def tool_sequence(lines):
    """Replay tool_use -> tool_result pairing; returns call records."""
    seq = []  # (line_no, name, input_brief, out_len, err, out_head)
    pending = {}  # call_id -> (line_no, name, input_brief)
    for i, obj in lines:
        msg = obj.get("message")
        if not msg:
            continue
        role = msg.get("role")
        blocks = msg.get("blocks", [])
        if role == "assistant":
            for b in blocks:
                if b.get("type") == "tool_use":
                    inp = b.get("input", "")
                    brief = inp if len(inp) <= 160 else inp[:160] + "..."
                    pending[b.get("id")] = (i, b.get("name"), brief)
        elif role == "tool":
            for b in blocks:
                if b.get("type") == "tool_result":
                    cid = b.get("tool_use_id")
                    out = b.get("output", "")
                    err = b.get("is_error", False)
                    meta = pending.pop(cid, (i, "?", "?"))
                    seq.append(
                        (meta[0], meta[1], meta[2], len(out), err,
                         out[:120].replace("\n", " | "))
                    )
    return seq


def cmd_calls(lines):
    seq = tool_sequence(lines)
    print(f"total tool calls: {len(seq)}")
    print("by tool:", dict(Counter(s[1] for s in seq)))
    errors = [s for s in seq if s[4]]
    print(f"errors: {len(errors)}")

    print("\n=== call sequence (line / tool / input brief / out len / err) ===")
    for n, (line, name, brief, out_len, err, _head) in enumerate(seq, 1):
        flag = " ERR" if err else ""
        print(f"{n:3d} L{line:3d} {name:14s} out={out_len:6d}{flag}  {brief}")

    print("\n=== repeated identical inputs (potential redundancy) ===")
    for inp, cnt in Counter(s[2] for s in seq).items():
        if cnt > 1:
            print(f"x{cnt}: {inp[:140]}")

    # §27 P5 read ledger: hf tags identical re-reads of unchanged files with a
    # readLedger banner in the tool result. Count what the agent still chose
    # to re-read (and what tools carry the banner, in case of future spread).
    ledger_hits = Counter()
    ledger_dupes = 0
    for _i, obj in lines:
        msg = obj.get("message")
        if msg and msg.get("role") == "tool":
            for b in msg.get("blocks", []):
                if (b.get("type") == "tool_result"
                        and '"duplicateOfPreviousRead": true' in b.get("output", "")):
                    ledger_hits[b.get("tool_name", "?")] += 1
                    ledger_dupes += 1
    print(f"\n=== read-ledger duplicate re-reads (§27 P5): {ledger_dupes} ===")
    if ledger_hits:
        print("by tool:", dict(ledger_hits))

    print("\n=== large outputs (candidates for truncation) ===")
    for n, (line, name, brief, out_len, _err, head) in enumerate(seq, 1):
        if out_len > 8000:
            print(f"call#{n} L{line} {name} out={out_len}  head: {head}")

    print("\n=== error details ===")
    for n, (line, name, brief, _out_len, err, head) in enumerate(seq, 1):
        if err:
            print(f"call#{n} L{line} {name}: {brief}\n   out: {head}")

    print("\n=== final assistant text (last non-empty text block) ===")
    for _i, obj in reversed(lines):
        msg = obj.get("message")
        if msg and msg.get("role") == "assistant":
            texts = [b.get("text", "") for b in msg.get("blocks", [])
                     if b.get("type") == "text"]
            if texts and texts[0].strip():
                t = texts[-1]
                print(t[:3000] + ("..." if len(t) > 3000 else f"  [len={len(t)}]"))
                break


def cmd_tokens(lines):
    tin = tout = tcached = 0
    turns = 0
    first_ts = last_ts = None
    events = []
    for _i, obj in lines:
        ts = obj.get("ts")
        if ts:
            if first_ts is None:
                first_ts = ts
            last_ts = ts
        msg = obj.get("message")
        if not msg:
            continue
        u = msg.get("usage")
        if msg.get("role") == "assistant" and u:
            turns += 1
            tin += u.get("input_tokens", 0)
            tout += u.get("output_tokens", 0)
            tcached += (u.get("cache_read_input_tokens", 0)
                        + u.get("cache_creation_input_tokens", 0))
        if msg.get("role") == "user":
            for b in msg.get("blocks", []):
                if (b.get("type") == "text"
                        and b.get("text", "").startswith("[CONTINUATION")):
                    events.append((ts, "compaction-marker", b.get("text", "")[:80]))

    if first_ts is None or last_ts is None:
        print("no timestamps in transcript")
        return
    print(f"duration: {(last_ts - first_ts)/1000:.0f}s, assistant turns: {turns}")
    print(f"sum(input_tokens)={tin:,}  sum(output_tokens)={tout:,}  cache={tcached:,}")
    print(f"avg input per turn: {tin // max(turns, 1):,}")
    for ts, kind, detail in events:
        print(f"{kind} @ +{(ts - first_ts)/1000:.0f}s: {detail}")


def main():
    args = sys.argv[1:]
    if not args or args[0] in ("-h", "--help"):
        print(USAGE)
        return 0 if not args else 2
    if len(args) < 1:
        print(USAGE)
        return 2
    path = args[0]
    mode = args[1] if len(args) > 1 else "all"
    if mode not in ("calls", "tokens", "all"):
        print(f"unknown mode: {mode}\n\n{USAGE}")
        return 2
    lines = load(path)
    if mode in ("calls", "all"):
        cmd_calls(lines)
    if mode in ("tokens", "all"):
        cmd_tokens(lines)
    return 0


if __name__ == "__main__":
    sys.exit(main())
