"""Unit tests for tools/check_provider_parity.py parsing, URLs, and gating."""

from __future__ import annotations

import io
import json
import pathlib
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest import mock

TOOLS_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = TOOLS_DIR.parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import check_provider_parity as pp


_BASE_HEADER = """
pub enum AuthStyle {
    Unauthenticated,
    Bearer,
    ApiKeyHeader,
    XGoogApiKey,
}

pub struct ProviderPreset {
    pub id: str,
    pub protocol: Protocol,
    pub base_url: str,
    pub env_key: str,
    pub auth: AuthStyle = .ApiKeyHeader,
    pub default_version_header: str = "",
    pub default_beta_header: str = "",
    pub use_max_tokens: bool = false,
}
"""


def _write_recording(
    recs: pathlib.Path,
    rel: str,
    *,
    url: str,
    method: str = "POST",
    headers: dict[str, str] | None = None,
    status: int = 200,
    tags: list[str] | None = None,
) -> None:
    target = recs / rel
    target.parent.mkdir(parents=True, exist_ok=True)
    doc = {
        "version": 1,
        "metadata": {"tags": tags or []},
        "interactions": [
            {
                "transport": "http",
                "request": {
                    "method": method,
                    "url": url,
                    "headers": {"content-type": "application/json"} if headers is None else headers,
                },
                "response": {"status": status, "headers": {}},
            }
        ],
    }
    target.write_text(json.dumps(doc), encoding="utf-8")


def _core_row(
    rel: str,
    protocol: str,
    *,
    interaction: int = 0,
    status: int | None = None,
    is_http_error: bool = False,
    chunks: list[int] | None = None,
) -> pp.CoreRow:
    raw: dict[str, object] = {
        "path": rel,
        "protocol": protocol,
        "interaction": interaction,
        "chunks": [0] if chunks is None else chunks,
    }
    if status is not None:
        raw["status"] = status
    if is_http_error:
        raw["is_http_error"] = True
    return pp.CoreRow(
        path=rel,
        protocol=protocol,
        interaction=interaction,
        status=status,
        is_http_error=is_http_error,
        index_row=raw,
    )


