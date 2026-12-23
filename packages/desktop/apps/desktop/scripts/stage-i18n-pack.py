#!/usr/bin/env python3
"""Pack externalized `<id>.{txt,spans}` locale blobs into a single deterministic `locales.pack`."""

from __future__ import annotations

import os
import re
import struct
import sys
import zlib
from concurrent.futures import ThreadPoolExecutor

MAGIC = b"OCIP"
VERSION = 1
HEADER_FMT = "<4sHHI"
HEADER_LEN = struct.calcsize(HEADER_FMT)
SPAN_FMT = "<IIII"
SPAN_LEN = struct.calcsize(SPAN_FMT)
MAX_COUNT = 0xFFFF
MAX_INDEX_BYTES = 64 * 1024
MAX_PAYLOAD_BYTES = 8 * 1024 * 1024
ID_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}$")


def fail(msg: str) -> None:
    print(f"i18n pack staging failed: {msg}", file=sys.stderr)
    sys.exit(1)


def deflate_raw(data: bytes) -> bytes:
    comp = zlib.compressobj(level=9, method=zlib.DEFLATED, wbits=-15)
    out = comp.compress(data) + comp.flush()
    if zlib.decompress(out, wbits=-15) != data:
        fail("raw-DEFLATE round-trip verification failed")
    return out


def collect_locales(src: str) -> dict[str, list[str | None]]:
    locales: dict[str, list[str | None]] = {}
    for name in sorted(os.listdir(src)):
        path = os.path.join(src, name)
        if not os.path.isfile(path) or os.path.islink(path):
            fail(f"unexpected entry in {src}: {name}")
        if name.endswith(".txt"):
            locale_id, slot = name[:-4], 0
        elif name.endswith(".spans"):
            locale_id, slot = name[:-6], 1
        else:
            fail(f"unexpected file in {src}: {name}")
        if not ID_RE.fullmatch(locale_id):
            fail(f"invalid locale id {locale_id!r}")
        pair = locales.setdefault(locale_id, [None, None])
        pair[slot] = path
    if not locales:
        fail(f"no language files in {src}")
    if len(locales) > MAX_COUNT:
        fail(f"locale count {len(locales)} exceeds {MAX_COUNT}")
    for locale_id, (txt_path, spans_path) in locales.items():
        if txt_path is None or spans_path is None:
            fail(f"incomplete locale pair for {locale_id!r}")
    return locales


def compress_locale(entry: tuple[str, str, str]) -> tuple[bytes, bytes, bytes]:
    locale_id, txt_path, spans_path = entry
    with open(txt_path, "rb") as f:
        txt_comp = deflate_raw(f.read())
    with open(spans_path, "rb") as f:
        spans_comp = deflate_raw(f.read())
    return locale_id.encode("utf-8"), txt_comp, spans_comp


def build_pack(src: str) -> bytes:
    locales = collect_locales(src)
    entries: list[tuple[str, str, str]] = []
    for locale_id in sorted(locales.keys(), key=lambda s: s.encode("utf-8")):
        txt_path, spans_path = locales[locale_id]
        assert txt_path is not None and spans_path is not None
        entries.append((locale_id, txt_path, spans_path))
    max_workers = min(8, max(1, os.cpu_count() or 1))
    if len(entries) <= 1 or max_workers == 1:
        items = [compress_locale(entry) for entry in entries]
    else:
        with ThreadPoolExecutor(max_workers=max_workers) as executor:
            items = list(executor.map(compress_locale, entries))
    for id_b, txt_comp, spans_comp in items:
        locale_id = id_b.decode("utf-8")
        for label, blob in (("txt", txt_comp), ("spans", spans_comp)):
            if not (1 <= len(blob) <= MAX_PAYLOAD_BYTES):
                fail(f"{locale_id}.{label}: compressed size {len(blob)} out of bounds")

    index_len = sum(1 + len(id_b) + SPAN_LEN for id_b, _, _ in items)
    if index_len > MAX_INDEX_BYTES:
        fail(f"index size {index_len} exceeds {MAX_INDEX_BYTES}")

    offset = HEADER_LEN + index_len
    index_parts: list[bytes] = []
    data_parts: list[bytes] = []
    for id_b, txt_comp, spans_comp in items:
        txt_off = offset
        offset += len(txt_comp)
        spans_off = offset
        offset += len(spans_comp)
        if offset > 0xFFFFFFFF:
            fail("packed locale archive exceeds u32 offset limit")
        index_parts.append(struct.pack("<B", len(id_b)))
        index_parts.append(id_b)
        index_parts.append(struct.pack(SPAN_FMT, txt_off, len(txt_comp), spans_off, len(spans_comp)))
        data_parts.append(txt_comp)
        data_parts.append(spans_comp)

    header = struct.pack(HEADER_FMT, MAGIC, VERSION, len(items), index_len)
    return b"".join([header, *index_parts, *data_parts])


def main() -> None:
    if len(sys.argv) != 3:
        fail(f"usage: {sys.argv[0]} SRC_DIR OUT_PACK")
    src, out_path = sys.argv[1], sys.argv[2]
    if not os.path.isdir(src) or os.path.islink(src):
        fail(f"missing staging directory {src}")
    if os.path.isdir(out_path) or os.path.islink(out_path):
        fail(f"invalid output path {out_path}")
    try:
        blob = build_pack(src)
        os.makedirs(os.path.dirname(out_path) or ".", exist_ok=True)
        tmp_path = f"{out_path}.{os.getpid()}.tmp"
        try:
            with open(tmp_path, "wb") as f:
                f.write(blob)
            os.chmod(tmp_path, 0o644)
            os.replace(tmp_path, out_path)
        except BaseException:
            if os.path.exists(tmp_path):
                os.unlink(tmp_path)
            raise
    except OSError as exc:
        fail(str(exc))


if __name__ == "__main__":
    main()
