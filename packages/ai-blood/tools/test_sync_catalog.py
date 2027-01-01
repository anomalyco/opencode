"""Unit tests for tools/sync_catalog.py manifest writing and drift checks."""

from __future__ import annotations

import hashlib
import io
import json
import pathlib
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout

TOOLS_DIR = pathlib.Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import sync_catalog


SECRET_ALPHA = "secret-model-alpha"
SECRET_BETA = "secret-model-beta"


def _catalog_bytes(model_name: str) -> bytes:
    doc = {
        "language": {
            model_name: {
                "id": model_name,
                "name": model_name,
            }
        }
    }
    return (json.dumps(doc, separators=(",", ":")) + "\n").encode("utf-8")


def _run(argv: list[str]) -> tuple[int, str, str]:
    out = io.StringIO()
    err = io.StringIO()
    with redirect_stdout(out), redirect_stderr(err):
        code = sync_catalog.main(argv)
    return code, out.getvalue(), err.getvalue()


class SyncCatalogManifestTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.root = pathlib.Path(self._tmp.name)
        self.source = self.root / "source"
        self.source.mkdir()
        self.dest = self.root / "dest"
        self.manifest = self.root / "catalog.sha256"
        self.files = {
            "zeta.json": _catalog_bytes(SECRET_BETA),
            "alpha.json": _catalog_bytes(SECRET_ALPHA),
        }
        for name, data in self.files.items():
            (self.source / name).write_bytes(data)

    def _write_manifest(self) -> bytes:
        code, out, err = _run(
            [
                "--source",
                str(self.source),
                "--dest",
                str(self.dest),
                "--manifest",
                str(self.manifest),
            ]
        )
        self.assertEqual(code, 0, msg=f"stdout={out!r} stderr={err!r}")
        self.assertNotIn(SECRET_ALPHA, out + err)
        self.assertNotIn(SECRET_BETA, out + err)
        return self.manifest.read_bytes()

    def test_writes_deterministic_manifest_sorted_by_filename(self) -> None:
        data = self._write_manifest()
        expected = "".join(
            f"{hashlib.sha256(self.files[name]).hexdigest()}  {name}\n"
            for name in sorted(self.files)
        ).encode("utf-8")
        self.assertEqual(data, expected)
        # Both source catalogs are still synced to the destination.
        for name, blob in self.files.items():
            self.assertEqual((self.dest / name).read_bytes(), blob)

    def test_manifest_check_passes_and_never_prints_model_names(self) -> None:
        self._write_manifest()
        code, out, err = _run(
            [
                "--source",
                str(self.source),
                "--manifest",
                str(self.manifest),
                "--check-manifest",
            ]
        )
        self.assertEqual(code, 0, msg=f"stdout={out!r} stderr={err!r}")
        self.assertIn("Manifest OK", out)
        self.assertNotIn(SECRET_ALPHA, out + err)
        self.assertNotIn(SECRET_BETA, out + err)

    def test_check_manifest_detects_drift_with_exit_1(self) -> None:
        self._write_manifest()
        drifted = _catalog_bytes("different-secret-model")
        (self.source / "alpha.json").write_bytes(drifted)
        code, out, err = _run(
            [
                "--source",
                str(self.source),
                "--manifest",
                str(self.manifest),
                "--check-manifest",
            ]
        )
        self.assertEqual(code, 1)
        self.assertIn("drift", err)
        self.assertNotIn(SECRET_ALPHA, out + err)
        self.assertNotIn(SECRET_BETA, out + err)
        self.assertNotIn("different-secret-model", out + err)

    def test_check_manifest_detects_missing_source_file_with_exit_1(self) -> None:
        self._write_manifest()
        (self.source / "zeta.json").unlink()
        code, out, err = _run(
            [
                "--source",
                str(self.source),
                "--manifest",
                str(self.manifest),
                "--check-manifest",
            ]
        )
        self.assertEqual(code, 1)
        self.assertIn("zeta.json", err)
        self.assertNotIn(SECRET_ALPHA, out + err)
        self.assertNotIn(SECRET_BETA, out + err)

    def test_check_manifest_detects_extra_source_file_with_exit_1(self) -> None:
        self._write_manifest()
        (self.source / "extra.json").write_bytes(_catalog_bytes("extra-secret-model"))
        code, out, err = _run(
            [
                "--source",
                str(self.source),
                "--manifest",
                str(self.manifest),
                "--check-manifest",
            ]
        )
        self.assertEqual(code, 1)
        self.assertIn("extra.json", err)
        self.assertNotIn("extra-secret-model", out + err)

    def test_check_manifest_malformed_source_json_exits_2(self) -> None:
        self._write_manifest()
        (self.source / "alpha.json").write_bytes(b'{"language": {"secret-model-broken": {')
        code, out, err = _run(
            [
                "--source",
                str(self.source),
                "--manifest",
                str(self.manifest),
                "--check-manifest",
            ]
        )
        self.assertEqual(code, 2)
        self.assertIn("invalid JSON", err)
        self.assertNotIn("secret-model-broken", out + err)

    def test_manifest_writer_validates_json_shape_before_writing(self) -> None:
        (self.source / "alpha.json").write_bytes(b"[]")
        code, out, err = _run(
            [
                "--source",
                str(self.source),
                "--dest",
                str(self.dest),
                "--manifest",
                str(self.manifest),
            ]
        )
        self.assertEqual(code, 2)
        self.assertFalse(self.manifest.exists())
        self.assertFalse(self.dest.exists())
        self.assertNotIn(SECRET_ALPHA, out + err)
        self.assertNotIn(SECRET_BETA, out + err)

    def test_check_manifest_requires_manifest_argument(self) -> None:
        code, out, err = _run(["--source", str(self.source), "--check-manifest"])
        self.assertEqual(code, 2)
        self.assertIn("--check-manifest requires --manifest", err)
        self.assertNotIn(SECRET_ALPHA, out + err)
        self.assertNotIn(SECRET_BETA, out + err)

    def test_check_manifest_rejects_malformed_manifest_with_exit_2(self) -> None:
        self.manifest.write_bytes(b"not-a-sha  alpha.json\n")
        code, out, err = _run(
            [
                "--source",
                str(self.source),
                "--manifest",
                str(self.manifest),
                "--check-manifest",
            ]
        )
        self.assertEqual(code, 2)
        self.assertIn("malformed manifest", err)
        self.assertNotIn(SECRET_ALPHA, out + err)

    def test_rejects_drive_or_stream_provider_name(self) -> None:
        for bad in ("C:alpha", "alpha:stream"):
            with self.subTest(provider=bad):
                code, _, err = _run(["--source", str(self.source), "--providers", bad, "--schema-summary"])
                self.assertEqual(code, 2)
                self.assertIn("invalid provider name", err)

    def test_malformed_catalog_shape_never_echoes_keys(self) -> None:
        self._write_manifest()
        bad_payloads = [
            b'{"secret-model-alpha": "oops"}',
            b'{"secret-model-alpha": {"name": "secret-model-alpha"}}',
        ]
        for payload in bad_payloads:
            with self.subTest(payload=payload):
                (self.source / "alpha.json").write_bytes(payload)
                code, out, err = _run(
                    [
                        "--source",
                        str(self.source),
                        "--manifest",
                        str(self.manifest),
                        "--check-manifest",
                    ]
                )
                self.assertEqual(code, 2)
                self.assertIn("protocol group #1", err)
                self.assertNotIn(SECRET_ALPHA, out + err)
                self.assertNotIn("oops", out + err)

    def test_rejects_non_rfc8259_json_constants_with_exit_2(self) -> None:
        self._write_manifest()
        for token in ("NaN", "Infinity", "-Infinity"):
            with self.subTest(token=token):
                (self.source / "alpha.json").write_text(
                    f'{{"language": {{"{SECRET_ALPHA}": {{"cost": {token}}}}}}}',
                    encoding="utf-8",
                )
                code, out, err = _run(
                    [
                        "--source",
                        str(self.source),
                        "--manifest",
                        str(self.manifest),
                        "--check-manifest",
                    ]
                )
                self.assertEqual(code, 2)
                self.assertIn("non-RFC-8259", err)
                self.assertNotIn(SECRET_ALPHA, out + err)

    def test_check_manifest_missing_selected_provider_exits_1(self) -> None:
        self._write_manifest()
        (self.source / "zeta.json").unlink()
        code, out, err = _run(
            [
                "--source",
                str(self.source),
                "--manifest",
                str(self.manifest),
                "--check-manifest",
                "--providers",
                "zeta",
            ]
        )
        self.assertEqual(code, 1, msg=f"stdout={out!r} stderr={err!r}")
        self.assertIn("zeta.json", err)

        code2, out2, err2 = _run(
            [
                "--source",
                str(self.source),
                "--manifest",
                str(self.manifest),
                "--check-manifest",
                "--providers",
                "absent",
            ]
        )
        self.assertEqual(code2, 1, msg=f"stdout={out2!r} stderr={err2!r}")
        self.assertIn("absent.json", err2)

    def test_check_manifest_enforces_canonical_format_and_nonempty(self) -> None:
        valid = self._write_manifest().decode("utf-8")
        lines = valid.rstrip("\n").split("\n")
        digest = "0" * 64
        cases = {
            "empty": b"",
            "unsorted": ("\n".join(reversed(lines)) + "\n").encode("utf-8"),
            "crlf": valid.replace("\n", "\r\n").encode("utf-8"),
            "no_trailing_lf": valid.rstrip("\n").encode("utf-8"),
            "blank_line": (lines[0] + "\n\n" + lines[1] + "\n").encode("utf-8"),
            "unicode_sep": (lines[0] + "\u2028" + lines[1] + "\n").encode("utf-8"),
            "non_json": f"{digest}  alpha.txt\n".encode("utf-8"),
            "dot_json": f"{digest}  .json\n".encode("utf-8"),
            "duplicate": (lines[0] + "\n" + lines[0] + "\n").encode("utf-8"),
        }
        for label, blob in cases.items():
            with self.subTest(case=label):
                self.manifest.write_bytes(blob)
                code, out, err = _run(
                    [
                        "--source",
                        str(self.source),
                        "--manifest",
                        str(self.manifest),
                        "--check-manifest",
                    ]
                )
                self.assertEqual(code, 2, msg=f"{label}: stdout={out!r} stderr={err!r}")

    def test_check_manifest_rejects_empty_manifest_with_empty_source(self) -> None:
        empty_src = self.root / "empty_src"
        empty_src.mkdir()
        self.manifest.write_bytes(b"")
        code, _, err = _run(
            [
                "--source",
                str(empty_src),
                "--manifest",
                str(self.manifest),
                "--check-manifest",
            ]
        )
        self.assertEqual(code, 2)
        self.assertIn("empty", err)

    def test_schema_summary_flag_combinations(self) -> None:
        code, out, err = _run(
            [
                "--source",
                str(self.source),
                "--dest",
                str(self.dest),
                "--manifest",
                str(self.manifest),
                "--schema-summary",
            ]
        )
        self.assertEqual(code, 2)
        self.assertIn("--manifest cannot be combined with --schema-summary", err)
        self.assertFalse(self.manifest.exists())
        self.assertFalse(self.dest.exists())

        self._write_manifest()
        code2, out2, err2 = _run(
            [
                "--source",
                str(self.source),
                "--manifest",
                str(self.manifest),
                "--check-manifest",
                "--schema-summary",
            ]
        )
        self.assertEqual(code2, 0, msg=f"stdout={out2!r} stderr={err2!r}")
        self.assertIn("total: 2 providers", out2)
        self.assertIn("Manifest OK", out2)
        self.assertNotIn(SECRET_ALPHA, out2 + err2)
        self.assertNotIn(SECRET_BETA, out2 + err2)

    def test_manifest_writer_rejects_empty_source_and_bad_filenames_before_sync(self) -> None:
        empty_src = self.root / "empty_write_src"
        empty_src.mkdir()
        code, _, err = _run(
            [
                "--source",
                str(empty_src),
                "--dest",
                str(self.dest),
                "--manifest",
                str(self.manifest),
            ]
        )
        self.assertEqual(code, 2)
        self.assertIn("empty catalog manifest", err)
        self.assertFalse(self.manifest.exists())
        self.assertFalse(self.dest.exists())

        for idx, bad_name in enumerate(("bad name.json", ".json", "-leading.json")):
            with self.subTest(filename=bad_name):
                bad_src = self.root / f"bad_src_{idx}"
                bad_src.mkdir()
                (bad_src / "alpha.json").write_bytes(self.files["alpha.json"])
                (bad_src / bad_name).write_bytes(b"{}\n")
                code, _, err = _run(
                    [
                        "--source",
                        str(bad_src),
                        "--dest",
                        str(self.dest),
                        "--manifest",
                        str(self.manifest),
                    ]
                )
                self.assertEqual(code, 2)
                self.assertIn("invalid catalog filename", err)
                self.assertFalse(self.manifest.exists())
                self.assertFalse(self.dest.exists())

    def test_schema_summary_omits_untrusted_protocol_keys(self) -> None:
        (self.source / "alpha.json").write_bytes(f'{{"{SECRET_ALPHA}": {{}}}}\n'.encode("utf-8"))
        self._write_manifest()
        code, out, err = _run(
            [
                "--source",
                str(self.source),
                "--manifest",
                str(self.manifest),
                "--check-manifest",
                "--schema-summary",
            ]
        )
        self.assertEqual(code, 0, msg=f"stdout={out!r} stderr={err!r}")
        self.assertIn("alpha: 0 entries (1 protocols: group#1=0)", out)
        self.assertNotIn(SECRET_ALPHA, out + err)
        self.assertNotIn(SECRET_BETA, out + err)


if __name__ == "__main__":
    unittest.main()
