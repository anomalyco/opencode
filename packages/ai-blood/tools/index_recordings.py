#!/usr/bin/env python3
"""Index and SHA-256-verify read-only `@opencode/http-recorder` v1 recordings.

Scans every `.json` file under `--recordings-dir` without modifying the directory,
classifies each recorded interaction into one of the four supported streaming
protocols (`OpenAiChat`, `OpenAiResponses`, `Anthropic`, `Google`) — including
decoded `4xx`/`5xx` HTTP-error interactions on those four protocols — or an
explicit `unsupported:<reason>` bucket, and emits deterministic sorted JSONL rows:

    {"path":"<relative-path>","protocol":"<label>","interaction":0,"chunks":[1,7,64,4096]}

HTTP-error interactions for the four core protocols emit empty `chunks` plus
explicit `status` and `is_http_error` markers:

    {"path":"<relative-path>","protocol":"<label>","interaction":0,"chunks":[],"status":429,"is_http_error":true}

Use `--manifest <path>` to write (or verify with `--check`) a `sha256sum`-compatible
SHA-256 manifest of all scanned recording files.
"""

from __future__ import annotations

import argparse
import base64
import binascii
import collections
import hashlib
import json
import pathlib
import sys
import urllib.parse
from typing import Any

DEFAULT_CHUNKS: list[int] = [1, 7, 64, 4096]
SUPPORTED_PROTOCOLS: tuple[str, ...] = (
    "OpenAiChat",
    "OpenAiResponses",
    "Anthropic",
    "Google",
)
# Matches Blood std.text.is_ascii_space / str.trim() (excludes \x0b and Unicode spaces).
ASCII_WS: str = " \t\n\x0c\r"
UTF8_BODY_ENCODINGS: frozenset[str] = frozenset({"", "text", "utf8", "utf-8"})


def _content_type(headers: Any) -> str:
    if not isinstance(headers, dict):
        return ""
    for key, value in headers.items():
        if str(key).lower() == "content-type":
            raw = value[0] if isinstance(value, list) and value else value
            return str(raw).split(";", 1)[0].strip().lower()
    return ""


def _tags(metadata: Any) -> set[str]:
    if not isinstance(metadata, dict):
        return set()
    raw = metadata.get("tags")
    if not isinstance(raw, list):
        return set()
    return {str(item) for item in raw}


def _http_error_body_encoding_error(resp: dict[str, Any]) -> str | None:
    """Return an `unsupported:*` label when a 4xx/5xx body cannot decode as UTF-8."""
    body_encoding = resp.get("bodyEncoding")
    if body_encoding is None:
        enc = ""
    elif isinstance(body_encoding, str):
        enc = body_encoding.strip().lower()
    else:
        return "unsupported:malformed"
    if enc in UTF8_BODY_ENCODINGS:
        return None
    if enc == "base64":
        body = resp.get("body")
        if body is None:
            return None
        if not isinstance(body, str):
            return "unsupported:malformed"
        try:
            raw = base64.b64decode(body.encode("ascii"), validate=True)
            raw.decode("utf-8")
        except (UnicodeEncodeError, binascii.Error, UnicodeDecodeError, ValueError):
            return "unsupported:encoding-base64"
        return None
    return f"unsupported:encoding-{enc}"


def classify_interaction(metadata: Any, interaction: Any) -> str:
    """Classify one `@opencode/http-recorder` v1 interaction."""
    label, _, _ = _inspect_interaction(metadata, interaction)
    return label


