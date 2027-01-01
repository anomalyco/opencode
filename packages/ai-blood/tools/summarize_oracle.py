#!/usr/bin/env python3
"""Summarize JSONL output from the native `ai-oracle` differential cassette runner.

Reads JSONL from stdin (or an optional file path), prints a per-protocol parity and
chunk-invariance scoreboard, and exits non-zero (1) if any row has
`chunk_invariant == false`. Exits 2 on CLI, I/O, or malformed JSONL errors.
"""

from __future__ import annotations

import argparse
import collections
import dataclasses
import json
import pathlib
import sys
from typing import Any, Iterable

CORE_PROTOCOLS: tuple[str, ...] = (
    "OpenAiChat",
    "OpenAiResponses",
    "Anthropic",
    "Google",
)
REQUIRED_KEYS: tuple[str, ...] = (
    "path",
    "protocol",
    "interaction",
    "ok",
    "chunk_invariant",
)


@dataclasses.dataclass
class Bucket:
    rows: int = 0
    ok: int = 0
    failed: int = 0
    invariant: int = 0
    drift: int = 0
    non_2xx: int = 0
    load_err: int = 0
    events: int = 0
    tool_calls: int = 0
    finishes: collections.Counter[str] = dataclasses.field(default_factory=collections.Counter)
    error_kinds: collections.Counter[str] = dataclasses.field(default_factory=collections.Counter)

    def add(self, row: dict[str, Any]) -> None:
        self.rows += 1
        ok = row["ok"]
        inv = row["chunk_invariant"]
        if ok:
            self.ok += 1
        else:
            self.failed += 1
            kind = _error_kind(row)
            self.error_kinds[kind] += 1
        if inv:
            self.invariant += 1
        else:
            self.drift += 1

        status = row.get("status")
        if isinstance(status, int) and not isinstance(status, bool):
            if status == 0 and not ok:
                self.load_err += 1
            elif status != 0 and not (200 <= status <= 299):
                self.non_2xx += 1

        events = row.get("events")
        if isinstance(events, int) and not isinstance(events, bool):
            self.events += events

        tools = row.get("tool_calls")
        if isinstance(tools, int) and not isinstance(tools, bool):
            self.tool_calls += tools
        elif isinstance(tools, list):
            self.tool_calls += len(tools)

        finish = row.get("finish")
        if isinstance(finish, str) and finish:
            self.finishes[finish] += 1
        else:
            self.finishes["none"] += 1

    def to_dict(self) -> dict[str, Any]:
        return {
            "rows": self.rows,
            "ok": self.ok,
            "failed": self.failed,
            "invariant": self.invariant,
            "drift": self.drift,
            "non_2xx": self.non_2xx,
            "load_err": self.load_err,
            "events": self.events,
            "tool_calls": self.tool_calls,
            "finishes": dict(sorted(self.finishes.items())),
            "error_kinds": dict(sorted(self.error_kinds.items())),
        }


def _error_kind(row: dict[str, Any]) -> str:
    kind = row.get("error_kind")
    if isinstance(kind, str) and kind:
        return kind
    err = row.get("error")
    if isinstance(err, dict):
        ek = err.get("kind")
        if isinstance(ek, str) and ek:
            return ek
    if isinstance(err, str) and err:
        return err.split(":", 1)[0].strip() or "unknown"
    return "unknown"


def _error_text(row: dict[str, Any]) -> str:
    err = row.get("error")
    if isinstance(err, str) and err:
        return err
    if err is not None:
        return json.dumps(err, separators=(",", ":"), ensure_ascii=False)
    return _error_kind(row)


def parse_rows(lines: Iterable[str]) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    for lineno, raw in enumerate(lines, start=1):
        line = raw.strip()
        if not line:
            continue
        try:
            obj = json.loads(line)
        except json.JSONDecodeError as exc:
            raise ValueError(f"line {lineno}: invalid JSON: {exc}") from exc
        if not isinstance(obj, dict):
            raise ValueError(f"line {lineno}: expected JSON object")
        for key in REQUIRED_KEYS:
            if key not in obj:
                raise ValueError(f"line {lineno}: missing required field '{key}'")
        if not isinstance(obj["protocol"], str) or not obj["protocol"]:
            raise ValueError(f"line {lineno}: 'protocol' must be a non-empty string")
        if not isinstance(obj["ok"], bool):
            raise ValueError(f"line {lineno}: 'ok' must be a boolean")
        if not isinstance(obj["chunk_invariant"], bool):
            raise ValueError(f"line {lineno}: 'chunk_invariant' must be a boolean")
        rows.append(obj)
    return rows


def aggregate(
    rows: list[dict[str, Any]],
) -> tuple[dict[str, Bucket], Bucket, list[dict[str, Any]], list[dict[str, Any]]]:
    buckets: dict[str, Bucket] = {proto: Bucket() for proto in CORE_PROTOCOLS}
    total = Bucket()
    failures: list[dict[str, Any]] = []
    drifts: list[dict[str, Any]] = []
    for row in rows:
        proto = row["protocol"]
        bucket = buckets.get(proto)
        if bucket is None:
            bucket = Bucket()
            buckets[proto] = bucket
        bucket.add(row)
        total.add(row)
        if not row["ok"]:
            failures.append(row)
        if not row["chunk_invariant"]:
            drifts.append(row)
    return buckets, total, failures, drifts


