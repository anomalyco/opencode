#!/usr/bin/env python3
"""Privileged header verifier for ocpatch-v1 delta patches inside publish-desktop.

Reads patches-manifest.json and each .ocpatch binary header from the unprivileged
generate-deltas artifacts, and proves that every entry's path, size, SHA-256,
directory set, macOS/Linux executable bit, and symlink target matches the corresponding
signed release archive (.tar.zst, .zip, or single-file .AppImage as update.AppImage)
1-to-1, and that to_sha256 equals the signed archive's SHA-256.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import stat
import struct
import subprocess
import sys
import tarfile
import zipfile

MAGIC = b"OCPTCH01"
FORMAT_NAME = "ocpatch-v1"
MAX_MANIFEST_BYTES = 4 * 1024 * 1024
MAX_PATCHES_PER_TARGET = 16
ALLOWED_ENTRY_KEYS = frozenset({"from_sha256", "from_version", "format", "file", "size", "sha256"})
PLATFORM_RE = re.compile(r"^(macos-(arm64|x64)|windows-(x64|arm64)|linux-(x64|arm64))\Z")
SHA256_RE = re.compile(r"^[0-9a-f]{64}\Z")
SEMVER_RE = re.compile(
    r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-(((0|[1-9][0-9]*)|[0-9]*[a-zA-Z-][0-9a-zA-Z-]*)(\.((0|[1-9][0-9]*)|[0-9]*[a-zA-Z-][0-9a-zA-Z-]*))*))?\Z"
)
PATCH_NAME_RE = re.compile(
    r"^opencode-desktop-[0-9A-Za-z.+-]+-(macos-(arm64|x64)|windows-(x64|arm64)|linux-(x64|arm64))(-(zst|appimage))?\.ocpatch\Z"
)


def fail(msg: str) -> None:
    print(f"verify-deltas: ERROR: {msg}", file=sys.stderr)
    sys.exit(1)


def sha256_file(path: str) -> tuple[int, str]:
    h = hashlib.sha256()
    total = 0
    with open(path, "rb") as f:
        while True:
            chunk = f.read(65536)
            if not chunk:
                break
            h.update(chunk)
            total += len(chunk)
    return total, h.hexdigest()


def record_ancestors(rel: str, signed_dirs: set[str]) -> None:
    parent = rel.rsplit("/", 1)[0] if "/" in rel else ""
    while parent:
        signed_dirs.add(parent)
        parent = parent.rsplit("/", 1)[0] if "/" in parent else ""


def inspect_signed_zip(
    target: str, zip_path: str
) -> tuple[str, dict[str, tuple[str, int, str, bool]], set[str]]:
    _, zip_sha = sha256_file(zip_path)
    tree: dict[str, tuple[str, int, str, bool]] = {}
    app_prefix: str | None = None
    signed_dirs: set[str] = set()
    check_exec = target.startswith("macos-")

    with zipfile.ZipFile(zip_path, "r") as zf:
        infos = zf.infolist()
        if target.startswith("macos-"):
            roots = {info.filename.split("/", 1)[0] for info in infos if info.filename}
            app_roots = [r for r in roots if r.endswith(".app")]
            if len(app_roots) != 1:
                fail(f"{target}: expected 1 .app root in {zip_path}, found {app_roots}")
            app_prefix = app_roots[0] + "/"

        for info in infos:
            name = info.filename
            if not name:
                continue
            if name.startswith("__MACOSX/"):
                fail(f"{target}: unexpected AppleDouble entry {name} in {zip_path}")
            if app_prefix is not None:
                if name == app_prefix:
                    continue
                if not name.startswith(app_prefix):
                    fail(f"{target}: entry {name} outside {app_prefix}")
                rel = name[len(app_prefix) :]
            else:
                rel = name
            if not rel:
                continue
            if rel.endswith("/"):
                d = rel.rstrip("/")
                if d:
                    signed_dirs.add(d)
                    record_ancestors(d, signed_dirs)
                continue
            record_ancestors(rel, signed_dirs)
            raw_mode = info.external_attr >> 16
            ftype = raw_mode & 0o170000
            if stat.S_ISLNK(ftype):
                target_bytes = zf.read(info)
                try:
                    link_target = target_bytes.decode("utf-8")
                except UnicodeDecodeError:
                    fail(f"{target}: non-UTF-8 symlink target for {rel}")
                tree[rel] = ("symlink", 0, link_target, False)
            else:
                h = hashlib.sha256()
                size = 0
                with zf.open(info, "r") as member:
                    while True:
                        chunk = member.read(65536)
                        if not chunk:
                            break
                        h.update(chunk)
                        size += len(chunk)
                is_exec = bool(raw_mode & 0o111) if check_exec else False
                tree[rel] = ("file", size, h.hexdigest(), is_exec)

    return zip_sha, tree, signed_dirs


def inspect_signed_tar_zst(
    target: str, tar_zst_path: str
) -> tuple[str, dict[str, tuple[str, int, str, bool]], set[str]]:
    _, archive_sha = sha256_file(tar_zst_path)
    tree: dict[str, tuple[str, int, str, bool]] = {}
    signed_dirs: set[str] = set()
    check_exec = target.startswith(("macos-", "linux-"))
    app_prefix: str | None = None

    proc = subprocess.Popen(
        ["zstd", "-dc", tar_zst_path],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    assert proc.stdout is not None
    ok = False
    try:
        with tarfile.open(fileobj=proc.stdout, mode="r|") as tf:
            for member in tf:
                raw_name = member.name
                while raw_name.startswith("./"):
                    raw_name = raw_name[2:]
                raw_name = raw_name.rstrip("/")
                if not raw_name or raw_name == ".":
                    continue
                if target.startswith("macos-"):
                    top = raw_name.split("/", 1)[0]
                    if not top.endswith(".app"):
                        fail(f"{target}: entry {raw_name} outside .app bundle in {tar_zst_path}")
                    if app_prefix is None:
                        app_prefix = top + "/"
                    elif top + "/" != app_prefix:
                        fail(f"{target}: multiple .app roots in {tar_zst_path}: {app_prefix} vs {top}/")
                    if raw_name + "/" == app_prefix:
                        continue
                    rel = raw_name[len(app_prefix) :]
                else:
                    rel = raw_name
                if not rel:
                    continue
                if member.isdir():
                    signed_dirs.add(rel)
                    record_ancestors(rel, signed_dirs)
                elif member.issym():
                    record_ancestors(rel, signed_dirs)
                    tree[rel] = ("symlink", 0, member.linkname, False)
                elif member.isfile():
                    record_ancestors(rel, signed_dirs)
                    extracted = tf.extractfile(member)
                    if extracted is None:
                        fail(f"{target}: could not read {rel} from {tar_zst_path}")
                    h = hashlib.sha256()
                    size = 0
                    while True:
                        chunk = extracted.read(65536)
                        if not chunk:
                            break
                        h.update(chunk)
                        size += len(chunk)
                    is_exec = bool(member.mode & 0o111) if check_exec else False
                    tree[rel] = ("file", size, h.hexdigest(), is_exec)
                else:
                    fail(f"{target}: disallowed tar entry type for {rel} in {tar_zst_path}")
        while proc.stdout.read(65536):
            pass
        ok = True
    finally:
        proc.stdout.close()
        stderr = proc.stderr.read().decode("utf-8", errors="replace") if proc.stderr else ""
        if proc.stderr is not None:
            proc.stderr.close()
        if not ok:
            proc.terminate()
        rc = proc.wait()
        if ok and rc != 0:
            fail(f"{target}: zstd -dc failed on {tar_zst_path} (rc={rc}): {stderr.strip()}")

    if target.startswith("macos-") and app_prefix is None:
        fail(f"{target}: no .app bundle found in {tar_zst_path}")

    return archive_sha, tree, signed_dirs


def inspect_signed_appimage(
    target: str, appimage_path: str
) -> tuple[str, dict[str, tuple[str, int, str, bool]], set[str]]:
    size, sha = sha256_file(appimage_path)
    tree: dict[str, tuple[str, int, str, bool]] = {
        "update.AppImage": ("file", size, sha, True),
    }
    return sha, tree, set()


def inspect_signed_archive(
    target: str, archive_path: str
) -> tuple[str, dict[str, tuple[str, int, str, bool]], set[str]]:
    if archive_path.endswith(".tar.zst"):
        return inspect_signed_tar_zst(target, archive_path)
    if archive_path.endswith(".zip"):
        return inspect_signed_zip(target, archive_path)
    if archive_path.endswith(".AppImage"):
        return inspect_signed_appimage(target, archive_path)
    fail(f"{target}: unsupported signed archive format {archive_path}")


def read_ocpatch_header(patch_path: str) -> dict:
    with open(patch_path, "rb") as f:
        magic = f.read(8)
        if magic != MAGIC:
            fail(f"{patch_path}: invalid ocpatch magic {magic!r}")
        raw_len = f.read(4)
        if len(raw_len) != 4:
            fail(f"{patch_path}: truncated manifest length")
        (manifest_len,) = struct.unpack("<I", raw_len)
        if manifest_len == 0 or manifest_len > MAX_MANIFEST_BYTES:
            fail(f"{patch_path}: manifest length {manifest_len} out of bounds")
        raw_json = f.read(manifest_len)
        if len(raw_json) != manifest_len:
            fail(f"{patch_path}: truncated manifest JSON")
    try:
        data = json.loads(raw_json.decode("utf-8"))
    except Exception as exc:
        fail(f"{patch_path}: invalid manifest JSON: {exc}")
    if not isinstance(data, dict):
        fail(f"{patch_path}: manifest root must be an object")
    return data


def verify_patch_against_tree(
    target: str,
    patch_path: str,
    entry: dict,
    expected_to_sha: str,
    signed_tree: dict[str, tuple[str, int, str, bool]],
    signed_dirs: set[str],
) -> None:
    header = read_ocpatch_header(patch_path)
    if header.get("format") != FORMAT_NAME:
        fail(f"{target}: {patch_path}: unexpected header format {header.get('format')!r}")
    if header.get("to_sha256") != expected_to_sha:
        fail(
            f"{target}: {patch_path}: header to_sha256 {header.get('to_sha256')!r} != signed archive {expected_to_sha}"
        )
    if header.get("from_sha256") != entry["from_sha256"]:
        fail(
            f"{target}: {patch_path}: header from_sha256 {header.get('from_sha256')!r} != manifest {entry['from_sha256']}"
        )

    raw_dirs = header.get("dirs", [])
    if not isinstance(raw_dirs, list) or any(not isinstance(d, str) or not d for d in raw_dirs):
        fail(f"{target}: {patch_path}: header has invalid dirs array")
    header_dirs = set(raw_dirs)
    if header_dirs != signed_dirs:
        fail(
            f"{target}: {patch_path}: header dirs do not match signed archive "
            f"(missing={sorted(signed_dirs - header_dirs)[:5]}, extra={sorted(header_dirs - signed_dirs)[:5]})"
        )

    entries = header.get("entries")
    if not isinstance(entries, list):
        fail(f"{target}: {patch_path}: header missing entries array")

    check_exec = target.startswith(("macos-", "linux-"))
    header_tree: dict[str, tuple[str, int, str, bool]] = {}
    for item in entries:
        if not isinstance(item, dict):
            fail(f"{target}: {patch_path}: non-object entry")
        op = item.get("op")
        path = item.get("path")
        if not isinstance(path, str) or not path:
            fail(f"{target}: {patch_path}: invalid entry path")
        if path in header_tree:
            fail(f"{target}: {patch_path}: duplicate entry path {path}")
        if op in ("copy", "patch", "replace"):
            size = item.get("size")
            sha = item.get("sha256")
            if isinstance(size, bool) or not isinstance(size, int) or size < 0:
                fail(f"{target}: {patch_path}: invalid size for {path}")
            if not isinstance(sha, str) or not SHA256_RE.match(sha):
                fail(f"{target}: {patch_path}: invalid sha256 for {path}")
            mode = item.get("mode", 0o644)
            if isinstance(mode, bool) or not isinstance(mode, int) or mode < 0:
                fail(f"{target}: {patch_path}: invalid mode for {path}")
            is_exec = bool(mode & 0o111) if check_exec else False
            header_tree[path] = ("file", size, sha, is_exec)
        elif op == "symlink":
            link_target = item.get("target")
            if not isinstance(link_target, str) or not link_target:
                fail(f"{target}: {patch_path}: invalid symlink target for {path}")
            header_tree[path] = ("symlink", 0, link_target, False)
        else:
            fail(f"{target}: {patch_path}: unknown op {op!r}")

    if header_tree != signed_tree:
        missing = sorted(set(signed_tree) - set(header_tree))
        extra = sorted(set(header_tree) - set(signed_tree))
        changed = sorted(
            k for k in set(signed_tree) & set(header_tree) if signed_tree[k] != header_tree[k]
        )
        fail(
            f"{target}: {patch_path}: header tree does not match signed archive "
            f"(missing={missing[:5]}, extra={extra[:5]}, mismatch={changed[:5]})"
        )


def _no_duplicate_keys(pairs: list[tuple[str, object]]) -> dict[str, object]:
    out: dict[str, object] = {}
    for k, v in pairs:
        if k in out:
            fail(f"duplicate JSON key {k!r} in patches manifest")
        out[k] = v
    return out


def load_manifest_json(path: str) -> dict:
    if os.path.islink(path) or not os.path.isfile(path):
        fail(f"manifest missing or not a regular file: {path}")
    size = os.path.getsize(path)
    if size > MAX_MANIFEST_BYTES:
        fail(f"{path}: manifest size {size} exceeds {MAX_MANIFEST_BYTES} bytes")
    try:
        with open(path, "r", encoding="utf-8") as f:
            data = json.load(f, object_pairs_hook=_no_duplicate_keys)
    except Exception as exc:
        fail(f"{path}: invalid manifest JSON: {exc}")
    if not isinstance(data, dict):
        fail(f"{path}: must be a JSON object")
    return data


def merge_delta_dirs(
    merge_specs: list[str],
    out_dir: str,
    out_manifest: str,
    target_archives: dict[str, str],
) -> None:
    if os.path.islink(out_dir):
        fail(f"merge output dir must not be a symlink: {out_dir}")
    if os.path.exists(out_dir):
        if not os.path.isdir(out_dir) or os.listdir(out_dir):
            fail(f"merge output dir must be absent or empty: {out_dir}")
    else:
        os.makedirs(out_dir, exist_ok=False)
    if os.path.islink(out_manifest) or os.path.exists(out_manifest):
        fail(f"merge output manifest must not pre-exist or be a symlink: {out_manifest}")
    manifest_parent = os.path.dirname(os.path.abspath(out_manifest))
    os.makedirs(manifest_parent, exist_ok=True)

    merged: dict[str, list[dict]] = {}
    seen_files: set[str] = set()
    seen_platforms: set[str] = set()
    for spec in merge_specs:
        if "=" not in spec:
            fail(f"invalid --merge-dir spec (expected <platform>=<dir>): {spec}")
        plat, src_dir = spec.split("=", 1)
        if not PLATFORM_RE.match(plat):
            fail(f"invalid platform in --merge-dir spec: {plat!r}")
        if plat in seen_platforms:
            fail(f"duplicate platform {plat!r} in --merge-dir arguments")
        seen_platforms.add(plat)
        if plat.startswith("linux-"):
            allowed_targets = {f"{plat}-zst", f"{plat}-appimage"}
        else:
            allowed_targets = {plat, f"{plat}-zst"}

        if os.path.islink(src_dir) or not os.path.isdir(src_dir):
            fail(f"merge source dir missing or not a real directory: {src_dir}")
        src_manifest = os.path.join(src_dir, "patches-manifest.json")
        part = load_manifest_json(src_manifest)
        for target, entries in part.items():
            if not isinstance(target, str) or not target:
                fail(f"{src_manifest}: invalid target key {target!r}")
            if target not in allowed_targets:
                fail(f"{src_manifest}: target {target!r} is not allowed in {plat} delta artifact")
            if target not in target_archives:
                fail(f"{src_manifest}: target {target!r} has no matching --target signed archive")
            if target in merged:
                fail(f"duplicate target {target!r} across delta artifacts")
            if not isinstance(entries, list):
                fail(f"{src_manifest}: {target}: patches entry must be a list")
            if len(entries) > MAX_PATCHES_PER_TARGET:
                fail(f"{src_manifest}: {target}: {len(entries)} patches exceeds max {MAX_PATCHES_PER_TARGET}")
            for entry in entries:
                if not isinstance(entry, dict):
                    fail(f"{src_manifest}: {target}: patch entry must be an object")
                extra_keys = set(entry.keys()) - ALLOWED_ENTRY_KEYS
                if extra_keys:
                    fail(f"{src_manifest}: {target}: unexpected patch entry keys {sorted(extra_keys)}")
                pfile = entry.get("file")
                if (
                    not isinstance(pfile, str)
                    or os.path.basename(pfile) != pfile
                    or ".." in pfile
                    or not PATCH_NAME_RE.match(pfile)
                    or not pfile.endswith(f"-{target}.ocpatch")
                ):
                    fail(f"{src_manifest}: {target}: invalid patch filename {pfile!r}")
                if pfile in seen_files:
                    fail(f"duplicate patch filename {pfile!r} across delta artifacts")
                seen_files.add(pfile)
                src_patch = os.path.join(src_dir, pfile)
                if os.path.islink(src_patch) or not os.path.isfile(src_patch):
                    fail(f"{target}: {pfile}: missing or non-regular file at {src_patch}")
                dst_patch = os.path.join(out_dir, pfile)
                if os.path.exists(dst_patch) or os.path.islink(dst_patch):
                    fail(f"{target}: {pfile}: destination already exists at {dst_patch}")
                try:
                    os.link(src_patch, dst_patch)
                except OSError:
                    shutil.copyfile(src_patch, dst_patch)
            merged[target] = entries

    with open(out_manifest, "w", encoding="utf-8") as f:
        json.dump(merged, f, indent=2)
        f.write("\n")


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--patches-manifest", required=True)
    ap.add_argument("--patches-dir", required=True)
    ap.add_argument(
        "--merge-dir",
        action="append",
        default=[],
        help="<platform>=<dir> per-platform delta artifact directory to merge before verifying",
    )
    ap.add_argument("--target", action="append", default=[], help="<target>=<signed-archive-path>")
    args = ap.parse_args()

    target_archives: dict[str, str] = {}
    for spec in args.target:
        if "=" not in spec:
            fail(f"invalid --target spec: {spec}")
        name, path = spec.split("=", 1)
        if not os.path.isfile(path):
            fail(f"{name}: signed archive not found: {path}")
        target_archives[name] = path

    if args.merge_dir:
        merge_delta_dirs(args.merge_dir, args.patches_dir, args.patches_manifest, target_archives)

    manifest = load_manifest_json(args.patches_manifest)

    verified = 0
    for target, entries in manifest.items():
        if target not in target_archives:
            fail(f"patches-manifest.json references unknown target {target!r}")
        if not isinstance(entries, list):
            fail(f"{target}: patches entry must be a list")
        if len(entries) > MAX_PATCHES_PER_TARGET:
            fail(f"{target}: {len(entries)} patches exceeds max {MAX_PATCHES_PER_TARGET}")
        if not entries:
            continue

        archive_sha, signed_tree, signed_dirs = inspect_signed_archive(
            target, target_archives[target]
        )
        seen_keys: set[tuple[str, str]] = set()
        for entry in entries:
            if not isinstance(entry, dict):
                fail(f"{target}: patch entry must be an object")
            extra_keys = set(entry.keys()) - ALLOWED_ENTRY_KEYS
            if extra_keys:
                fail(f"{target}: unexpected patch entry keys {sorted(extra_keys)}")
            pfile = entry.get("file")
            psha = entry.get("sha256")
            psize = entry.get("size")
            from_sha = entry.get("from_sha256")
            from_ver = entry.get("from_version")
            fmt = entry.get("format")

            if (
                not isinstance(pfile, str)
                or os.path.basename(pfile) != pfile
                or ".." in pfile
                or not PATCH_NAME_RE.match(pfile)
            ):
                fail(f"{target}: invalid patch filename {pfile!r}")
            if not pfile.endswith(f"-{target}.ocpatch"):
                fail(f"{target}: patch filename {pfile!r} does not match target")
            if fmt != FORMAT_NAME:
                fail(f"{target}: {pfile}: unsupported format {fmt!r}")
            if not isinstance(psha, str) or not SHA256_RE.match(psha):
                fail(f"{target}: {pfile}: invalid sha256 {psha!r}")
            if not isinstance(from_sha, str) or not SHA256_RE.match(from_sha):
                fail(f"{target}: {pfile}: invalid from_sha256 {from_sha!r}")
            if from_sha == archive_sha or psha == archive_sha or psha == from_sha:
                fail(f"{target}: {pfile}: patch hashes must be pairwise distinct from target sha256")
            if not isinstance(from_ver, str) or len(from_ver) > 128 or not SEMVER_RE.match(from_ver):
                fail(f"{target}: {pfile}: invalid from_version {from_ver!r}")
            if isinstance(psize, bool) or not isinstance(psize, int) or psize <= 0:
                fail(f"{target}: {pfile}: invalid size {psize!r}")
            key = (from_sha, fmt)
            if key in seen_keys:
                fail(f"{target}: {pfile}: duplicate patch for {from_sha} ({fmt})")
            seen_keys.add(key)

            ppath = os.path.join(args.patches_dir, pfile)
            if os.path.islink(ppath) or not os.path.isfile(ppath):
                fail(f"{target}: {pfile}: missing or non-regular file at {ppath}")
            actual_size, actual_sha = sha256_file(ppath)
            if actual_size != psize or actual_sha != psha:
                fail(
                    f"{target}: {pfile}: file digest/size mismatch "
                    f"({actual_size}/{actual_sha} != {psize}/{psha})"
                )

            verify_patch_against_tree(target, ppath, entry, archive_sha, signed_tree, signed_dirs)
            verified += 1
            print(f"verify-deltas: ok {target} {pfile} ({len(signed_tree)} entries match signed archive)")

    print(f"verify-deltas: verified {verified} patch(es)")


if __name__ == "__main__":
    main()