def _inspect_interaction(metadata: Any, interaction: Any) -> tuple[str, bool, int]:
    """Return `(protocol_or_unsupported, is_http_error, status)` for one interaction."""
    if not isinstance(interaction, dict):
        return "unsupported:malformed", False, 0

    transport = interaction.get("transport")
    if transport != "http":
        label = str(transport).lower() if transport else "unknown"
        return f"unsupported:transport-{label}", False, 0

    req = interaction.get("request")
    resp = interaction.get("response")
    if not isinstance(req, dict) or not isinstance(resp, dict):
        return "unsupported:malformed", False, 0

    method = str(req.get("method", "")).upper()
    url = str(req.get("url", ""))
    path = urllib.parse.urlparse(url).path
    try:
        status = int(resp.get("status", 0))
    except (TypeError, ValueError):
        return "unsupported:malformed", False, 0
    if isinstance(resp.get("status"), bool) or status < 0:
        return "unsupported:malformed", False, 0
    body_encoding = resp.get("bodyEncoding")
    ctype = _content_type(resp.get("headers"))
    tags = _tags(metadata)

    # Explicit non-text modalities that reuse a shared endpoint path.
    if "protocol:google-speech" in tags:
        return "unsupported:speech", False, status
    if "protocol:google-transcription" in tags:
        return "unsupported:transcription", False, status
    if "protocol:google-images" in tags:
        return "unsupported:images", False, status
    # Google Interactions image/video jobs share the /interactions endpoint with SSE chat.
    if "protocol:google-interactions-images" in tags:
        return "unsupported:images", False, status
    if "protocol:google-interactions-video" in tags:
        return "unsupported:video", False, status

    # Dedicated non-core wire protocols and modalities (grouped across POST/GET/DELETE).
    if (
        path.endswith("/converse-stream")
        or path.endswith("/converse")
        or ctype == "application/vnd.amazon.eventstream"
    ):
        return "unsupported:bedrock-converse", False, status
    if path.endswith("/interactions") or "/interactions/" in path:
        return "unsupported:google-interactions", False, status
    if path.endswith("/v2/chat"):
        return "unsupported:cohere-chat", False, status
    if path.endswith("/responses/compact"):
        return "unsupported:responses-compact", False, status
    if (
        path.endswith("/embeddings")
        or ":batchEmbedContents" in path
        or ":predict" in path
        or "protocol:google-vertex-predict-embeddings" in tags
    ):
        return "unsupported:embeddings", False, status
    if (
        "/images/" in path
        or path.endswith("/image_generation")
        or path.endswith("/multimodal-generation/generation")
        or "protocol:cloudflare-workers-ai-images" in tags
    ):
        return "unsupported:images", False, status
    if (
        "/audio/speech" in path
        or "/text-to-speech" in path
        or path.endswith("/speak")
        or path.startswith("/tts/")
    ):
        return "unsupported:speech", False, status
    if (
        "/audio/transcriptions" in path
        or "/speech-to-text" in path
        or path.endswith("/listen")
        or "/transcript" in path
        or path.endswith("/v2/upload")
    ):
        return "unsupported:transcription", False, status
    if (
        "/videos" in path
        or "/video_generation" in path
        or path.endswith(".mp4")
        or ctype.startswith("video/")
    ):
        return "unsupported:video", False, status
    if (
        path.endswith("/systemone")
        or path.endswith("/decisions")
        or "protocol:system-one" in tags
    ):
        return "unsupported:decisions", False, status
    if "protocol:cloudflare-run-extraction" in tags:
        return "unsupported:extraction", False, status

    # Four core streaming wire protocols.
    protocol: str | None = None
    if path.endswith("/chat/completions"):
        protocol = "OpenAiChat"
    elif path.endswith("/responses"):
        protocol = "OpenAiResponses"
    elif path.endswith("/messages"):
        protocol = "Anthropic"
    elif ":streamGenerateContent" in path:
        protocol = "Google"
    elif ":generateContent" in path:
        return "unsupported:non-sse", False, status

    if protocol is None:
        return "unsupported:unknown-endpoint", False, status
    if method != "POST":
        return f"unsupported:method-{method.lower() or 'unknown'}", False, status
    if 400 <= status <= 599:
        enc_err = _http_error_body_encoding_error(resp)
        if enc_err is not None:
            return enc_err, False, status
        return protocol, True, status
    if status != 200:
        return f"unsupported:http-status-{status}", False, status
    if not isinstance(resp.get("body"), str):
        return "unsupported:malformed", False, status
    if body_encoding is not None:
        if not isinstance(body_encoding, str):
            return "unsupported:malformed", False, status
        enc = body_encoding.strip(ASCII_WS).lower()
        if enc not in UTF8_BODY_ENCODINGS:
            return f"unsupported:encoding-{enc}", False, status
    if ctype != "text/event-stream":
        return "unsupported:non-sse", False, status
    return protocol, False, status


