#!/usr/bin/env python3
"""AppImage update-information ELF embedder and zsync 0.6.2 generator/verifier.

Implements two Linux AppImage packaging steps with zero non-stdlib dependencies:
  1. `embed-update-info`: writes a NUL-terminated AppImageUpdate string into the
     `.upd_info` PROGBITS section of an AppImage type2-runtime ELF binary.
  2. `generate` / `verify`: emits and validates standard `zsync 0.6.2` metadata
     (`.zsync`) files compatible with `zsync`, `zsync2`, `AppImageUpdate`, and
     Gear Lever, preferring `hashlib` MD4, then OpenSSL's `libcrypto` `MD4` via
     `ctypes` (self-tested against RFC 1320), falling back to pure-Python MD4.
"""

from __future__ import annotations

import argparse
from collections.abc import Callable
from concurrent.futures import ProcessPoolExecutor
import ctypes
import ctypes.util
from datetime import datetime, timezone
import functools
import hashlib
import itertools
import math
import os
import re
import struct
import sys
import tempfile

ELF_MAGIC = b"\x7fELF"
SHT_PROGBITS = 1
SHN_XINDEX = 0xFFFF

DAYS = ("Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun")
MONTHS = (
    "",
    "Jan",
    "Feb",
    "Mar",
    "Apr",
    "May",
    "Jun",
    "Jul",
    "Aug",
    "Sep",
    "Oct",
    "Nov",
    "Dec",
)
MTIME_RE = re.compile(
    r"^(Mon|Tue|Wed|Thu|Fri|Sat|Sun), (\d{2}) "
    r"(Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec) "
    r"(\d{4}) (\d{2}):(\d{2}):(\d{2}) \+0000$"
)
SHA1_RE = re.compile(r"^[0-9a-f]{40}$")


def _md4_compress(
    a0: int, b0: int, c0: int, d0: int, chunk: bytes | memoryview, off: int
) -> tuple[int, int, int, int]:
    """Single 64-byte RFC 1320 MD4 compression step."""
    x = struct.unpack_from("<16I", chunk, off)
    a, b, c, d = a0, b0, c0, d0
    m = 0xFFFFFFFF

    # Round 1
    for i in (0, 4, 8, 12):
        t = (a + ((b & c) | (~b & d)) + x[i]) & m
        a = ((t << 3) | (t >> 29)) & m
        t = (d + ((a & b) | (~a & c)) + x[i + 1]) & m
        d = ((t << 7) | (t >> 25)) & m
        t = (c + ((d & a) | (~d & b)) + x[i + 2]) & m
        c = ((t << 11) | (t >> 21)) & m
        t = (b + ((c & d) | (~c & a)) + x[i + 3]) & m
        b = ((t << 19) | (t >> 13)) & m

    # Round 2
    for i in (0, 1, 2, 3):
        t = (a + ((b & c) | (b & d) | (c & d)) + x[i] + 0x5A827999) & m
        a = ((t << 3) | (t >> 29)) & m
        t = (d + ((a & b) | (a & c) | (b & c)) + x[i + 4] + 0x5A827999) & m
        d = ((t << 5) | (t >> 27)) & m
        t = (c + ((d & a) | (d & b) | (a & b)) + x[i + 8] + 0x5A827999) & m
        c = ((t << 9) | (t >> 23)) & m
        t = (b + ((c & d) | (c & a) | (d & a)) + x[i + 12] + 0x5A827999) & m
        b = ((t << 13) | (t >> 19)) & m

    # Round 3
    for i in (0, 2, 1, 3):
        t = (a + (b ^ c ^ d) + x[i] + 0x6ED9EBA1) & m
        a = ((t << 3) | (t >> 29)) & m
        t = (d + (a ^ b ^ c) + x[i + 8] + 0x6ED9EBA1) & m
        d = ((t << 9) | (t >> 23)) & m
        t = (c + (d ^ a ^ b) + x[i + 4] + 0x6ED9EBA1) & m
        c = ((t << 11) | (t >> 21)) & m
        t = (b + (c ^ d ^ a) + x[i + 12] + 0x6ED9EBA1) & m
        b = ((t << 15) | (t >> 17)) & m

    return (a0 + a) & m, (b0 + b) & m, (c0 + c) & m, (d0 + d) & m


