#!/usr/bin/env python3
"""Verify `ai_replay` covers every non-core row in `oracle/index.jsonl`.

The index has 543 rows across 354 recordings: 355 core rows (347 streaming plus
8 `is_http_error` rows across `OpenAiChat`, `OpenAiResponses`, `Anthropic`,
`Google`) plus 188 non-core `unsupported:*` rows.  This tool runs the matching
`ai_replay` replay flag for every non-core recording file, checks exit status,
replay mode label, exact reported interaction counts (allowing only audited
per-file skipped interactions), video `ok`/`fail` counts, and WebSocket
recorded provider error counts.  Output is a compact summary with no model
names.

Exit codes:
  0  Every non-core file replayed cleanly and all 543 rows are accounted for.
  1  A replay failed, counts drifted, or index rows are unmapped.
  2  CLI usage, environment, I/O, or index JSON error.
"""

from __future__ import annotations

import argparse
import collections
import dataclasses
import json
import pathlib
import re
import subprocess
import sys
from typing import Any

CORE_PROTOCOLS: tuple[str, ...] = (
    "OpenAiChat",
    "OpenAiResponses",
    "Anthropic",
    "Google",
)
CORE_PROTOCOL_SET: frozenset[str] = frozenset(CORE_PROTOCOLS)

EXPECTED_TOTAL_ROWS = 543
EXPECTED_CORE_ROWS = 355
EXPECTED_NONCORE_ROWS = 188

EMBEDDINGS_PROTOCOL = "unsupported:embeddings"
VIDEO_PROTOCOL = "unsupported:video"
WS_PROTOCOL = "unsupported:transport-websocket"
EMBED_PROVIDERS: tuple[str, ...] = ("openai", "google", "cohere", "vertex")

# Exact ai_replay flag prefix for each non-core index protocol label.  The
# recording path is appended after these flags.  Keys are kept sorted, and
# `flags[0].removeprefix("--")` matches `airo_replay_mode_label` in
# `replay/src/oracle_main.blood`.
ROUTE_FLAGS: dict[str, tuple[str, ...]] = {
    "unsupported:bedrock-converse": ("--replay-bedrock",),
    "unsupported:cohere-chat": ("--replay-cohere",),
    "unsupported:decisions": ("--replay-decision",),
    "unsupported:extraction": ("--replay-extraction",),
    "unsupported:google-interactions": ("--replay-interactions",),
    "unsupported:images": ("--replay-image",),
    "unsupported:non-sse": ("--replay-chat-json",),
    "unsupported:responses-compact": ("--replay-compact",),
    "unsupported:speech": ("--replay-speech",),
    "unsupported:transcription": ("--replay-transcription",),
    "unsupported:transport-websocket": ("--replay-ws",),
    "unsupported:video": ("--replay-video", "auto"),
}

# Audited non-replayable interactions in oracle/index.jsonl that ai_replay
# intentionally skips, mapped to their exact 0-based interaction indices:
#   - AssemblyAI upload-only POST /v2/upload (HTTP 200, {"upload_url": ...})
#   - Bedrock Converse HTTP 400 application/json response
#   - Google Interactions DELETE /v1beta/interactions/... (HTTP 200, {})
EXPECTED_SKIPPED_INTERACTIONS: dict[str, frozenset[int]] = {
    "assemblyai-transcription/uploads-submits-and-polls-a-transcript.json": frozenset({0}),
    "bedrock-converse-thinking-binding/keeps-a-session-working-after-the-system-prompt-changes.json": frozenset({2}),
    "examples/media/transcription-jobs.json": frozenset({0}),
    "google-interactions/continues-tool-results-with-previous-interaction-id.json": frozenset({2}),
}
EXPECTED_SKIPPED_TOTAL = sum(len(ixs) for ixs in EXPECTED_SKIPPED_INTERACTIONS.values())
EXPECTED_REPLAYED_ROWS = EXPECTED_NONCORE_ROWS - EXPECTED_SKIPPED_TOTAL

# Audited WebSocket fixtures containing recorded provider-error turns
# (previous_response_not_found continuation rejection).
EXPECTED_WS_ERRORS: dict[str, int] = {
    "openai-responses-websocket/recovers-from-explicit-continuation-rejection.json": 1,
}

_RE_ORACLE_OK = re.compile(
    r"^ai-oracle: ([a-z-]+) ok interactions=(\d+)(?: (.*))?$",
    re.MULTILINE,
)
_RE_WS_ERRORS = re.compile(r"\berrors=(\d+)\b")
_RE_VIDEO_TOTAL = re.compile(r"^video: total=(\d+) ok=(\d+) fail=(\d+)$", re.MULTILINE)


