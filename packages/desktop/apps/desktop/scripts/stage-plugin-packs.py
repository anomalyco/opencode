#!/usr/bin/env python3
"""Verify staged built-in plugin `.psbcpack` archives against `index.json` and copy them into a bundle."""

import json
import os
import re
import struct
import sys

PSBP_MAGIC = b"PSBP"
PSBP_VERSION = 1
MAX_PLUGIN_PACK_BYTES = 4 * 1024 * 1024
MAX_PACK_ENTRIES = 1024
FNV1A_64_OFFSET = 0xCBF29CE484222325
FNV1A_64_PRIME = 0x0100000001B3
MASK_64 = 0xFFFFFFFFFFFFFFFF
ID_RE = re.compile(r"^[a-z][a-z0-9-]{0,63}$")
HASH_RE = re.compile(r"^[0-9a-f]{16}$")


def fail(msg: str) -> None:
    print(f"plugin-packs staging failed: {msg}", file=sys.stderr)
    sys.exit(1)


def fnv1a_64_hex(data: bytes) -> str:
    h = FNV1A_64_OFFSET
    for b in data:
        h = ((h ^ b) * FNV1A_64_PRIME) & MASK_64
    return f"{h:016x}"


def validate_pack(name: str, data: bytes, expected_hash: str) -> None:
    if len(data) < 12 or len(data) > MAX_PLUGIN_PACK_BYTES:
        fail(f"{name}: size {len(data)} out of bounds (12..={MAX_PLUGIN_PACK_BYTES})")
    actual = fnv1a_64_hex(data)
    if actual != expected_hash:
        fail(f"{name}: FNV-1a-64 mismatch (expected {expected_hash}, got {actual})")
    if data[:4] != PSBP_MAGIC:
        fail(f"{name}: bad header magic {data[:4]!r}")
    version, count = struct.unpack_from("<II", data, 4)
    if version != PSBP_VERSION:
        fail(f"{name}: unsupported version {version}")
    if count > MAX_PACK_ENTRIES:
        fail(f"{name}: module count {count} exceeds {MAX_PACK_ENTRIES}")
    pos = 12
    for _ in range(count):
        if pos + 4 > len(data):
            fail(f"{name}: truncated module path length")
        (path_len,) = struct.unpack_from("<I", data, pos)
        pos += 4
        if pos + path_len > len(data):
            fail(f"{name}: truncated module path")
        try:
            rel = data[pos : pos + path_len].decode("utf-8")
        except UnicodeDecodeError:
            fail(f"{name}: module path is not valid UTF-8")
        if not rel or rel.startswith("/") or "\\" in rel or "\0" in rel or ".." in rel:
            fail(f"{name}: invalid module path {rel!r}")
        pos += path_len
        if pos + 4 > len(data):
            fail(f"{name}: truncated module bytecode length")
        (psbc_len,) = struct.unpack_from("<I", data, pos)
        pos += 4
        if pos + psbc_len > len(data):
            fail(f"{name}: truncated module bytecode")
        pos += psbc_len
    if pos != len(data):
        fail(f"{name}: {len(data) - pos} unexpected trailing byte(s)")


def main() -> None:
    if len(sys.argv) != 3:
        fail(f"usage: {sys.argv[0]} SRC_DIR DST_DIR")
    src, dst = sys.argv[1], sys.argv[2]
    if not os.path.isdir(src) or os.path.islink(src):
        fail(f"missing staging directory {src}")
    index_path = os.path.join(src, "index.json")
    if not os.path.isfile(index_path) or os.path.islink(index_path):
        fail(f"missing manifest {index_path}")
    try:
        with open(index_path, "r", encoding="utf-8") as f:
            index = json.load(f)
    except (OSError, ValueError) as exc:
        fail(f"could not read {index_path}: {exc}")
    if not isinstance(index, list) or not index:
        fail(f"{index_path} must be a non-empty array")

    seen_ids = set()
    verified = {}
    for entry in index:
        if not isinstance(entry, dict):
            fail("malformed index.json entry")
        pid = entry.get("id")
        digest = entry.get("hash")
        filename = entry.get("file")
        if not (isinstance(pid, str) and isinstance(digest, str) and isinstance(filename, str)):
            fail(f"malformed index.json entry: {entry!r}")
        if not ID_RE.fullmatch(pid):
            fail(f"invalid plugin id {pid!r}")
        if not HASH_RE.fullmatch(digest):
            fail(f"invalid digest for {pid!r}: {digest!r}")
        if filename != f"{pid}.psbcpack":
            fail(f"unexpected file name for {pid!r}: {filename!r}")
        if pid in seen_ids:
            fail(f"duplicate plugin id {pid!r}")
        seen_ids.add(pid)
        pack_path = os.path.join(src, filename)
        if not os.path.isfile(pack_path) or os.path.islink(pack_path):
            fail(f"missing pack file {pack_path}")
        size = os.path.getsize(pack_path)
        if size < 12 or size > MAX_PLUGIN_PACK_BYTES:
            fail(f"{filename}: size {size} out of bounds (12..={MAX_PLUGIN_PACK_BYTES})")
        try:
            with open(pack_path, "rb") as f:
                data = f.read()
        except OSError as exc:
            fail(f"could not read {pack_path}: {exc}")
        validate_pack(filename, data, digest)
        verified[filename] = data

    expected = set(verified.keys()) | {"index.json"}
    actual_entries = set(os.listdir(src))
    extras = sorted(actual_entries - expected)
    if extras:
        fail(f"unexpected file(s) in {src}: {', '.join(extras)}")

    os.makedirs(dst, exist_ok=True)
    for filename in sorted(verified.keys()):
        out_path = os.path.join(dst, filename)
        with open(out_path, "wb") as f:
            f.write(verified[filename])
        os.chmod(out_path, 0o644)

    copied = sorted(os.listdir(dst))
    if copied != sorted(verified.keys()):
        fail(f"copied pack mismatch in {dst}: expected {len(verified)}, found {len(copied)}")


if __name__ == "__main__":
    main()