class ProviderPresetParserTests(unittest.TestCase):
    def test_parses_repo_providers_blood(self) -> None:
        presets = pp.parse_presets(REPO_ROOT / "src" / "providers.blood")
        self.assertEqual(len(presets), 41)
        self.assertEqual(len({p.id for p in presets}), 23)

    def test_parses_pub_const_comments_multiline_qualified_enums_and_derived_defaults(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            src = pathlib.Path(tmp)
            (src / "transport.blood").write_text(
                'pub const AIT_VER: str = "2023-06-01" // trailing comment\n'
                'priv const AIT_BETA: str = "beta-a,beta-b" // comma in string\n',
                encoding="utf-8",
            )
            (src / "providers.blood").write_text(
                _BASE_HEADER
                + """
pub const URL_A: str = "https://a.example.com/v1" // trailing
pub const AIP_PRESETS: [ProviderPreset; 2] = [
    ProviderPreset { id: "alpha", protocol: Protocol.Anthropic, base_url: URL_A, env_key: "A", default_version_header: AIT_VER, default_beta_header: AIT_BETA },
    ProviderPreset {
        id: "beta",
        protocol:
            .OpenAiChat,
        base_url: "https://b.example.com/v1",
        env_key: "B",
        auth: AuthStyle.Unauthenticated,
    },
]
""",
                encoding="utf-8",
            )
            presets = pp.parse_presets(src / "providers.blood")
            self.assertEqual(len(presets), 2)
            # Default `auth` comes from `struct ProviderPreset` (`.ApiKeyHeader`), not hardcoded `.Bearer`.
            self.assertEqual(presets[0].auth, "ApiKeyHeader")
            self.assertEqual(presets[0].default_version_header, "2023-06-01")
            self.assertEqual(presets[0].default_beta_header, "beta-a,beta-b")
            self.assertEqual(presets[1].auth, "Unauthenticated")

    def test_rejects_single_quote_char_and_malformed_presets(self) -> None:
        with self.assertRaises(pp.CliError):
            pp._parse_field_value('"', {})

        bad_bodies = {
            "unknown_field": _BASE_HEADER
            + 'priv const AIP_PRESETS: [ProviderPreset; 1] = [ProviderPreset { id: "a", protocol: .OpenAiChat, base_url: "https://a.test/v1", env_key: "A", bogus: "x" }]',
            "missing_required": _BASE_HEADER
            + 'priv const AIP_PRESETS: [ProviderPreset; 1] = [ProviderPreset { id: "a", protocol: .OpenAiChat, base_url: "https://a.test/v1" }]',
            "non_bool": _BASE_HEADER
            + 'priv const AIP_PRESETS: [ProviderPreset; 1] = [ProviderPreset { id: "a", protocol: .OpenAiChat, base_url: "https://a.test/v1", env_key: "A", use_max_tokens: "false" }]',
            "wrong_enum_qualifier": _BASE_HEADER
            + 'priv const AIP_PRESETS: [ProviderPreset; 1] = [ProviderPreset { id: "a", protocol: .OpenAiChat, base_url: "https://a.test/v1", env_key: "A", auth: Protocol.Unauthenticated }]',
            "string_as_enum": _BASE_HEADER
            + 'priv const AIP_PRESETS: [ProviderPreset; 1] = [ProviderPreset { id: "a", protocol: .OpenAiChat, base_url: "https://a.test/v1", env_key: "A", auth: "Bearer" }]',
            "renamed_struct_field": _BASE_HEADER.replace("pub auth:", "pub auth_style:")
            + 'priv const AIP_PRESETS: [ProviderPreset; 1] = [ProviderPreset { id: "a", protocol: .OpenAiChat, base_url: "https://a.test/v1", env_key: "A" }]',
            "drifted_auth_enum": _BASE_HEADER.replace("XGoogApiKey,", "XGoogApiKey, Custom,")
            + 'priv const AIP_PRESETS: [ProviderPreset; 1] = [ProviderPreset { id: "a", protocol: .OpenAiChat, base_url: "https://a.test/v1", env_key: "A" }]',
            "count_mismatch": _BASE_HEADER
            + 'priv const AIP_PRESETS: [ProviderPreset; 2] = [ProviderPreset { id: "a", protocol: .OpenAiChat, base_url: "https://a.test/v1", env_key: "A" }]',
        }
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "providers.blood"
            for label, content in bad_bodies.items():
                with self.subTest(case=label):
                    path.write_text(content, encoding="utf-8")
                    with self.assertRaises(pp.CliError):
                        pp.parse_presets(path)


class ProviderEndpointAndParityTests(unittest.TestCase):
    def setUp(self) -> None:
        self.anthropic = pp.Preset(
            "anthropic", "Anthropic", "https://api.anthropic.com/v1", "ApiKeyHeader", "2023-06-01", "beta-1"
        )
        self.meta_ant = pp.Preset(
            "meta", "Anthropic", "https://api.meta.ai/v1", "Bearer", "", ""
        )
        self.google = pp.Preset(
            "google", "Google", "https://generativelanguage.googleapis.com/v1beta", "XGoogApiKey", "", ""
        )
        self.openai_chat = pp.Preset(
            "openai", "OpenAiChat", "https://api.openai.com/v1", "Bearer", "", ""
        )
        self.moonshot = pp.Preset(
            "moonshotai", "OpenAiChat", "https://api.moonshot.ai/v1", "Bearer", "", ""
        )
        self.xai = pp.Preset(
            "xai", "OpenAiResponses", "https://api.x.ai/v1", "Bearer", "", ""
        )

    def test_endpoint_matches_queries_and_google_model_segment(self) -> None:
        self.assertTrue(pp._endpoint_matches(self.anthropic, "https://api.anthropic.com/v1/messages?beta=true"))
        self.assertFalse(pp._endpoint_matches(self.anthropic, "https://api.anthropic.com/v1/messages"))
        self.assertFalse(pp._endpoint_matches(self.anthropic, "https://api.anthropic.com/v1/messages?beta=true&x=1"))
        self.assertTrue(pp._endpoint_matches(self.meta_ant, "https://api.meta.ai/v1/messages"))
        self.assertFalse(pp._endpoint_matches(self.meta_ant, "https://api.meta.ai/v1/messages?beta=true"))

        self.assertTrue(pp._endpoint_matches(self.openai_chat, "https://api.openai.com/v1/chat/completions"))
        self.assertFalse(pp._endpoint_matches(self.openai_chat, "https://api.openai.com/v1/chat/completions?foo=bar"))
        self.assertFalse(pp._endpoint_matches(self.openai_chat, "https://api.openai.com/v1/chat/completions#frag"))

        base = "https://generativelanguage.googleapis.com/v1beta/models"
        self.assertTrue(pp._endpoint_matches(self.google, f"{base}/gemini-2.5-pro:streamGenerateContent?alt=sse"))
        self.assertTrue(pp._endpoint_matches(self.google, f"{base}/org%2Fmodel:streamGenerateContent?alt=sse"))
        for bad in (
            f"{base}/gemini-2.5-pro:streamGenerateContent",
            f"{base}/gemini-2.5-pro:streamGenerateContent?alt=json",
            f"{base}/:streamGenerateContent?alt=sse",
            f"{base}/a/b:streamGenerateContent?alt=sse",
            f"{base}/.:streamGenerateContent?alt=sse",
            f"{base}/..:streamGenerateContent?alt=sse",
            f"{base}/a\\b:streamGenerateContent?alt=sse",
        ):
            self.assertFalse(pp._endpoint_matches(self.google, bad), bad)

        self.assertEqual(pp._expected_endpoint(self.anthropic), "https://api.anthropic.com/v1/messages?beta=true")
        self.assertEqual(pp._expected_endpoint(self.meta_ant), "https://api.meta.ai/v1/messages")
        self.assertEqual(
            pp._expected_endpoint(self.google),
            "https://generativelanguage.googleapis.com/v1beta/models/<model>:streamGenerateContent?alt=sse",
        )

    def test_endpoint_matches_literal_base_path_without_stripping_trailing_slash(self) -> None:
        trailing = pp.Preset(
            "cerebras", "OpenAiChat", "https://api.cerebras.ai/v1/", "Bearer", "", ""
        )
        self.assertFalse(pp._endpoint_matches(trailing, "https://api.cerebras.ai/v1/chat/completions"))
        self.assertTrue(pp._endpoint_matches(trailing, "https://api.cerebras.ai/v1//chat/completions"))
        self.assertEqual(
            pp._expected_endpoint(trailing),
            "https://api.cerebras.ai/v1//chat/completions",
        )

        root_trailing = pp.Preset(
            "root", "OpenAiChat", "https://api.example.com/", "Bearer", "", ""
        )
        self.assertFalse(pp._endpoint_matches(root_trailing, "https://api.example.com/chat/completions"))
        self.assertTrue(pp._endpoint_matches(root_trailing, "https://api.example.com//chat/completions"))

        root_bare = pp.Preset(
            "root", "OpenAiChat", "https://api.example.com", "Bearer", "", ""
        )
        self.assertTrue(pp._endpoint_matches(root_bare, "https://api.example.com/chat/completions"))
        self.assertFalse(pp._endpoint_matches(root_bare, "https://api.example.com//chat/completions"))

    def test_unmatched_deleted_and_same_host_presets_fail_closed(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            recs = pathlib.Path(tmp)
            # Deleted protocol preset on same host (openai/OpenAiResponses omitted).
            _write_recording(recs, "a.json", url="https://api.openai.com/v1/responses", tags=["provider:openai"])
            # Tagless row with no matching base_url.
            _write_recording(recs, "b.json", url="https://api.unknown.test/v1/chat/completions")
            # Fuzzy prefix tag "x" must NOT resolve to "xai".
            _write_recording(recs, "c.json", url="https://api.x.ai/v1/responses", tags=["provider:x"])
            # localhost.example.com must NOT count as loopback.
            _write_recording(recs, "d.json", url="http://localhost.example.com/v1/chat/completions")
            # Explicit alias moonshot -> moonshotai succeeds.
            _write_recording(recs, "e.json", url="https://api.moonshot.ai/v1/chat/completions", tags=["provider:moonshot"])
            # Allowlisted google/OpenAiChat compatible endpoint succeeds.
            _write_recording(
                recs,
                "f.json",
                url="https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
                tags=["provider:google"],
            )
            # Real loopback hosts are bucketed as localhost.
            _write_recording(recs, "g.json", url="http://[::1]:8080/v1/chat/completions")
            # Dynamic cloud provider is bucketed in separate_rows.
            _write_recording(recs, "h.json", url="https://my.openai.azure.com/v1/chat/completions", tags=["provider:azure"])

            rows = [
                _core_row("a.json", "OpenAiResponses"),
                _core_row("b.json", "OpenAiChat"),
                _core_row("c.json", "OpenAiResponses"),
                _core_row("d.json", "OpenAiChat"),
                _core_row("e.json", "OpenAiChat"),
                _core_row("f.json", "OpenAiChat"),
                _core_row("g.json", "OpenAiChat"),
                _core_row("h.json", "OpenAiChat"),
            ]
            stats = pp.check_rows([self.openai_chat, self.xai, self.moonshot, self.google], rows, recs)
            self.assertEqual(stats["matched_rows"], 1)
            self.assertEqual(stats["compatible_rows"], {"google/OpenAiChat": 1})
            self.assertEqual(stats["separate_rows"], {"Azure": 1, "localhost": 1})
            self.assertEqual(stats["unmatched_rows"], 4)
            self.assertEqual(len(stats["failures"]), 4)

    def test_content_type_beta_tokens_and_bidirectional_http_errors(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            recs = pathlib.Path(tmp)
            _write_recording(
                recs,
                "missing_ct.json",
                url="https://api.openai.com/v1/chat/completions",
                headers={},
                tags=["provider:openai"],
            )
            _write_recording(
                recs,
                "jsonp.json",
                url="https://api.openai.com/v1/chat/completions",
                headers={"content-type": "application/jsonp"},
                tags=["provider:openai"],
            )
            _write_recording(
                recs,
                "charset.json",
                url="https://api.openai.com/v1/chat/completions",
                headers={"content-type": "application/json; charset=utf-8"},
                tags=["provider:openai"],
            )
            _write_recording(
                recs,
                "stale_err.json",
                url="https://api.openai.com/v1/chat/completions",
                status=200,
                tags=["provider:openai"],
            )
            _write_recording(
                recs,
                "redirect.json",
                url="https://api.openai.com/v1/chat/completions",
                status=302,
                tags=["provider:openai"],
            )
            _write_recording(
                recs,
                "beta_second.json",
                url="https://api.anthropic.com/v1/messages?beta=true",
                headers={
                    "content-type": "application/json",
                    "anthropic-version": "2023-06-01",
                    "anthropic-beta": "other-beta, beta-1",
                },
                tags=["provider:anthropic"],
            )
            _write_recording(
                recs,
                "beta_omitted.json",
                url="https://api.anthropic.com/v1/messages?beta=true",
                headers={"content-type": "application/json"},
                tags=["provider:anthropic"],
            )
            rows = [
                _core_row("missing_ct.json", "OpenAiChat"),
                _core_row("jsonp.json", "OpenAiChat"),
                _core_row("charset.json", "OpenAiChat"),
                _core_row("stale_err.json", "OpenAiChat", status=500, is_http_error=True, chunks=[]),
                _core_row("redirect.json", "OpenAiChat"),
                _core_row("beta_second.json", "Anthropic"),
                _core_row("beta_omitted.json", "Anthropic"),
            ]
            stats = pp.check_rows([self.openai_chat, self.anthropic], rows, recs)
            self.assertEqual(stats["verified_content_type"], 5)
            self.assertEqual(stats["verified_beta"], 1)
            self.assertEqual(stats["omitted_default_beta"], 1)
            self.assertEqual(stats["omitted_default_version"], 1)
            self.assertEqual(len(stats["failures"]), 4)
            joined = "\n".join(stats["failures"])
            self.assertIn("missing_ct.json#0: missing content-type", joined)
            self.assertIn("jsonp.json#0: unexpected content-type", joined)
            self.assertIn("stale_err.json#0: unexpected HTTP error marker", joined)
            self.assertIn("redirect.json#0: unexpected response.status=302", joined)

    def test_multi_token_default_beta_header_compares_trimmed_tokens(self) -> None:
        multi = pp.Preset(
            "anthropic",
            "Anthropic",
            "https://api.anthropic.com/v1",
            "ApiKeyHeader",
            "2023-06-01",
            "beta-a, beta-b",
        )
        with tempfile.TemporaryDirectory() as tmp:
            recs = pathlib.Path(tmp)
            _write_recording(
                recs,
                "exact.json",
                url="https://api.anthropic.com/v1/messages?beta=true",
                headers={
                    "content-type": "application/json",
                    "anthropic-version": "2023-06-01",
                    "anthropic-beta": "beta-a,beta-b",
                },
                tags=["provider:anthropic"],
            )
            _write_recording(
                recs,
                "superset.json",
                url="https://api.anthropic.com/v1/messages?beta=true",
                headers={
                    "content-type": "application/json",
                    "anthropic-version": "2023-06-01",
                    "anthropic-beta": "beta-b, extra-beta, beta-a",
                },
                tags=["provider:anthropic"],
            )
            _write_recording(
                recs,
                "partial.json",
                url="https://api.anthropic.com/v1/messages?beta=true",
                headers={
                    "content-type": "application/json",
                    "anthropic-version": "2023-06-01",
                    "anthropic-beta": "beta-a",
                },
                tags=["provider:anthropic"],
            )
            rows = [
                _core_row("exact.json", "Anthropic"),
                _core_row("superset.json", "Anthropic"),
                _core_row("partial.json", "Anthropic"),
            ]
            stats = pp.check_rows([multi], rows, recs)
            self.assertEqual(stats["verified_beta"], 2)
            self.assertEqual(stats["failures"], ["partial.json#0: anthropic-beta mismatch provider=anthropic"])

    def test_load_core_rows_rejects_duplicates_and_cli_uses_providers_src(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            idx = root / "index.jsonl"
            line = json.dumps({"path": "a.json", "protocol": "OpenAiChat", "interaction": 0, "chunks": [0]})
            idx.write_text(f"{line}\n{line}\n", encoding="utf-8")
            with self.assertRaises(pp.CliError):
                pp.load_core_rows(idx)

            # Duplicate --presets alias was removed; --providers-src is canonical.
            with redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as ctx:
                pp.main(["--recordings-dir", str(root), "--presets", "x.blood"])
            self.assertEqual(ctx.exception.code, 2)

            # Coverage-count drift exits 1 even when a row matches cleanly.
            _write_recording(root, "a.json", url="https://api.openai.com/v1/chat/completions", tags=["provider:openai"])
            idx.write_text(f"{line}\n", encoding="utf-8")
            out, err = io.StringIO(), io.StringIO()
            with (
                mock.patch.object(pp, "EXPECTED_CORE_ROWS", 1),
                mock.patch.object(pp, "EXPECTED_MATCHED_ROWS", 2),
                mock.patch.object(pp, "EXPECTED_SEPARATE_ROWS", 0),
                mock.patch.object(pp, "EXPECTED_COMPATIBLE_ROWS", 0),
                redirect_stdout(out),
                redirect_stderr(err),
            ):
                code = pp.main(
                    [
                        "--recordings-dir",
                        str(root),
                        "--providers-src",
                        str(REPO_ROOT / "src" / "providers.blood"),
                        "--index",
                        str(idx),
                    ]
                )
            self.assertEqual(code, 1)
            self.assertIn("matched rows=1 expected=2", err.getvalue())


if __name__ == "__main__":
    unittest.main()
