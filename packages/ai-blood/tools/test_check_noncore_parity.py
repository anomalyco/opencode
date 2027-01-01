"""Unit tests for tools/check_noncore_parity.py routing, parsing, and gating."""

from __future__ import annotations

import io
import json
import pathlib
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest import mock

TOOLS_DIR = pathlib.Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import check_noncore_parity as noncore


def _row(path: str, protocol: str, interaction: int = 0) -> dict:
    return {"path": path, "protocol": protocol, "interaction": interaction, "chunks": [1]}


class NoncoreRoutingTests(unittest.TestCase):
    def test_every_route_flag_is_sorted_and_known(self) -> None:
        self.assertEqual(list(noncore.ROUTE_FLAGS), sorted(noncore.ROUTE_FLAGS))
        self.assertEqual(
            set(noncore.ROUTE_FLAGS),
            {
                "unsupported:bedrock-converse",
                "unsupported:cohere-chat",
                "unsupported:decisions",
                "unsupported:extraction",
                "unsupported:google-interactions",
                "unsupported:images",
                "unsupported:non-sse",
                "unsupported:responses-compact",
                "unsupported:speech",
                "unsupported:transcription",
                "unsupported:transport-websocket",
                "unsupported:video",
            },
        )
        self.assertEqual(noncore.ROUTE_FLAGS["unsupported:video"], ("--replay-video", "auto"))

    def test_build_command_routes_each_protocol_exactly(self) -> None:
        oracle = pathlib.Path("/bin/ai_replay")
        recs = pathlib.Path("/rec")
        expected = {
            "unsupported:bedrock-converse": ("--replay-bedrock",),
            "unsupported:cohere-chat": ("--replay-cohere",),
            "unsupported:google-interactions": ("--replay-interactions",),
            "unsupported:images": ("--replay-image",),
            "unsupported:video": ("--replay-video", "auto"),
            "unsupported:decisions": ("--replay-decision",),
            "unsupported:extraction": ("--replay-extraction",),
            "unsupported:responses-compact": ("--replay-compact",),
            "unsupported:non-sse": ("--replay-chat-json",),
            "unsupported:speech": ("--replay-speech",),
            "unsupported:transcription": ("--replay-transcription",),
            "unsupported:transport-websocket": ("--replay-ws",),
        }
        for protocol, flags in expected.items():
            plan = noncore.FilePlan(path="a/b.json", protocol=protocol, interactions=(0,))
            cmd = noncore.build_command(oracle, recs, plan)
            self.assertEqual(cmd, [str(oracle), *flags, str(recs / "a/b.json")], protocol)
        embed = noncore.FilePlan(
            path="emb.json", protocol=noncore.EMBEDDINGS_PROTOCOL, interactions=(0, 1)
        )
        self.assertEqual(
            noncore.build_command(oracle, recs, embed, "vertex"),
            [str(oracle), "--replay-embed", "vertex", str(recs / "emb.json")],
        )
        with self.assertRaises(noncore.CliError):
            noncore.build_command(oracle, recs, embed, None)
        with self.assertRaises(noncore.CliError):
            noncore.build_command(oracle, recs, embed, "bogus")

    def test_plan_index_groups_noncore_rows_and_detects_unmapped(self) -> None:
        rows = [
            _row("core.json", "OpenAiChat", 0),
            _row("core.json", "OpenAiResponses", 1),
            _row("images.json", "unsupported:images", 1),
            _row("images.json", "unsupported:images", 0),
            _row("video.json", "unsupported:video", 0),
            _row("mixed.json", "OpenAiResponses", 0),
            _row("mixed.json", "unsupported:responses-compact", 1),
        ]
        plan = noncore.plan_index(rows)
        self.assertEqual(plan.total_rows, 7)
        self.assertEqual(plan.core_rows, 3)
        self.assertEqual(plan.noncore_rows, 4)
        self.assertEqual(plan.unmapped_rows, 0)
        self.assertEqual(
            plan.files,
            (
                noncore.FilePlan("images.json", "unsupported:images", (0, 1)),
                noncore.FilePlan("mixed.json", "unsupported:responses-compact", (1,)),
                noncore.FilePlan("video.json", "unsupported:video", (0,)),
            ),
        )
        for unknown in ("mystery-protocol", "unsupported:brand-new"):
            unmapped = noncore.plan_index([_row("x.json", unknown, 0)])
            self.assertEqual(unmapped.unmapped_rows, 1, unknown)
            self.assertEqual(unmapped.files, (), unknown)

    def test_plan_index_rejects_duplicate_path_interaction(self) -> None:
        rows = [
            _row("x.json", "unsupported:images", 0),
            _row("x.json", "unsupported:images", 0),
        ]
        with self.assertRaises(noncore.CliError):
            noncore.plan_index(rows)

    def test_plan_index_rejects_mixed_noncore_labels_in_one_file(self) -> None:
        rows = [
            _row("x.json", "unsupported:images", 0),
            _row("x.json", "unsupported:video", 1),
        ]
        with self.assertRaises(noncore.CliError):
            noncore.plan_index(rows)

    def test_detect_embed_provider_from_path_and_urls(self) -> None:
        self.assertEqual(
            noncore.detect_embed_provider("google-vertex-embedding/predict.json"), "vertex"
        )
        self.assertEqual(
            noncore.detect_embed_provider(
                "examples/media/embeddings.json",
                {"interactions": [{"request": {"url": "https://aiplatform.googleapis.com/v1/:predict"}}]},
            ),
            "vertex",
        )
        self.assertEqual(
            noncore.detect_embed_provider("cohere-embedding/embeds.json"), "cohere"
        )
        self.assertEqual(
            noncore.detect_embed_provider(
                "examples/media/embeddings.json",
                {"interactions": [{"request": {"url": "https://api.cohere.com/v2/embed"}}]},
            ),
            "cohere",
        )
        self.assertEqual(
            noncore.detect_embed_provider(
                "cohere-embedding/embeds-text-through-the-compatibility-api.json",
                {
                    "metadata": {"tags": ["provider:cohere", "protocol:openai-embeddings"]},
                    "interactions": [
                        {"request": {"url": "https://api.cohere.ai/compatibility/v1/embeddings"}}
                    ],
                },
            ),
            "openai",
        )
        self.assertEqual(
            noncore.detect_embed_provider(
                "other/embed.json",
                {"interactions": [{"request": {"url": "https://generativelanguage.googleapis.com/v1beta/models/x:batchEmbedContents"}}]},
            ),
            "google",
        )
        self.assertEqual(
            noncore.detect_embed_provider(
                "examples/media/embeddings.json",
                {
                    "metadata": {"tags": ["provider:openai"]},
                    "interactions": [{"request": {"url": "https://api.openai.com/v1/embeddings"}}],
                },
            ),
            "openai",
        )

    def test_parse_replay_output_regular_video_ws_and_strict_anchoring(self) -> None:
        self.assertEqual(
            noncore.parse_replay_output(
                "ai-oracle: replay-image ok interactions=6 images=4 jobs=6 protocol=GoogleInteractions\n",
                0,
                "unsupported:images",
            ),
            {"interactions": 6},
        )
        self.assertEqual(
            noncore.parse_replay_output(
                "OK 0 submit proto=x\nvideo: total=5 ok=5 fail=0\n",
                0,
                "unsupported:video",
            ),
            {"interactions": 5, "ok": 5, "failed": 0},
        )
        self.assertEqual(
            noncore.parse_replay_output(
                "ai-oracle: replay-ws ok interactions=2 turns=3 events=14 errors=1\n",
                0,
                "unsupported:transport-websocket",
            ),
            {"interactions": 2, "errors": 1},
        )
        # Wrong mode label, unanchored text, video line on non-video protocol, missing WS errors.
        with self.assertRaises(ValueError):
            noncore.parse_replay_output(
                "ai-oracle: replay-speech ok interactions=6 bytes=10 protocol=x\n",
                0,
                "unsupported:images",
            )
        with self.assertRaises(ValueError):
            noncore.parse_replay_output(
                "noise bad_interactions=6\n",
                0,
                "unsupported:images",
            )
        with self.assertRaises(ValueError):
            noncore.parse_replay_output(
                "video: total=5 ok=5 fail=0\n",
                0,
                "unsupported:images",
            )
        with self.assertRaises(ValueError):
            noncore.parse_replay_output(
                "ai-oracle: replay-ws ok interactions=2 turns=3 events=14 load_errors=0\n",
                0,
                "unsupported:transport-websocket",
            )
        with self.assertRaises(ValueError):
            noncore.parse_replay_output("no counts here", 1, "unsupported:images")

    def test_validate_replay_counts_fails_closed(self) -> None:
        img = noncore.FilePlan("img.json", "unsupported:images", (0, 1, 2))
        self.assertIsNone(noncore.validate_replay_counts(img, {"interactions": 3}))
        self.assertIsNotNone(noncore.validate_replay_counts(img, {"interactions": 1}))
        self.assertIsNotNone(noncore.validate_replay_counts(img, {"interactions": 4}))

        skip_path = "examples/media/transcription-jobs.json"
        tx = noncore.FilePlan(skip_path, "unsupported:transcription", (0, 1, 2, 3))
        self.assertIsNone(noncore.validate_replay_counts(tx, {"interactions": 3}))
        self.assertIsNotNone(noncore.validate_replay_counts(tx, {"interactions": 2}))
        self.assertIsNotNone(noncore.validate_replay_counts(tx, {"interactions": 4}))

        vid = noncore.FilePlan("v.json", "unsupported:video", (0, 1))
        self.assertIsNone(
            noncore.validate_replay_counts(vid, {"interactions": 2, "ok": 2, "failed": 0})
        )
        self.assertIsNotNone(
            noncore.validate_replay_counts(vid, {"interactions": 2, "ok": 1, "failed": 0})
        )
        self.assertIsNotNone(
            noncore.validate_replay_counts(vid, {"interactions": 2, "ok": 2, "failed": 1})
        )

        ws_clean = noncore.FilePlan("examples/websocket/pool.json", noncore.WS_PROTOCOL, (0,))
        self.assertIsNone(
            noncore.validate_replay_counts(ws_clean, {"interactions": 1, "errors": 0})
        )
        self.assertIsNotNone(
            noncore.validate_replay_counts(ws_clean, {"interactions": 1, "errors": 1})
        )

        ws_err_path = "openai-responses-websocket/recovers-from-explicit-continuation-rejection.json"
        ws_err = noncore.FilePlan(ws_err_path, noncore.WS_PROTOCOL, (0, 1))
        self.assertIsNone(
            noncore.validate_replay_counts(ws_err, {"interactions": 2, "errors": 1})
        )
        self.assertIsNotNone(
            noncore.validate_replay_counts(ws_err, {"interactions": 2, "errors": 0})
        )
        self.assertIsNotNone(
            noncore.validate_replay_counts(ws_err, {"interactions": 2, "errors": 2})
        )

    def test_main_rejects_partial_replay_and_unmapped_unsupported_with_exit_1(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            oracle = root / "ai_replay"
            oracle.write_text("#!/bin/sh\n", encoding="utf-8")
            recs = root / "recs"
            recs.mkdir()
            (recs / "img.json").write_text(
                json.dumps({"interactions": [{}, {}]}), encoding="utf-8"
            )
            index = root / "index.jsonl"
            index.write_text(
                "\n".join(
                    [
                        json.dumps(_row("img.json", "unsupported:images", 0)),
                        json.dumps(_row("img.json", "unsupported:images", 1)),
                    ]
                )
                + "\n",
                encoding="utf-8",
            )
            fake_proc = subprocess.CompletedProcess(
                args=[], returncode=0, stdout="ai-oracle: replay-image ok interactions=1\n", stderr=""
            )
            out, err = io.StringIO(), io.StringIO()
            with (
                mock.patch.object(noncore, "EXPECTED_TOTAL_ROWS", 2),
                mock.patch.object(noncore, "EXPECTED_CORE_ROWS", 0),
                mock.patch.object(noncore, "EXPECTED_NONCORE_ROWS", 2),
                mock.patch.object(noncore, "EXPECTED_SKIPPED_INTERACTIONS", {}),
                mock.patch.object(noncore, "EXPECTED_SKIPPED_TOTAL", 0),
                mock.patch.object(noncore, "EXPECTED_REPLAYED_ROWS", 2),
                mock.patch.object(noncore, "EXPECTED_WS_ERRORS", {}),
                mock.patch.object(subprocess, "run", return_value=fake_proc),
                redirect_stdout(out),
                redirect_stderr(err),
            ):
                code = noncore.main(
                    ["--oracle-bin", str(oracle), "--recordings-dir", str(recs), "--index", str(index)]
                )
            self.assertEqual(code, 1)
            self.assertIn("interactions=1 expected=2", out.getvalue())

            # Unmapped unsupported:* exits 1 (not 2).
            index.write_text(
                json.dumps(_row("img.json", "unsupported:unknown", 0)) + "\n", encoding="utf-8"
            )
            out2, err2 = io.StringIO(), io.StringIO()
            with redirect_stdout(out2), redirect_stderr(err2):
                code2 = noncore.main(
                    ["--oracle-bin", str(oracle), "--recordings-dir", str(recs), "--index", str(index)]
                )
            self.assertEqual(code2, 1)
            self.assertIn("unmapped row(s)", err2.getvalue())

    def test_timeout_does_not_leak_path_without_verbose(self) -> None:
        secret = "secret-fixture-model-name.json"
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            oracle = root / "ai_replay"
            oracle.write_text("#!/bin/sh\n", encoding="utf-8")
            recs = root / "recs"
            recs.mkdir()
            (recs / secret).write_text(json.dumps({"interactions": [{}]}), encoding="utf-8")
            index = root / "index.jsonl"
            index.write_text(json.dumps(_row(secret, "unsupported:images", 0)) + "\n", encoding="utf-8")

            def _boom(cmd: list[str], **_kwargs: object) -> None:
                raise subprocess.TimeoutExpired(cmd=cmd, timeout=5.0)

            out, err = io.StringIO(), io.StringIO()
            with (
                mock.patch.object(subprocess, "run", side_effect=_boom),
                redirect_stdout(out),
                redirect_stderr(err),
            ):
                code = noncore.main(
                    [
                        "--oracle-bin",
                        str(oracle),
                        "--recordings-dir",
                        str(recs),
                        "--index",
                        str(index),
                        "--timeout",
                        "5",
                    ]
                )
            self.assertEqual(code, 1)
            self.assertIn("exec timed out after 5s", out.getvalue())
            self.assertNotIn(secret, out.getvalue() + err.getvalue())

            out_v, err_v = io.StringIO(), io.StringIO()
            with (
                mock.patch.object(subprocess, "run", side_effect=_boom),
                redirect_stdout(out_v),
                redirect_stderr(err_v),
            ):
                code_v = noncore.main(
                    [
                        "--oracle-bin",
                        str(oracle),
                        "--recordings-dir",
                        str(recs),
                        "--index",
                        str(index),
                        "--timeout",
                        "5",
                        "--verbose",
                    ]
                )
            self.assertEqual(code_v, 1)
            self.assertIn(secret, out_v.getvalue())


if __name__ == "__main__":
    unittest.main()
