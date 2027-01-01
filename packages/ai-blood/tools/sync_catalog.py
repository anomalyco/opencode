#!/usr/bin/env python3
"""Sync or drift-check upstream provider catalog JSON files into `catalog/`.

Modeled on upstream `packages/ai-rs/script/sync-catalog.ts`. Uses only the
Python 3 standard library and contains no hardcoded source paths.

Exit codes:
  0  Sync succeeded, `--check` matched byte-for-byte, `--manifest` was written, `--check-manifest`
     matched byte-for-byte, or `--schema-summary` succeeded.
  1  Drift or missing/extra catalog file detected under `--check` or `--check-manifest`.
  2  CLI usage, environment, I/O, manifest format, or catalog JSON shape error.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import pathlib
import re
import sys
import tempfile

SOURCE_ENV_VAR = "BLOOD_AI_CATALOG_SOURCE"
DEFAULT_DEST = "catalog"
_CATALOG_FILENAME_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*\.json")


class CliError(Exception):
    """Raised for usage, environment, I/O, or malformed catalog errors (exit 2)."""


def _list_catalog_files(directory: pathlib.Path) -> list[str]:
    if not directory.exists():
        return []
    if not directory.is_dir():
        raise CliError(f"not a directory: {directory}")
    try:
        return sorted(entry.name for entry in directory.iterdir() if entry.is_file() and entry.name.endswith(".json"))
    except OSError as exc:
        raise CliError(f"failed to list {directory}: {exc}") from exc


def _parse_providers(raw: str | None) -> list[str] | None:
    if raw is None:
        return None
    parts = [item.strip() for item in raw.split(",")]
    providers: list[str] = []
    seen: set[str] = set()
    for name in parts:
        if not name:
            raise CliError("--providers contains an empty provider name")
        if name.endswith(".json"):
            name = name[:-5]
        if not name or name in (".", "..") or "/" in name or "\\" in name or ":" in name or "\x00" in name:
            raise CliError(f"invalid provider name: {name!r}")
        if name not in seen:
            seen.add(name)
            providers.append(name)
    return sorted(providers)


def _resolve_files(
    source: pathlib.Path,
    dest: pathlib.Path,
    providers: list[str] | None,
    *,
    include_dest: bool,
) -> list[str]:
    if providers is not None:
        return [f"{provider}.json" for provider in providers]
    names = set(_list_catalog_files(source))
    if include_dest:
        names.update(_list_catalog_files(dest))
    return sorted(names)


def _read_bytes_or_none(path: pathlib.Path) -> bytes | None:
    if not path.exists():
        return None
    if not path.is_file():
        raise CliError(f"not a regular file: {path}")
    try:
        return path.read_bytes()
    except OSError as exc:
        raise CliError(f"failed to read {path}: {exc}") from exc


def _write_atomic(path: pathlib.Path, data: bytes) -> None:
    parent = path.parent
    try:
        parent.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        raise CliError(f"failed to create directory {parent}: {exc}") from exc
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=str(parent))
    tmp_path = pathlib.Path(tmp_name)
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
        os.replace(tmp_path, path)
    except OSError as exc:
        try:
            tmp_path.unlink(missing_ok=True)
        except OSError:
            pass
        raise CliError(f"failed to write {path}: {exc}") from exc


def _reject_json_constant(token: str) -> None:
    raise ValueError(f"non-RFC-8259 constant {token}")


def _parse_catalog_json(filename: str, raw: bytes) -> dict:
    """Validate one catalog JSON's shape without ever echoing keys, model names, or content."""
    try:
        doc = json.loads(raw.decode("utf-8"), parse_constant=_reject_json_constant)
    except UnicodeDecodeError as exc:
        raise CliError(f"invalid UTF-8 in {filename}: {exc.reason} at byte {exc.start}") from exc
    except json.JSONDecodeError as exc:
        raise CliError(
            f"invalid JSON in {filename}: {exc.msg} (line {exc.lineno} column {exc.colno})"
        ) from exc
    except ValueError as exc:
        raise CliError(f"invalid JSON in {filename}: {exc}") from exc
    if not isinstance(doc, dict):
        raise CliError(f"{filename}: root must be a JSON object")
    for group_idx, (proto_key, models) in enumerate(doc.items(), start=1):
        if not isinstance(proto_key, str) or not isinstance(models, dict):
            raise CliError(f"{filename}: protocol group #{group_idx} must be a JSON object")
        for entry_idx, entry in enumerate(models.values(), start=1):
            if not isinstance(entry, dict):
                raise CliError(
                    f"{filename}: protocol group #{group_idx} entry #{entry_idx} must be a JSON object"
                )
    return doc