class CliError(Exception):
    """Raised for execution environment, I/O, or malformed-index errors (exit 2)."""


@dataclasses.dataclass(frozen=True)
class FilePlan:
    path: str
    protocol: str
    interactions: tuple[int, ...]

    @property
    def rows(self) -> int:
        return len(self.interactions)


def expected_mode_label(protocol: str) -> str:
    """Return the exact `ai-oracle: <mode>` label emitted by `ai_replay`."""
    if protocol == EMBEDDINGS_PROTOCOL:
        return "replay-embed"
    flags = ROUTE_FLAGS.get(protocol)
    if not flags:
        raise CliError(f"no replay route for non-core protocol: {protocol}")
    return flags[0].removeprefix("--")


def load_index(path: pathlib.Path) -> list[dict[str, Any]]:
    """Load and minimally validate an index JSONL file."""
    rows: list[dict[str, Any]] = []
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        raise CliError(f"failed to read index: {exc}") from exc
    for lineno, raw in enumerate(text.splitlines(), start=1):
        line = raw.strip()
        if not line:
            continue
        try:
            obj = json.loads(line)
        except json.JSONDecodeError as exc:
            raise CliError(f"index line {lineno}: invalid JSON: {exc.msg}") from exc
        if not isinstance(obj, dict):
            raise CliError(f"index line {lineno}: expected JSON object")
        rel = obj.get("path")
        proto = obj.get("protocol")
        interaction = obj.get("interaction")
        if not isinstance(rel, str) or not rel:
            raise CliError(f"index line {lineno}: missing or invalid path")
        if not isinstance(proto, str) or not proto:
            raise CliError(f"index line {lineno}: missing or invalid protocol")
        if isinstance(interaction, bool) or not isinstance(interaction, int) or interaction < 0:
            raise CliError(f"index line {lineno}: missing or invalid interaction")
        rows.append(obj)
    return rows


@dataclasses.dataclass(frozen=True)
class IndexPlan:
    total_rows: int
    core_rows: int
    noncore_rows: int
    unmapped_rows: int
    protocol_counts: dict[str, int]
    files: tuple[FilePlan, ...]


def plan_index(rows: list[dict[str, Any]]) -> IndexPlan:
    """Validate unique `(path, interaction)` rows and group non-core rows by file."""
    protocol_counts: collections.Counter[str] = collections.Counter()
    core_rows = 0
    noncore_rows = 0
    unmapped_rows = 0
    seen_keys: set[tuple[str, int]] = set()
    by_path: dict[str, list[dict[str, Any]]] = collections.defaultdict(list)

    for row in rows:
        rel = row["path"]
        interaction = row["interaction"]
        key = (rel, interaction)
        if key in seen_keys:
            raise CliError(f"duplicate index row for interaction {interaction}")
        seen_keys.add(key)
        proto = row["protocol"]
        protocol_counts[proto] += 1
        if proto in CORE_PROTOCOL_SET:
            core_rows += 1
        elif proto == EMBEDDINGS_PROTOCOL or proto in ROUTE_FLAGS:
            noncore_rows += 1
            by_path[rel].append(row)
        else:
            unmapped_rows += 1

    plans: list[FilePlan] = []
    for rel in sorted(by_path):
        path_rows = by_path[rel]
        labels = sorted({r["protocol"] for r in path_rows})
        if len(labels) != 1:
            raise CliError(
                f"recording file has {len(labels)} non-core protocol labels; expected one"
            )
        proto = labels[0]
        interactions = tuple(sorted(r["interaction"] for r in path_rows))
        plans.append(FilePlan(path=rel, protocol=proto, interactions=interactions))

    return IndexPlan(
        total_rows=len(rows),
        core_rows=core_rows,
        noncore_rows=noncore_rows,
        unmapped_rows=unmapped_rows,
        protocol_counts=dict(sorted(protocol_counts.items())),
        files=tuple(plans),
    )