def md4_digest(data: bytes) -> bytes:
    """Compute a 16-byte RFC 1320 MD4 digest in pure Python."""
    bit_len = len(data) * 8
    pad_len = (56 - (len(data) + 1) % 64) % 64
    padded = data + b"\x80" + (b"\x00" * pad_len) + struct.pack("<Q", bit_len)
    a, b, c, d = 0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476
    view = memoryview(padded)
    for off in range(0, len(padded), 64):
        a, b, c, d = _md4_compress(a, b, c, d, view, off)
    return struct.pack("<4I", a, b, c, d)


def _md4_aligned_block(block: bytes, pad_tail: bytes) -> bytes:
    """Fast RFC 1320 MD4 for a block whose length is a multiple of 64 bytes."""
    a, b, c, d = 0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476
    view = memoryview(block)
    for off in range(0, len(block), 64):
        a, b, c, d = _md4_compress(a, b, c, d, view, off)
    a, b, c, d = _md4_compress(a, b, c, d, pad_tail, 0)
    return struct.pack("<4I", a, b, c, d)


def _has_hashlib_md4() -> bool:
    try:
        return hashlib.new("md4", b"abc").hexdigest() == "a448017aaf21d8525fc10ae87aa6729d"
    except ValueError:
        return False


@functools.lru_cache(maxsize=1)
def _load_libcrypto_md4() -> Callable[[bytes, int, ctypes.Array[ctypes.c_char]], int | None] | None:
    """Load and RFC-1320 self-test OpenSSL's direct `MD4` C symbol on Linux, or return None."""
    if not sys.platform.startswith("linux"):
        return None
    candidates = ["libcrypto.so.3", "libcrypto.so.1.1"]
    try:
        found = ctypes.util.find_library("crypto")
    except (OSError, AttributeError, TypeError):
        found = None
    if found and found not in candidates:
        candidates.append(found)
    nul_block = bytes(0 if i % 11 == 0 else (i * 73 + 19) & 0xFF for i in range(64))
    vectors = (
        (b"", bytes.fromhex("31d6cfe0d16ae931b73c59d7e0c089c0")),
        (b"abc", bytes.fromhex("a448017aaf21d8525fc10ae87aa6729d")),
        (nul_block, _md4_aligned_block(nul_block, b"\x80" + b"\x00" * 55 + struct.pack("<Q", 64 * 8))),
    )
    out = ctypes.create_string_buffer(16)
    for name in candidates:
        try:
            fn = ctypes.CDLL(name).MD4
            fn.argtypes = (ctypes.c_char_p, ctypes.c_size_t, ctypes.c_char_p)
            fn.restype = ctypes.c_void_p
            if all(fn(msg, len(msg), out) and out.raw == expected for msg, expected in vectors):
                return fn
        except (OSError, AttributeError, TypeError):
            continue
    return None


def rsum_block(block: bytes) -> tuple[int, int]:
    """Compute zsync's 16-bit (a, b) rolling checksum over an unsigned byte block.

    Matches zsync 0.6.2 `rcksum_calc_rhash_block`:
      a = sum(c_i) mod 2^16
      b = sum((N - i) * c_i) mod 2^16 = sum(prefix_sums(c)) mod 2^16
    """
    a = sum(block) & 0xFFFF
    b = sum(itertools.accumulate(block)) & 0xFFFF
    return a, b


def pack_block_hashes(
    block: bytes,
    rsum_len: int,
    checksum_len: int,
    pad_tail: bytes,
    use_hashlib_md4: bool = False,
    libcrypto_md4: Callable[[bytes, int, ctypes.Array[ctypes.c_char]], int | None] | None = None,
    md4_buf: ctypes.Array[ctypes.c_char] | None = None,
) -> bytes:
    """Pack a single block's truncated big-endian rsum + truncated MD4 digest."""
    a, b = rsum_block(block)
    rsum_bytes = struct.pack(">HH", a, b)[4 - rsum_len :]
    if use_hashlib_md4:
        digest = hashlib.new("md4", block).digest()
    elif libcrypto_md4 is not None:
        buf = md4_buf if md4_buf is not None else ctypes.create_string_buffer(16)
        digest = buf.raw if libcrypto_md4(block, len(block), buf) else _md4_aligned_block(block, pad_tail)
    else:
        digest = _md4_aligned_block(block, pad_tail)
    return rsum_bytes + digest[:checksum_len]