def _validate_and_hash_source(
    source: pathlib.Path,
    files: list[str],
    *,
    allow_missing: bool = False,
) -> list[tuple[str, str]]:
    """Validate JSON shape and hash every selected source catalog, sorted by filename."""
    entries: list[tuple[str, str]] = []
    for filename in sorted(files):
        raw = _read_bytes_or_none(source / filename)
        if raw is None:
            if allow_missing:
                continue
            raise CliError(f"missing source catalog: {source / filename}")
        _parse_catalog_json(filename, raw)
        entries.append((filename, hashlib.sha256(raw).hexdigest()))
    return entries


def _validate_manifest_filenames(files: list[str]) -> None:
    if not files:
        raise CliError("cannot write an empty catalog manifest (no catalog JSON files selected)")
    for filename in files:
        if not _CATALOG_FILENAME_RE.fullmatch(filename):
            raise CliError(f"invalid catalog filename: {filename!r}")


def _render_manifest(entries: list[tuple[str, str]]) -> bytes:
    ordered = sorted(entries, key=lambda item: item[0])
    _validate_manifest_filenames([filename for filename, _ in ordered])
    lines = [f"{digest}  {filename}" for filename, digest in ordered]
    return ("\n".join(lines) + "\n").encode("utf-8")


def _parse_manifest(path: pathlib.Path) -> dict[str, str]:
    raw = _read_bytes_or_none(path)
    if raw is None:
        raise CliError(f"manifest not found: {path}")
    if not raw:
        raise CliError(f"manifest is empty: {path}")
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise CliError(f"manifest is not valid UTF-8: {path}") from exc
    if "\r" in text:
        raise CliError(f"manifest must use LF line endings: {path}")
    if not text.endswith("\n"):
        raise CliError(f"manifest must end with a newline: {path}")
    entries: dict[str, str] = {}
    prev_filename: str | None = None
    for lineno, line in enumerate(text[:-1].split("\n"), start=1):
        if not line:
            raise CliError(f"blank manifest line {lineno} in {path}")
        if len(line) < 67 or line[64:66] != "  ":
            raise CliError(f"malformed manifest line {lineno} in {path}")
        digest = line[:64]
        if any(ch not in "0123456789abcdef" for ch in digest):
            raise CliError(f"malformed manifest digest on line {lineno} in {path}")
        filename = line[66:]
        if not _CATALOG_FILENAME_RE.fullmatch(filename):
            raise CliError(f"invalid manifest filename on line {lineno} in {path}")
        if filename in entries:
            raise CliError(f"duplicate manifest entry on line {lineno} in {path}")
        if prev_filename is not None and filename < prev_filename:
            raise CliError(f"manifest is not sorted on line {lineno} in {path}")
        entries[filename] = digest
        prev_filename = filename
    return entries


def _write_manifest(manifest_path: pathlib.Path, entries: list[tuple[str, str]]) -> None:
    _write_atomic(manifest_path, _render_manifest(entries))