def detect_embed_provider(
    relative_path: str,
    recording: dict[str, Any] | None = None,
) -> str:
    """Auto-detect openai/google/cohere/vertex from recording URLs, tags, and path."""
    low_path = relative_path.lower()
    urls: list[str] = []
    tags: list[str] = []
    if isinstance(recording, dict):
        metadata = recording.get("metadata")
        if isinstance(metadata, dict) and isinstance(metadata.get("tags"), list):
            tags = [str(tag).lower() for tag in metadata["tags"]]
        interactions = recording.get("interactions")
        if isinstance(interactions, list):
            for interaction in interactions:
                if not isinstance(interaction, dict):
                    continue
                request = interaction.get("request")
                if isinstance(request, dict) and isinstance(request.get("url"), str):
                    urls.append(request["url"].lower())
    url_text = " ".join(urls)
    tag_set = set(tags)
    if (
        ":predict" in url_text
        or "aiplatform.googleapis.com" in url_text
        or "google-vertex" in low_path
        or "protocol:google-vertex-predict-embeddings" in tag_set
    ):
        return "vertex"
    if "protocol:openai-embeddings" in tag_set or "/compatibility/v1/embeddings" in url_text:
        return "openai"
    if (
        "cohere" in low_path
        or "api.cohere.ai" in url_text
        or "api.cohere.com" in url_text
        or "provider:cohere" in tag_set
    ):
        return "cohere"
    if (
        "google" in low_path
        or "gemini" in low_path
        or "generativelanguage.googleapis.com" in url_text
        or "provider:google" in tag_set
    ):
        return "google"
    return "openai"


def build_command(
    oracle_bin: pathlib.Path,
    recordings_dir: pathlib.Path,
    plan: FilePlan,
    embed_provider: str | None = None,
) -> list[str]:
    """Build the exact ai_replay argv for one non-core recording file."""
    if plan.protocol == EMBEDDINGS_PROTOCOL:
        if embed_provider not in EMBED_PROVIDERS:
            raise CliError(f"invalid embedding provider: {embed_provider!r}")
        flags: tuple[str, ...] = ("--replay-embed", embed_provider)
    else:
        flags = ROUTE_FLAGS.get(plan.protocol, ())
        if not flags:
            raise CliError(f"no replay route for non-core protocol: {plan.protocol}")
    return [str(oracle_bin), *flags, str(recordings_dir / plan.path)]


def parse_replay_output(stdout: str, returncode: int, protocol: str) -> dict[str, int]:
    """Parse ai_replay stdout interaction counts for one expected protocol.

    Video replay reports `video: total=N ok=N fail=N`; every other mode reports
    `ai-oracle: <mode> ok interactions=N ...` (WebSocket also requires `errors=N`).
    """
    if protocol == VIDEO_PROTOCOL:
        matches = _RE_VIDEO_TOTAL.findall(stdout)
        if len(matches) != 1:
            raise ValueError(f"missing or ambiguous video summary in replay output (exit {returncode})")
        total, ok, failed = matches[0]
        return {
            "interactions": int(total),
            "ok": int(ok),
            "failed": int(failed),
        }

    want_mode = expected_mode_label(protocol)
    matches = _RE_ORACLE_OK.findall(stdout)
    if len(matches) != 1:
        raise ValueError(f"missing or ambiguous replay summary in output (exit {returncode})")
    got_mode, raw_interactions, rest = matches[0]
    if got_mode != want_mode:
        raise ValueError(f"unexpected replay mode {got_mode!r} (expected {want_mode!r})")
    counts = {"interactions": int(raw_interactions)}
    if protocol == WS_PROTOCOL:
        errors = _RE_WS_ERRORS.findall(rest)
        if len(errors) != 1:
            raise ValueError(f"missing or ambiguous errors count in WebSocket output (exit {returncode})")
        counts["errors"] = int(errors[0])
    return counts


def validate_replay_counts(file_plan: FilePlan, counts: dict[str, int]) -> str | None:
    """Return a mismatch reason if `counts` differs from the file's exact contract."""
    expected_skips = EXPECTED_SKIPPED_INTERACTIONS.get(file_plan.path, frozenset())
    expected_replayed = file_plan.rows - len(expected_skips)
    interactions = counts["interactions"]
    if interactions != expected_replayed:
        return f"interactions={interactions} expected={expected_replayed} (rows={file_plan.rows} skipped={len(expected_skips)})"
    if file_plan.protocol == VIDEO_PROTOCOL:
        if counts.get("failed") != 0 or counts.get("ok") != interactions:
            return f"video ok={counts.get('ok')} failed={counts.get('failed')} expected ok={interactions} failed=0"
    if file_plan.protocol == WS_PROTOCOL:
        expected_errors = EXPECTED_WS_ERRORS.get(file_plan.path, 0)
        if counts.get("errors") != expected_errors:
            return f"ws errors={counts.get('errors')} expected={expected_errors}"
    return None