def _is_inside(candidate: pathlib.Path, directory: pathlib.Path) -> bool:
    try:
        candidate.resolve().relative_to(directory.resolve())
        return True
    except ValueError:
        return False


def scan_recordings(
    recordings_dir: pathlib.Path,
) -> tuple[list[dict[str, Any]], list[tuple[str, str]], str]:
    """Scan all `.json` recordings read-only and return rows, manifest entries, and tree digest."""
    if not recordings_dir.is_dir():
        raise FileNotFoundError(f"recordings directory not found: {recordings_dir}")

    files = sorted(
        (p for p in recordings_dir.rglob("*.json") if p.is_file()),
        key=lambda p: p.relative_to(recordings_dir).as_posix(),
    )
    rows: list[dict[str, Any]] = []
    manifest: list[tuple[str, str]] = []
    tree_hasher = hashlib.sha256()

    for path in files:
        rel = path.relative_to(recordings_dir).as_posix()
        raw_bytes = path.read_bytes()
        digest = hashlib.sha256(raw_bytes).hexdigest()
        manifest.append((rel, digest))
        tree_hasher.update(rel.encode("utf-8") + b"\0" + digest.encode("ascii") + b"\n")

        try:
            payload = json.loads(raw_bytes.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise ValueError(f"invalid JSON in {rel}: {exc}") from exc

        if not isinstance(payload, dict) or payload.get("version") != 1:
            raise ValueError(f"unsupported recording version in {rel}: expected version 1")

        interactions = payload.get("interactions")
        if not isinstance(interactions, list):
            raise ValueError(f"missing interactions list in {rel}")

        metadata = payload.get("metadata")
        for idx, interaction in enumerate(interactions):
            label, is_http_error, status = _inspect_interaction(metadata, interaction)
            row: dict[str, Any] = {
                "path": rel,
                "protocol": label,
                "interaction": idx,
                "chunks": [] if is_http_error else list(DEFAULT_CHUNKS),
            }
            if is_http_error:
                row["status"] = status
                row["is_http_error"] = True
            rows.append(row)

    rows.sort(key=lambda r: (r["path"], r["interaction"]))
    return rows, manifest, tree_hasher.hexdigest()


def render_jsonl(rows: list[dict[str, Any]]) -> bytes:
    lines = [json.dumps(row, separators=(",", ":"), ensure_ascii=False) for row in rows]
    return ("\n".join(lines) + ("\n" if lines else "")).encode("utf-8")


def render_manifest(manifest: list[tuple[str, str]]) -> bytes:
    lines = [f"{digest}  {rel}" for rel, digest in manifest]
    return ("\n".join(lines) + ("\n" if lines else "")).encode("utf-8")


def summarize(
    rows: list[dict[str, Any]],
    file_count: int,
    tree_digest: str,
    index_digest: str,
) -> dict[str, Any]:
    counts: collections.Counter[str] = collections.Counter(r["protocol"] for r in rows)
    http_err_counts: collections.Counter[str] = collections.Counter(
        r["protocol"] for r in rows if r.get("is_http_error") is True
    )
    supported = {proto: counts.get(proto, 0) for proto in SUPPORTED_PROTOCOLS}
    http_errors = {proto: http_err_counts.get(proto, 0) for proto in SUPPORTED_PROTOCOLS}
    excluded = {
        key: counts[key]
        for key in sorted(counts)
        if key not in SUPPORTED_PROTOCOLS
    }
    supported_total = sum(supported.values())
    http_error_total = sum(http_errors.values())
    return {
        "total_files": file_count,
        "total_interactions": len(rows),
        "supported_total": supported_total,
        "stream_total": supported_total - http_error_total,
        "http_error_total": http_error_total,
        "excluded_total": sum(excluded.values()),
        "supported": supported,
        "http_errors": http_errors,
        "excluded": excluded,
        "corpus_sha256": tree_digest,
        "index_sha256": index_digest,
    }


def _check_file(target: pathlib.Path, expected: bytes, label: str) -> str | None:
    if not target.is_file():
        return f"{label} missing: {target}"
    actual = target.read_bytes()
    if actual != expected:
        want_h = hashlib.sha256(expected).hexdigest()
        got_h = hashlib.sha256(actual).hexdigest()
        return f"{label} drift in {target}: expected sha256 {want_h}, found {got_h}"
    return None


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Index and verify @opencode/http-recorder v1 recordings read-only."
    )
    parser.add_argument(
        "--recordings-dir",
        required=True,
        type=pathlib.Path,
        help="Path to the read-only recordings directory.",
    )
    parser.add_argument(
        "--out",
        required=True,
        type=pathlib.Path,
        help="Output JSONL index path (or file to verify under --check).",
    )
    parser.add_argument(
        "--manifest",
        type=pathlib.Path,
        default=None,
        help="Optional sha256sum-compatible manifest path for scanned recording files.",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="Verify existing --out (and --manifest if set) without writing any files.",
    )
    parser.add_argument(
        "--json-summary",
        action="store_true",
        help="Print the census summary as JSON.",
    )
    args = parser.parse_args(argv)

    if not args.check:
        if _is_inside(args.out, args.recordings_dir):
            parser.error("--out must not be inside --recordings-dir")
        if args.manifest is not None and _is_inside(args.manifest, args.recordings_dir):
            parser.error("--manifest must not be inside --recordings-dir")

    try:
        rows, manifest, tree_digest = scan_recordings(args.recordings_dir)
    except (OSError, ValueError) as exc:
        print(f"index_recordings: {exc}", file=sys.stderr)
        return 1

    jsonl_bytes = render_jsonl(rows)
    index_digest = hashlib.sha256(jsonl_bytes).hexdigest()
    manifest_bytes = render_manifest(manifest) if args.manifest is not None else None

    if args.check:
        errors: list[str] = []
        err = _check_file(args.out, jsonl_bytes, "index")
        if err:
            errors.append(err)
        if args.manifest is not None and manifest_bytes is not None:
            merr = _check_file(args.manifest, manifest_bytes, "manifest")
            if merr:
                errors.append(merr)
        if errors:
            for item in errors:
                print(f"index_recordings: {item}", file=sys.stderr)
            return 1
    else:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_bytes(jsonl_bytes)
        if args.manifest is not None and manifest_bytes is not None:
            args.manifest.parent.mkdir(parents=True, exist_ok=True)
            args.manifest.write_bytes(manifest_bytes)

    summary = summarize(rows, len(manifest), tree_digest, index_digest)
    if args.json_summary:
        print(json.dumps(summary, indent=2))
    else:
        mode = "CHECK OK" if args.check else "WROTE"
        print(f"index_recordings: {mode} {args.out}")
        print(f"files: {summary['total_files']}  interactions: {summary['total_interactions']}")
        print(
            f"supported: {summary['supported_total']} "
            f"(stream={summary['stream_total']}, http_error={summary['http_error_total']})"
        )
        for proto, count in summary["supported"].items():
            he = summary["http_errors"][proto]
            suffix = f" (http_error={he})" if he > 0 else ""
            print(f"  {proto}: {count}{suffix}")
        print(f"excluded: {summary['excluded_total']}")
        for reason, count in summary["excluded"].items():
            print(f"  {reason}: {count}")
        print(f"corpus_sha256: {summary['corpus_sha256']}")
        print(f"index_sha256: {summary['index_sha256']}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