def _check_manifest(
    source: pathlib.Path,
    files: list[str],
    manifest_path: pathlib.Path,
    providers: list[str] | None,
) -> bool:
    manifest_entries = _parse_manifest(manifest_path)
    if providers is not None:
        allowed = set(files)
        manifest_entries = {
            name: digest for name, digest in manifest_entries.items() if name in allowed
        }
    source_entries = _validate_and_hash_source(source, files, allow_missing=True)
    actual = dict(source_entries)
    drifted = False
    if providers is not None:
        for filename in sorted(set(files) - set(actual) - set(manifest_entries)):
            print(f"Missing catalog in source and manifest: {filename}", file=sys.stderr)
            drifted = True
    for filename in sorted(set(manifest_entries) - set(actual)):
        print(f"Manifest lists missing source catalog: {filename}", file=sys.stderr)
        drifted = True
    for filename in sorted(set(actual) - set(manifest_entries)):
        print(f"Extra source catalog missing from manifest: {filename}", file=sys.stderr)
        drifted = True
    for filename in sorted(set(actual) & set(manifest_entries)):
        if actual[filename] != manifest_entries[filename]:
            print(
                f"Catalog manifest drift for {filename} "
                f"(manifest={manifest_entries[filename][:12]}..., source={actual[filename][:12]}...)",
                file=sys.stderr,
            )
            drifted = True
    return not drifted


def _check_catalogs(source: pathlib.Path, dest: pathlib.Path, files: list[str]) -> bool:
    if dest.exists() and not dest.is_dir():
        raise CliError(f"destination is not a directory: {dest}")
    drifted = False
    for filename in files:
        src_bytes = _read_bytes_or_none(source / filename)
        dst_bytes = _read_bytes_or_none(dest / filename)
        if src_bytes is None and dst_bytes is None:
            print(f"Missing catalog in source and destination: {filename}", file=sys.stderr)
            drifted = True
        elif src_bytes is None:
            print(f"Extra catalog in destination (absent from source): {filename}", file=sys.stderr)
            drifted = True
        elif dst_bytes is None:
            print(f"Missing catalog in destination: {filename}", file=sys.stderr)
            drifted = True
        elif dst_bytes != src_bytes:
            print(
                f"Catalog drift detected for {filename} "
                f"(source={len(src_bytes)} bytes, dest={len(dst_bytes)} bytes)",
                file=sys.stderr,
            )
            drifted = True
    return not drifted


def _sync_catalogs(source: pathlib.Path, dest: pathlib.Path, files: list[str]) -> None:
    if dest.exists() and not dest.is_dir():
        raise CliError(f"destination is not a directory: {dest}")
    for filename in files:
        src_path = source / filename
        src_bytes = _read_bytes_or_none(src_path)
        if src_bytes is None:
            raise CliError(f"missing source catalog: {src_path}")
        _write_atomic(dest / filename, src_bytes)
        print(f"Synced {filename} ({len(src_bytes)} bytes)")


def _print_schema_summary(directory: pathlib.Path, providers: list[str] | None) -> None:
    """Print only provider names, positional protocol-group labels, and integer entry counts."""
    if not directory.is_dir():
        raise CliError(f"catalog directory not found: {directory}")
    files = [f"{p}.json" for p in providers] if providers is not None else _list_catalog_files(directory)
    total_protocols = 0
    total_entries = 0
    for filename in files:
        path = directory / filename
        raw = _read_bytes_or_none(path)
        if raw is None:
            raise CliError(f"missing catalog file: {path}")
        doc = _parse_catalog_json(filename, raw)
        provider = filename[:-5]
        provider_entries = 0
        protocol_counts: list[tuple[str, int]] = []
        for group_idx, models in enumerate(doc.values(), start=1):
            count = len(models)
            protocol_counts.append((f"group#{group_idx}", count))
            provider_entries += count
        total_protocols += len(protocol_counts)
        total_entries += provider_entries
        breakdown = ", ".join(f"{label}={count}" for label, count in protocol_counts) if protocol_counts else "(empty)"
        print(f"{provider}: {provider_entries} entries ({len(protocol_counts)} protocols: {breakdown})")
    print(f"total: {len(files)} providers, {total_protocols} protocol groups, {total_entries} entries")