def _format_counter(counter: collections.Counter[str]) -> str:
    if not counter:
        return "-"
    parts = [f"{k}={v}" for k, v in sorted(counter.items(), key=lambda kv: (-kv[1], kv[0]))]
    return ", ".join(parts)


def render_table(
    buckets: dict[str, Bucket],
    total: Bucket,
    failures: list[dict[str, Any]],
    drifts: list[dict[str, Any]],
    max_failures: int,
) -> str:
    ordered = list(CORE_PROTOCOLS) + sorted(p for p in buckets if p not in CORE_PROTOCOLS)
    name_w = max([len("Protocol"), len("TOTAL"), *(len(p) for p in ordered)])
    header = (
        f"{'Protocol':<{name_w}}  {'Rows':>5}  {'OK':>5}  {'Fail':>5}  "
        f"{'OK%':>6}  {'Inv':>5}  {'Drift':>5}  {'Events':>7}  {'Tools':>5}"
    )
    sep = (
        f"{'-' * name_w}  {'-' * 5}  {'-' * 5}  {'-' * 5}  "
        f"{'-' * 6}  {'-' * 5}  {'-' * 5}  {'-' * 7}  {'-' * 5}"
    )
    lines = [header, sep]

    def fmt_row(label: str, b: Bucket) -> str:
        pct = f"{(100.0 * b.ok / b.rows):5.1f}%" if b.rows > 0 else "  n/a"
        return (
            f"{label:<{name_w}}  {b.rows:>5}  {b.ok:>5}  {b.failed:>5}  "
            f"{pct:>6}  {b.invariant:>5}  {b.drift:>5}  {b.events:>7}  {b.tool_calls:>5}"
        )

    for proto in ordered:
        lines.append(fmt_row(proto, buckets[proto]))
    lines.append(sep)
    lines.append(fmt_row("TOTAL", total))
    lines.append("")
    lines.append(f"finishes: {_format_counter(total.finishes)}")
    if total.failed > 0:
        lines.append(
            f"errors: {_format_counter(total.error_kinds)} "
            f"(non_2xx={total.non_2xx}, load_err={total.load_err})"
        )
    else:
        lines.append("errors: none")

    if failures and max_failures > 0:
        lines.append("")
        shown = failures[:max_failures]
        lines.append(f"failed rows ({len(failures)} total, showing {len(shown)}):")
        for row in shown:
            status = row.get("status", "?")
            lines.append(
                f"  [{row['protocol']}] {row['path']}#{row['interaction']} "
                f"status={status} {_error_text(row)}"
            )
        if len(failures) > len(shown):
            lines.append(f"  ... and {len(failures) - len(shown)} more")

    if drifts:
        lines.append("")
        shown_d = drifts if max_failures <= 0 else drifts[:max_failures]
        lines.append(f"chunk-invariance drift ({len(drifts)} total, showing {len(shown_d)}):")
        for row in shown_d:
            chunk = row.get("mismatch_chunk", "?")
            detail = row.get("mismatch_detail", "")
            lines.append(
                f"  [{row['protocol']}] {row['path']}#{row['interaction']} "
                f"chunk={chunk} {detail}".rstrip()
            )
        if len(drifts) > len(shown_d):
            lines.append(f"  ... and {len(drifts) - len(shown_d)} more")

    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Print a per-protocol parity and chunk-invariance scoreboard from ai-oracle JSONL."
    )
    parser.add_argument(
        "input",
        nargs="?",
        default="-",
        help="Input JSONL file path (default: stdin).",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        dest="as_json",
        help="Emit the scoreboard summary as JSON.",
    )
    parser.add_argument(
        "--max-failures",
        type=int,
        default=20,
        help="Maximum failed/drift rows to print in text mode (default: 20).",
    )
    args = parser.parse_args(argv)

    try:
        if args.input == "-":
            if hasattr(sys.stdin, "reconfigure"):
                sys.stdin.reconfigure(encoding="utf-8")
            rows = parse_rows(sys.stdin)
        else:
            with pathlib.Path(args.input).open("r", encoding="utf-8") as handle:
                rows = parse_rows(handle)
    except (OSError, UnicodeDecodeError, ValueError) as exc:
        print(f"summarize_oracle: {exc}", file=sys.stderr)
        return 2

    buckets, total, failures, drifts = aggregate(rows)
    if args.as_json:
        payload = {
            "total": total.to_dict(),
            "protocols": {proto: buckets[proto].to_dict() for proto in buckets},
            "drift_rows": drifts,
            "failed_count": len(failures),
            "drift_count": len(drifts),
        }
        print(json.dumps(payload, indent=2))
    else:
        print(render_table(buckets, total, failures, drifts, args.max_failures))

    return 1 if total.drift > 0 else 0


if __name__ == "__main__":
    sys.exit(main())