def _hash_chunk_worker(
    args: tuple[bytes, int, int, int, bytes, bool],
    libcrypto_md4: Callable[[bytes, int, ctypes.Array[ctypes.c_char]], int | None] | None = None,
) -> bytes:
    """Hash a contiguous chunk of `blocksize`-aligned blocks."""
    chunk, blocksize, rsum_len, checksum_len, pad_tail, use_hashlib = args
    md4_buf = ctypes.create_string_buffer(16) if libcrypto_md4 is not None else None
    out = bytearray()
    for off in range(0, len(chunk), blocksize):
        out += pack_block_hashes(
            chunk[off : off + blocksize], rsum_len, checksum_len, pad_tail, use_hashlib, libcrypto_md4, md4_buf
        )
    return bytes(out)


def decide_zsync_params(
    length: int, blocksize: int | None = None
) -> tuple[int, int, int, int]:
    """Match zsync 0.6.2 `make.c` blocksize and `Hash-Lengths` selection."""
    if blocksize is None:
        blocksize = 2048 if length < 100_000_000 else 4096
    if blocksize < 1024 or (blocksize & (blocksize - 1)) != 0:
        raise ValueError(f"Blocksize must be a power of two >= 1024, got {blocksize}")

    if length == 0:
        return blocksize, 1, 2, 3

    seq_matches = 2 if length > blocksize else 1
    log2_len = math.log2(length)
    log2_blk = math.log2(blocksize)
    rsum_len = math.ceil((log2_len + log2_blk - 8.6) / seq_matches / 8.0)
    rsum_len = max(2, min(4, rsum_len))

    # Match zsync 0.6.2 make.c:733-736: second lower bound uses C integer truncation
    # with the 7.9 adjustment so power-of-two sizes (e.g. 8 MiB) do not round up early.
    log2_blocks = math.log2(1 + length // blocksize)
    checksum_len = math.ceil((20.0 + log2_len + log2_blocks) / seq_matches / 8.0)
    min_checksum_len = int((7.9 + (20.0 + log2_blocks)) / 8.0)
    if checksum_len < min_checksum_len:
        checksum_len = min_checksum_len
    checksum_len = max(3, min(16, checksum_len))
    return blocksize, seq_matches, rsum_len, checksum_len


def format_rfc2822_utc(epoch: int) -> str:
    """Format an epoch timestamp as zsync's C-locale RFC 2822 UTC `MTime` string."""
    dt = datetime.fromtimestamp(epoch, tz=timezone.utc)
    return (
        f"{DAYS[dt.weekday()]}, {dt.day:02d} {MONTHS[dt.month]} {dt.year:04d} "
        f"{dt.hour:02d}:{dt.minute:02d}:{dt.second:02d} +0000"
    )


def validate_rfc2822_utc(value: str) -> None:
    """Validate a C-locale RFC 2822 UTC `MTime` header string."""
    match = MTIME_RE.match(value)
    if not match:
        raise ValueError(f"invalid MTime format: {value!r}")
    weekday, day_s, month_s, year_s, hour_s, minute_s, second_s = match.groups()
    dt = datetime(
        int(year_s),
        MONTHS.index(month_s),
        int(day_s),
        int(hour_s),
        int(minute_s),
        int(second_s),
        tzinfo=timezone.utc,
    )
    if DAYS[dt.weekday()] != weekday:
        raise ValueError(f"MTime weekday mismatch: {value!r}")


def find_elf_section(data: bytes, target_name: str) -> tuple[int, int, int]:
    """Locate an ELF section by name and return `(sh_type, sh_offset, sh_size)`."""
    if len(data) < 64 or data[:4] != ELF_MAGIC:
        raise ValueError("Not a valid ELF binary")
    ei_class = data[4]
    ei_data = data[5]
    if ei_data == 1:
        endian = "<"
    elif ei_data == 2:
        endian = ">"
    else:
        raise ValueError(f"Unsupported ELF endianness: {ei_data}")

    if ei_class == 2:
        e_shoff = struct.unpack_from(endian + "Q", data, 40)[0]
        e_shentsize, e_shnum, e_shstrndx = struct.unpack_from(endian + "HHH", data, 58)
        sh_fmt = endian + "IIQQQQII"
        min_shentsize = 64
    elif ei_class == 1:
        e_shoff = struct.unpack_from(endian + "I", data, 32)[0]
        e_shentsize, e_shnum, e_shstrndx = struct.unpack_from(endian + "HHH", data, 46)
        sh_fmt = endian + "IIIIIIII"
        min_shentsize = 40
    else:
        raise ValueError(f"Unsupported ELF class: {ei_class}")

    if e_shoff == 0 or e_shentsize < min_shentsize:
        raise ValueError("ELF binary has no section header table")

    def read_shdr(index: int) -> tuple[int, int, int, int, int, int, int, int]:
        off = e_shoff + index * e_shentsize
        if off + struct.calcsize(sh_fmt) > len(data):
            raise ValueError(f"ELF section header {index} extends past EOF")
        return struct.unpack_from(sh_fmt, data, off)

    if e_shnum == 0:
        e_shnum = read_shdr(0)[5]
    if e_shstrndx == SHN_XINDEX:
        e_shstrndx = read_shdr(0)[6]
    if e_shnum == 0 or e_shstrndx >= e_shnum:
        raise ValueError(f"Invalid ELF section table (shnum={e_shnum}, shstrndx={e_shstrndx})")

    _, _, _, _, shstr_off, shstr_size, _, _ = read_shdr(e_shstrndx)
    if shstr_off + shstr_size > len(data):
        raise ValueError("ELF section string table extends past EOF")
    shstrtab = data[shstr_off : shstr_off + shstr_size]

    target_bytes = target_name.encode("ascii")
    for idx in range(e_shnum):
        sh_name, sh_type, _, _, sh_offset, sh_size, _, _ = read_shdr(idx)
        if sh_name >= len(shstrtab):
            continue
        nul = shstrtab.find(b"\x00", sh_name)
        name = shstrtab[sh_name:] if nul == -1 else shstrtab[sh_name:nul]
        if name == target_bytes:
            return sh_type, sh_offset, sh_size

    raise ValueError(f"ELF binary has no {target_name} section")


def embed_update_info(elf_path: str, update_info: str) -> tuple[int, int]:
    """Write a NUL-terminated AppImage update-info string into `.upd_info`."""
    if not update_info:
        raise ValueError("Update information string must not be empty")
    if any(ch in update_info for ch in ("\x00", "\r", "\n")):
        raise ValueError("Update information string must not contain NUL or newline characters")
    payload = update_info.encode("utf-8")

    with open(elf_path, "r+b") as f:
        data = f.read()
        sh_type, sh_offset, sh_size = find_elf_section(data, ".upd_info")
        if sh_type != SHT_PROGBITS:
            raise ValueError(f".upd_info has unexpected ELF section type {sh_type}")
        if sh_offset + sh_size > len(data):
            raise ValueError(".upd_info section extends past EOF")
        if len(payload) + 1 > sh_size:
            raise ValueError(
                f"Update info ({len(payload)} bytes + NUL) exceeds .upd_info capacity ({sh_size} bytes)"
            )
        padded = payload + (b"\x00" * (sh_size - len(payload)))
        f.seek(sh_offset)
        f.write(padded)
        f.flush()
        f.seek(sh_offset)
        verify_buf = f.read(sh_size)

    nul = verify_buf.find(b"\x00")
    if nul == -1 or verify_buf[:nul] != payload:
        raise RuntimeError("Read-back verification of .upd_info failed")
    return sh_offset, sh_size


def generate_zsync(
    input_path: str,
    output_path: str,
    url: str,
    blocksize: int | None = None,
    filename: str | None = None,
    mtime: int | None = None,
) -> None:
    """Generate a zsync 0.6.2 metadata file for `input_path`."""
    if not url or any(ch in url for ch in ("\r", "\n")):
        raise ValueError("URL must be a non-empty single-line string")
    stat = os.stat(input_path)
    length = stat.st_size
    fname = filename if filename is not None else os.path.basename(input_path)
    if any(ch in fname for ch in ("\r", "\n")):
        raise ValueError("Filename must be a single-line string")
    file_mtime = int(stat.st_mtime) if mtime is None else mtime

    blocksize, seq_matches, rsum_len, checksum_len = decide_zsync_params(length, blocksize)
    pad_tail = b"\x80" + (b"\x00" * 55) + struct.pack("<Q", blocksize * 8)
    use_hashlib = _has_hashlib_md4()
    libcrypto_md4 = None if use_hashlib else _load_libcrypto_md4()

    sha1 = hashlib.sha1()
    chunks_per_task = max(1, (4 * 1024 * 1024) // blocksize)
    chunk_bytes = chunks_per_task * blocksize
    workers = min(os.cpu_count() or 1, 8)
    use_pool = (not use_hashlib) and libcrypto_md4 is None and workers > 1 and length >= chunk_bytes

    def iter_aligned_chunks(fh):
        while True:
            buf = fh.read(chunk_bytes)
            if not buf:
                break
            sha1.update(buf)
            rem = len(buf) % blocksize
            if rem:
                buf += b"\x00" * (blocksize - rem)
            yield buf

    hash_parts: list[bytes] = []
    with open(input_path, "rb") as fh:
        if use_pool:
            try:
                with ProcessPoolExecutor(max_workers=workers) as pool:
                    pending = []
                    for chunk in iter_aligned_chunks(fh):
                        pending.append(
                            pool.submit(
                                _hash_chunk_worker,
                                (chunk, blocksize, rsum_len, checksum_len, pad_tail, False),
                            )
                        )
                        if len(pending) >= workers * 2:
                            hash_parts.append(pending.pop(0).result())
                    for fut in pending:
                        hash_parts.append(fut.result())
            except (OSError, PermissionError):
                # Fall back to single-process hashing if process spawning is blocked.
                sha1 = hashlib.sha1()
                hash_parts = []
                fh.seek(0)
                for chunk in iter_aligned_chunks(fh):
                    hash_parts.append(
                        _hash_chunk_worker(
                            (chunk, blocksize, rsum_len, checksum_len, pad_tail, False)
                        )
                    )
        else:
            for chunk in iter_aligned_chunks(fh):
                args = (chunk, blocksize, rsum_len, checksum_len, pad_tail, use_hashlib)
                hash_parts.append(_hash_chunk_worker(args, libcrypto_md4))

    headers = (
        f"zsync: 0.6.2\n"
        f"Filename: {fname}\n"
        f"MTime: {format_rfc2822_utc(file_mtime)}\n"
        f"Blocksize: {blocksize}\n"
        f"Length: {length}\n"
        f"Hash-Lengths: {seq_matches},{rsum_len},{checksum_len}\n"
        f"URL: {url}\n"
        f"SHA-1: {sha1.hexdigest()}\n"
        f"\n"
    ).encode("utf-8")

    out_dir = os.path.dirname(os.path.abspath(output_path))
    os.makedirs(out_dir, exist_ok=True)
    fd, tmp_path = tempfile.mkstemp(prefix=".zsync.", dir=out_dir)
    try:
        with os.fdopen(fd, "wb") as out:
            out.write(headers)
            for part in hash_parts:
                out.write(part)
        os.chmod(tmp_path, 0o644)
        os.replace(tmp_path, output_path)
    except BaseException:
        try:
            os.unlink(tmp_path)
        except OSError:
            pass
        raise


def verify_zsync(input_path: str, zsync_path: str) -> None:
    """Validate a `.zsync` file against its target file (headers, SHA-1, and block hashes)."""
    with open(zsync_path, "rb") as f:
        raw = f.read()

    sep = raw.find(b"\n\n")
    if sep == -1:
        raise ValueError(f"{zsync_path}: missing blank line separating headers from checksums")
    header_text = raw[:sep].decode("utf-8")
    payload = raw[sep + 2 :]

    headers: dict[str, str] = {}
    for line in header_text.splitlines():
        if ": " not in line:
            raise ValueError(f"{zsync_path}: malformed header line: {line!r}")
        key, value = line.split(": ", 1)
        headers[key] = value

    for req in (
        "zsync",
        "Filename",
        "MTime",
        "Blocksize",
        "Length",
        "Hash-Lengths",
        "URL",
        "SHA-1",
    ):
        if req not in headers or not headers[req]:
            raise ValueError(f"{zsync_path}: missing required header {req!r}")

    if headers["zsync"] != "0.6.2":
        raise ValueError(
            f"{zsync_path}: unsupported zsync version {headers['zsync']!r} (expected '0.6.2')"
        )
    try:
        validate_rfc2822_utc(headers["MTime"])
    except ValueError as exc:
        raise ValueError(f"{zsync_path}: {exc}") from exc

    if not SHA1_RE.match(headers["SHA-1"]):
        raise ValueError(f"{zsync_path}: invalid SHA-1 header {headers['SHA-1']!r}")

    expected_name = os.path.basename(input_path)
    if headers["Filename"] != expected_name:
        raise ValueError(
            f"{zsync_path}: Filename {headers['Filename']!r} != {expected_name!r}"
        )
    if headers["URL"] != expected_name:
        raise ValueError(f"{zsync_path}: URL {headers['URL']!r} != {expected_name!r}")

    blocksize = int(headers["Blocksize"])
    if blocksize < 1024 or (blocksize & (blocksize - 1)) != 0:
        raise ValueError(f"{zsync_path}: invalid Blocksize {blocksize}")

    length = int(headers["Length"])
    actual_length = os.path.getsize(input_path)
    if length != actual_length:
        raise ValueError(f"{zsync_path}: Length {length} != actual size {actual_length}")

    parts = headers["Hash-Lengths"].split(",")
    if len(parts) != 3:
        raise ValueError(f"{zsync_path}: invalid Hash-Lengths {headers['Hash-Lengths']!r}")
    seq_matches, rsum_len, checksum_len = (int(p) for p in parts)
    if not (1 <= seq_matches <= 2 and 1 <= rsum_len <= 4 and 3 <= checksum_len <= 16):
        raise ValueError(f"{zsync_path}: out-of-range Hash-Lengths {headers['Hash-Lengths']!r}")

    num_blocks = (length + blocksize - 1) // blocksize
    stride = rsum_len + checksum_len
    expected_payload_len = num_blocks * stride
    if len(payload) != expected_payload_len:
        raise ValueError(
            f"{zsync_path}: checksum payload is {len(payload)} bytes, expected {expected_payload_len}"
        )

    pad_tail = b"\x80" + (b"\x00" * 55) + struct.pack("<Q", blocksize * 8)
    use_hashlib = _has_hashlib_md4()
    libcrypto_md4 = None if use_hashlib else _load_libcrypto_md4()
    chunks_per_task = max(1, (4 * 1024 * 1024) // blocksize)
    chunk_bytes = chunks_per_task * blocksize
    workers = min(os.cpu_count() or 1, 8)
    use_pool = (not use_hashlib) and libcrypto_md4 is None and workers > 1 and length >= chunk_bytes
    payload_view = memoryview(payload)

    def check_chunk_result(block_base: int, expected_chunk: bytes) -> None:
        start = block_base * stride
        end = start + len(expected_chunk)
        if payload_view[start:end] != expected_chunk:
            blocks_in_chunk = len(expected_chunk) // stride
            for rel in range(blocks_in_chunk):
                e_off = rel * stride
                actual_entry = bytes(payload_view[start + e_off : start + e_off + stride])
                expected_entry = expected_chunk[e_off : e_off + stride]
                if actual_entry != expected_entry:
                    raise ValueError(
                        f"{zsync_path}: block {block_base + rel} hash mismatch "
                        f"({actual_entry.hex()} != {expected_entry.hex()})"
                    )

    sha1 = hashlib.sha1()

    def iter_aligned_chunks(fh):
        block_base = 0
        while True:
            buf = fh.read(chunk_bytes)
            if not buf:
                break
            sha1.update(buf)
            rem = len(buf) % blocksize
            if rem:
                buf += b"\x00" * (blocksize - rem)
            yield block_base, buf
            block_base += len(buf) // blocksize

    with open(input_path, "rb") as fh:
        if use_pool:
            try:
                with ProcessPoolExecutor(max_workers=workers) as pool:
                    pending = []
                    for block_base, chunk in iter_aligned_chunks(fh):
                        pending.append(
                            (
                                block_base,
                                pool.submit(
                                    _hash_chunk_worker,
                                    (chunk, blocksize, rsum_len, checksum_len, pad_tail, False),
                                ),
                            )
                        )
                        if len(pending) >= workers * 2:
                            base, fut = pending.pop(0)
                            check_chunk_result(base, fut.result())
                    for base, fut in pending:
                        check_chunk_result(base, fut.result())
            except (OSError, PermissionError):
                sha1 = hashlib.sha1()
                fh.seek(0)
                for block_base, chunk in iter_aligned_chunks(fh):
                    expected_chunk = _hash_chunk_worker(
                        (chunk, blocksize, rsum_len, checksum_len, pad_tail, False)
                    )
                    check_chunk_result(block_base, expected_chunk)
        else:
            for block_base, chunk in iter_aligned_chunks(fh):
                args = (chunk, blocksize, rsum_len, checksum_len, pad_tail, use_hashlib)
                expected_chunk = _hash_chunk_worker(args, libcrypto_md4)
                check_chunk_result(block_base, expected_chunk)

    if sha1.hexdigest() != headers["SHA-1"]:
        raise ValueError(
            f"{zsync_path}: SHA-1 {headers['SHA-1']} != actual {sha1.hexdigest()}"
        )


def _build_synthetic_elf64(upd_info_size: int) -> bytes:
    """Create a minimal valid 64-bit little-endian ELF containing `.upd_info`."""
    shstrtab = b"\x00.shstrtab\x00.upd_info\x00"
    ehdr_size = 64
    shstr_off = ehdr_size
    upd_off = shstr_off + len(shstrtab)
    shoff = upd_off + upd_info_size

    ehdr = bytearray(ehdr_size)
    ehdr[0:4] = ELF_MAGIC
    ehdr[4] = 2  # ELFCLASS64
    ehdr[5] = 1  # ELFDATA2LSB
    ehdr[6] = 1  # EV_CURRENT
    struct.pack_into("<Q", ehdr, 40, shoff)
    struct.pack_into("<HHH", ehdr, 58, 64, 3, 1)

    sh_null = b"\x00" * 64
    sh_str = struct.pack("<IIQQQQIIQQ", 1, 3, 0, 0, shstr_off, len(shstrtab), 0, 0, 1, 0)
    sh_upd = struct.pack(
        "<IIQQQQIIQQ", 11, SHT_PROGBITS, 3, 0, upd_off, upd_info_size, 0, 0, 1, 0
    )
    return bytes(ehdr) + shstrtab + (b"\xaa" * upd_info_size) + sh_null + sh_str + sh_upd


def self_test() -> None:
    """Verify RFC 1320 MD4 vectors, zsync rolling math, ELF patching, and zsync round-trips."""
    # 1. RFC 1320 MD4 test vectors
    vectors = [
        (b"", "31d6cfe0d16ae931b73c59d7e0c089c0"),
        (b"a", "bde52cb31de33e46245e05fbdbd6fb24"),
        (b"abc", "a448017aaf21d8525fc10ae87aa6729d"),
        (b"message digest", "d9130a8164549fe818874806e1c7014b"),
        (b"abcdefghijklmnopqrstuvwxyz", "d79e1c308aa5bbcdeea8ed63df412da9"),
        (
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
            "043f8582f241db351ce627e153e7f0e4",
        ),
        (b"1234567890" * 8, "e33b4ddc9c38f2199c3e7b164fcc0536"),
    ]
    for msg, expected_hex in vectors:
        got = md4_digest(msg).hex()
        assert got == expected_hex, f"MD4 vector failed for {msg!r}: {got} != {expected_hex}"

    # Verify fast aligned-block MD4 matches general md4_digest
    sample_block = bytes((i * 73 + 19) & 0xFF for i in range(4096))
    pad_tail = b"\x80" + (b"\x00" * 55) + struct.pack("<Q", 4096 * 8)
    assert _md4_aligned_block(sample_block, pad_tail) == md4_digest(sample_block)
    if (lc_md4 := _load_libcrypto_md4()) is not None:
        buf = ctypes.create_string_buffer(16)
        assert all(lc_md4(m, len(m), buf) and buf.raw.hex() == h for m, h in vectors)
        assert pack_block_hashes(sample_block, 2, 5, pad_tail, False, lc_md4, buf) == pack_block_hashes(
            sample_block, 2, 5, pad_tail
        )

    # 2. Verify zsync rolling checksum UPDATE_RSUM invariant across sliding windows
    bshift = 11
    bsize = 1 << bshift
    stream = bytes((i * 131 + 0x7F) & 0xFF for i in range(bsize + 32))
    a, b = rsum_block(stream[:bsize])
    for step in range(32):
        oldc = stream[step]
        newc = stream[step + bsize]
        a = (a + newc - oldc) & 0xFFFF
        b = (b + a - (oldc << bshift)) & 0xFFFF
        expected_a, expected_b = rsum_block(stream[step + 1 : step + 1 + bsize])
        assert (a, b) == (expected_a, expected_b), f"rolling rsum mismatch at step {step}"

    # 3. Verify zsync 0.6.2 parameter sizing (including 8 MiB power-of-two boundary = 2,2,4)
    assert decide_zsync_params(197_800_000) == (4096, 2, 2, 5)
    assert decide_zsync_params(50_000_000) == (2048, 2, 2, 5)
    assert decide_zsync_params(8 * 1024 * 1024) == (2048, 2, 2, 4)
    assert decide_zsync_params(100) == (2048, 1, 2, 4)

    # 4. Verify ELF64 .upd_info embedding, zero-padding, and bounds checking
    with tempfile.TemporaryDirectory() as tmp:
        elf_path = os.path.join(tmp, "runtime")
        with open(elf_path, "wb") as f:
            f.write(_build_synthetic_elf64(128))
        info = "gh-releases-zsync|anomalyco|opencode-rune|latest|OpenCode-Rune-*-linux-x64.AppImage.zsync"
        off, size = embed_update_info(elf_path, info)
        assert size == 128
        with open(elf_path, "rb") as f:
            f.seek(off)
            raw_sec = f.read(size)
        assert raw_sec == info.encode("utf-8") + b"\x00" * (size - len(info))

        # Exact-fit overflow (128 bytes has no room for trailing NUL) must fail
        try:
            embed_update_info(elf_path, "x" * 128)
            raise AssertionError("Expected ValueError on .upd_info overflow")
        except ValueError:
            pass

        # 5. Verify generate + verify round-trips across edge-case file sizes
        for label, payload in (
            ("empty.AppImage", b""),
            ("small.AppImage", b"hello zsync" * 13),
            ("exact.AppImage", bytes(range(256)) * 8),
            ("multi.AppImage", bytes((i * 37) & 0xFF for i in range(2048 * 20 + 777))),
        ):
            in_path = os.path.join(tmp, label)
            out_path = in_path + ".zsync"
            with open(in_path, "wb") as f:
                f.write(payload)
            generate_zsync(in_path, out_path, url=label)
            verify_zsync(in_path, out_path)

        # 6. Verify strict rejection of bad zsync version, bad MTime, and interior block corruption
        multi_in = os.path.join(tmp, "multi.AppImage")
        multi_zs = multi_in + ".zsync"
        good_raw = open(multi_zs, "rb").read()
        sep = good_raw.index(b"\n\n")

        for desc, mutated in (
            ("wrong zsync version", good_raw.replace(b"zsync: 0.6.2\n", b"zsync: 0.6.1\n", 1)),
            ("malformed MTime", re.sub(rb"MTime: [^\n]+\n", b"MTime: 2026-12-13\n", good_raw, count=1)),
            ("wrong MTime weekday", re.sub(rb"MTime: [^\n]+\n", b"MTime: Mon, 13 Dec 2026 00:00:00 +0000\n", good_raw, count=1)),
            (
                "interior block 7 corruption",
                good_raw[: sep + 2 + 7 * 6]
                + bytes([good_raw[sep + 2 + 7 * 6] ^ 0xFF])
                + good_raw[sep + 2 + 7 * 6 + 1 :],
            ),
        ):
            bad_zs = os.path.join(tmp, "bad.zsync")
            with open(bad_zs, "wb") as f:
                f.write(mutated)
            try:
                verify_zsync(multi_in, bad_zs)
                raise AssertionError(f"Expected verify_zsync to reject {desc}")
            except ValueError:
                pass

    print("make-zsync self-test: ok (RFC 1320 MD4, rsum rolling, ELF .upd_info, zsync round-trip)")


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_embed = sub.add_parser("embed-update-info", help="Embed AppImage update info into ELF .upd_info")
    p_embed.add_argument("runtime", help="Path to AppImage runtime ELF binary")
    p_embed.add_argument("update_info", help="AppImageUpdate string to embed")

    p_gen = sub.add_parser("generate", help="Generate a zsync 0.6.2 file")
    p_gen.add_argument("input", help="Path to target file")
    p_gen.add_argument("-u", "--url", required=True, help="Relative or absolute target URL")
    p_gen.add_argument("-o", "--output", required=True, help="Output .zsync file path")
    p_gen.add_argument("-b", "--blocksize", type=int, default=None, help="Block size (power of 2 >= 1024)")
    p_gen.add_argument("--filename", default=None, help="Override Filename header")
    p_gen.add_argument("--mtime", type=int, default=None, help="Override MTime epoch seconds")

    p_ver = sub.add_parser("verify", help="Verify a .zsync file against its target file")
    p_ver.add_argument("input", help="Path to target file")
    p_ver.add_argument("zsync", help="Path to .zsync file")

    sub.add_parser("self-test", help="Run built-in unit checks")

    args = parser.parse_args(argv)
    if args.cmd == "embed-update-info":
        embed_update_info(args.runtime, args.update_info)
    elif args.cmd == "generate":
        generate_zsync(
            args.input,
            args.output,
            url=args.url,
            blocksize=args.blocksize,
            filename=args.filename,
            mtime=args.mtime,
        )
    elif args.cmd == "verify":
        verify_zsync(args.input, args.zsync)
    elif args.cmd == "self-test":
        self_test()
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