def _print_existing_schema_summary(source: pathlib.Path, files: list[str]) -> None:
    existing = [f[:-5] for f in files if (source / f).is_file()]
    _print_schema_summary(source, existing)


def _require_source(raw_source: str | None) -> pathlib.Path:
    chosen = raw_source if raw_source is not None else os.environ.get(SOURCE_ENV_VAR)
    if not chosen:
        raise CliError(f"--source is required (or set {SOURCE_ENV_VAR})")
    path = pathlib.Path(chosen)
    if not path.is_dir():
        raise CliError(f"source directory does not exist: {path}")
    return path


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Sync or drift-check provider catalog JSON files (no model names are emitted)."
    )
    parser.add_argument(
        "--source",
        default=None,
        help=f"Directory containing upstream <provider>.json catalogs (or set {SOURCE_ENV_VAR}).",
    )
    parser.add_argument(
        "--dest",
        default=DEFAULT_DEST,
        help=f"Destination catalog directory (default: {DEFAULT_DEST}/).",
    )
    parser.add_argument(
        "--providers",
        default=None,
        help="Optional comma-separated list of provider names to include (e.g. anthropic,openai).",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="Verify byte-for-byte parity without writing (exit 0 on match, 1 on drift/missing).",
    )
    parser.add_argument(
        "--schema-summary",
        action="store_true",
        help="Print only provider, protocol, and entry counts (zero model names); does not write.",
    )
    parser.add_argument(
        "--manifest",
        default=None,
        metavar="PATH",
        help=(
            "Write a deterministic sha256sum-compatible manifest of source catalog files while "
            "syncing them into --dest (or read it without writing when paired with --check-manifest)."
        ),
    )
    parser.add_argument(
        "--check-manifest",
        action="store_true",
        help="Verify source catalog JSON files match --manifest byte-for-byte (exit 0 on match, 1 on drift/missing/extra).",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = _build_parser()
    args = parser.parse_args(argv)
    try:
        providers = _parse_providers(args.providers)
        dest = pathlib.Path(args.dest)
        raw_source = args.source if args.source is not None else os.environ.get(SOURCE_ENV_VAR)
        manifest_path = pathlib.Path(args.manifest) if args.manifest is not None else None

        if args.check_manifest:
            if manifest_path is None:
                raise CliError("--check-manifest requires --manifest <path>")
            if args.check:
                raise CliError("--check-manifest cannot be combined with --check")
            source = _require_source(raw_source)
            files = _resolve_files(source, dest, providers, include_dest=False)
            ok = _check_manifest(source, files, manifest_path, providers)
            if args.schema_summary:
                _print_existing_schema_summary(source, files)
            if ok:
                print(f"Manifest OK: {len(files)} files match {manifest_path}")
            return 0 if ok else 1

        if args.schema_summary and not args.check:
            if manifest_path is not None:
                raise CliError(
                    "--manifest cannot be combined with --schema-summary; use --check-manifest"
                )
            target = _require_source(raw_source) if raw_source else (dest if dest.is_dir() else _require_source(None))
            _print_schema_summary(target, providers)
            return 0

        source = _require_source(raw_source)
        if args.check:
            if manifest_path is not None:
                raise CliError("--manifest cannot be combined with --check; use --check-manifest")
            files = _resolve_files(source, dest, providers, include_dest=True)
            ok = _check_catalogs(source, dest, files)
            if args.schema_summary:
                _print_existing_schema_summary(
                    source, _resolve_files(source, dest, providers, include_dest=False)
                )
            return 0 if ok else 1

        files = _resolve_files(source, dest, providers, include_dest=False)
        manifest_entries: list[tuple[str, str]] | None = None
        if manifest_path is not None:
            _validate_manifest_filenames(files)
            manifest_entries = _validate_and_hash_source(source, files)
        _sync_catalogs(source, dest, files)
        if manifest_path is not None and manifest_entries is not None:
            _write_manifest(manifest_path, manifest_entries)
            print(f"Wrote catalog manifest {manifest_path} ({len(manifest_entries)} files)")
        return 0
    except CliError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