def load_recording_doc(recordings_dir: pathlib.Path, relative_path: str) -> dict[str, Any] | None:
    """Read one recording JSON object, returning None on I/O or decode failure."""
    try:
        doc = json.loads((recordings_dir / relative_path).read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError):
        return None
    return doc if isinstance(doc, dict) else None


def _validate_indexed_interactions(file_plan: FilePlan, doc: dict[str, Any] | None) -> str | None:
    """Verify the recording exists and every indexed interaction index is in bounds."""
    if doc is None:
        return "failed to read recording JSON"
    raw_interactions = doc.get("interactions")
    if not isinstance(raw_interactions, list):
        return "recording missing interactions list"
    total = len(raw_interactions)
    for idx in file_plan.interactions:
        if idx >= total:
            return f"indexed interaction {idx} out of range (len={total})"
    return None


def _safe_detail(stderr: str, stdout: str) -> str:
    text = (stderr or stdout).strip().splitlines()
    line = text[-1] if text else ""
    return line[:200]


def _format_exec_error(
    protocol: str,
    ordinal: int,
    exc: BaseException,
    timeout: float,
    *,
    verbose: bool,
    path: str,
) -> str:
    """Format a subprocess execution error without leaking paths/commands unless verbose."""
    if isinstance(exc, subprocess.TimeoutExpired):
        line = f"[{protocol}] file#{ordinal} exec timed out after {timeout:g}s"
    elif isinstance(exc, OSError) and exc.errno is not None:
        line = f"[{protocol}] file#{ordinal} exec failed: {type(exc).__name__} (errno={exc.errno})"
    else:
        line = f"[{protocol}] file#{ordinal} exec failed: {type(exc).__name__}"
    if verbose:
        line += f" path={path} detail={exc}"
    return line


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Verify ai_replay covers every non-core row in an oracle index."
    )
    parser.add_argument("--oracle-bin", required=True, type=pathlib.Path, help="Path to ai_replay binary.")
    parser.add_argument(
        "--recordings-dir", required=True, type=pathlib.Path, help="Directory of http-recorder recording JSONs."
    )
    parser.add_argument("--index", required=True, type=pathlib.Path, help="Path to oracle/index.jsonl.")
    parser.add_argument("--timeout", type=float, default=120.0, help="Per-file subprocess timeout in seconds.")
    parser.add_argument(
        "--verbose",
        action="store_true",
        help="Show recording paths and replay stderr on failures (may include fixture/model names).",
    )
    args = parser.parse_args(argv)

    if not args.oracle_bin.is_file():
        print(f"check_noncore_parity: oracle binary not found: {args.oracle_bin}", file=sys.stderr)
        return 2
    if not args.recordings_dir.is_dir():
        print(f"check_noncore_parity: recordings dir not found: {args.recordings_dir}", file=sys.stderr)
        return 2
    try:
        rows = load_index(args.index)
        plan = plan_index(rows)
    except (CliError, ValueError) as exc:
        print(f"check_noncore_parity: {exc}", file=sys.stderr)
        return 2

    contract_errors: list[str] = []
    if plan.unmapped_rows:
        contract_errors.append(f"{plan.unmapped_rows} unmapped row(s) with unknown protocol")
    if plan.total_rows != EXPECTED_TOTAL_ROWS:
        contract_errors.append(f"total rows={plan.total_rows} expected={EXPECTED_TOTAL_ROWS}")
    if plan.core_rows != EXPECTED_CORE_ROWS:
        contract_errors.append(f"core rows={plan.core_rows} expected={EXPECTED_CORE_ROWS}")
    if plan.noncore_rows != EXPECTED_NONCORE_ROWS:
        contract_errors.append(
            f"non-core rows={plan.noncore_rows} expected={EXPECTED_NONCORE_ROWS}"
        )

    plan_by_path = {fp.path: fp for fp in plan.files}
    stale_skips = 0
    for skip_path, skip_ixs in sorted(EXPECTED_SKIPPED_INTERACTIONS.items()):
        fp = plan_by_path.get(skip_path)
        if fp is None or not skip_ixs.issubset(fp.interactions):
            stale_skips += 1
    if stale_skips:
        contract_errors.append(f"{stale_skips} stale expected-skip entry/entries not matching index")
    stale_ws = sum(
        1
        for ws_path in EXPECTED_WS_ERRORS
        if ws_path not in plan_by_path or plan_by_path[ws_path].protocol != WS_PROTOCOL
    )
    if stale_ws:
        contract_errors.append(f"{stale_ws} stale expected-WS-error entry/entries not matching index")

    failures: list[str] = []
    covered_rows = 0
    replayed_interactions = 0
    category_rows: collections.Counter[str] = collections.Counter()
    category_files: collections.Counter[str] = collections.Counter()
    category_replayed: collections.Counter[str] = collections.Counter()
    embed_provider_counts: collections.Counter[str] = collections.Counter()

    for ordinal, file_plan in enumerate(plan.files, start=1):
        doc = load_recording_doc(args.recordings_dir, file_plan.path)
        bounds_error = _validate_indexed_interactions(file_plan, doc)
        if bounds_error is not None:
            line = f"[{file_plan.protocol}] file#{ordinal} {bounds_error}"
            if args.verbose:
                line += f" path={file_plan.path}"
            failures.append(line)
            continue
        embed_provider: str | None = None
        if file_plan.protocol == EMBEDDINGS_PROTOCOL:
            embed_provider = detect_embed_provider(file_plan.path, doc)
            embed_provider_counts[embed_provider] += 1
        cmd = build_command(args.oracle_bin, args.recordings_dir, file_plan, embed_provider)
        try:
            proc = subprocess.run(
                cmd,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=args.timeout,
                check=False,
            )
        except (OSError, subprocess.SubprocessError) as exc:
            failures.append(
                _format_exec_error(
                    file_plan.protocol,
                    ordinal,
                    exc,
                    args.timeout,
                    verbose=args.verbose,
                    path=file_plan.path,
                )
            )
            continue
        if proc.returncode != 0:
            detail = _safe_detail(proc.stderr, proc.stdout) if args.verbose else ""
            line = f"[{file_plan.protocol}] file#{ordinal} exit={proc.returncode}"
            if args.verbose:
                line += f" path={file_plan.path} detail={detail}"
            failures.append(line)
            continue
        try:
            counts = parse_replay_output(proc.stdout, proc.returncode, file_plan.protocol)
        except ValueError as exc:
            line = f"[{file_plan.protocol}] file#{ordinal} parse error: {exc}"
            if args.verbose:
                line += f" path={file_plan.path}"
            failures.append(line)
            continue
        mismatch = validate_replay_counts(file_plan, counts)
        if mismatch is not None:
            line = f"[{file_plan.protocol}] file#{ordinal} {mismatch}"
            if args.verbose:
                line += f" path={file_plan.path}"
            failures.append(line)
            continue

        interactions = counts["interactions"]
        covered_rows += file_plan.rows
        replayed_interactions += interactions
        category_rows[file_plan.protocol] += file_plan.rows
        category_files[file_plan.protocol] += 1
        category_replayed[file_plan.protocol] += interactions

    if covered_rows != EXPECTED_NONCORE_ROWS:
        contract_errors.append(
            f"covered non-core rows={covered_rows} expected={EXPECTED_NONCORE_ROWS}"
        )
    if replayed_interactions != EXPECTED_REPLAYED_ROWS:
        contract_errors.append(
            f"replayed non-core rows={replayed_interactions} expected={EXPECTED_REPLAYED_ROWS}"
        )
    if contract_errors:
        for error in contract_errors:
            print(f"check_noncore_parity: {error}", file=sys.stderr)

    if failures or contract_errors:
        print(
            f"noncore parity: FAIL (files={len(plan.files)}, covered={covered_rows}/"
            f"{EXPECTED_NONCORE_ROWS}, replayed={replayed_interactions}/{EXPECTED_REPLAYED_ROWS}, "
            f"failures={len(failures)}, contract_errors={len(contract_errors)})"
        )
        for failure in failures[:20]:
            print(f"FAIL {failure}")
        if len(failures) > 20:
            print(f"... and {len(failures) - 20} more failures")
        return 1

    skipped = covered_rows - replayed_interactions
    print(
        "noncore parity: OK "
        f"(rows total={plan.total_rows} core={plan.core_rows} "
        f"noncore={plan.noncore_rows} covered={covered_rows}/{EXPECTED_NONCORE_ROWS}; "
        f"files={len(plan.files)} replayed={replayed_interactions}/{EXPECTED_REPLAYED_ROWS} "
        f"skipped_observations={skipped}/{EXPECTED_SKIPPED_TOTAL})"
    )
    for proto in sorted(category_rows):
        suffix = ""
        if proto == EMBEDDINGS_PROTOCOL:
            suffix = (
                " ["
                + ", ".join(f"{k}={embed_provider_counts[k]}" for k in EMBED_PROVIDERS)
                + "]"
            )
        print(
            f"  {proto}: rows={category_rows[proto]} files={category_files[proto]} "
            f"replayed={category_replayed[proto]}{suffix}"
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
