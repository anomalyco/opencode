#!/usr/bin/env python3
"""Check core recording URLs/headers/errors against static provider presets.

Parses `AuthStyle`, `ProviderPreset` (including field types and defaults), and
`AIP_PRESETS` (plus string constants from `src/providers.blood` and sibling
`src/transport.blood`) and verifies every one of the 355 core recording
interactions in `oracle/index.jsonl` against the matching static preset:
request URL base, protocol endpoint path and query string, method,
`Content-Type` media type, observable protocol/auth headers, and bidirectional
HTTP error status markers.

Recordings produced by `@opencode/http-recorder` redact auth headers and omit
headers outside `allowRequestHeaders`; absent auth and default Anthropic
headers are reported separately as unobservable rather than verified.  Only
explicitly allowlisted dynamic-URL/cloud providers, loopback URLs, and
compatible custom endpoints are exempt from preset matching; unknown or
unmatched rows fail closed, and exact matched/separate/compatible row counts
are pinned.

Exit codes:
  0  Every preset-covered core row matched and all coverage counts held.
  1  Endpoint/protocol/header/error mismatch, unmatched row, or coverage drift.
  2  CLI usage, environment, I/O, or preset/index parse error.
"""

from __future__ import annotations

import argparse
import collections
import dataclasses
import json
import pathlib
import re
import sys
import urllib.parse
from typing import Any

CORE_PROTOCOLS: tuple[str, ...] = (
    "OpenAiChat",
    "OpenAiResponses",
    "Anthropic",
    "Google",
)
CORE_PROTOCOL_SET: frozenset[str] = frozenset(CORE_PROTOCOLS)

EXPECTED_CORE_ROWS = 355
EXPECTED_MATCHED_ROWS = 287
EXPECTED_SEPARATE_ROWS = 66
EXPECTED_COMPATIBLE_ROWS = 2

AUTH_HEADER_NAMES: dict[str, str | None] = {
    "Unauthenticated": None,
    "Bearer": "authorization",
    "ApiKeyHeader": "x-api-key",
    "XGoogApiKey": "x-goog-api-key",
}
AUTH_STYLES: frozenset[str] = frozenset(AUTH_HEADER_NAMES)
PRESET_HEADER_NAMES: frozenset[str] = frozenset(
    name for name in AUTH_HEADER_NAMES.values() if name is not None
)

# Explicit recording `provider:` tag aliases (e.g. upstream `moonshot.ts` sets
# `metadataKey: "moonshot"` while the canonical preset id is `moonshotai`).
PROVIDER_TAG_ALIASES: dict[str, str] = {
    "moonshot": "moonshotai",
}

DYNAMIC_CLOUD_PROVIDERS: dict[str, str] = {
    "alibaba": "Alibaba",
    "amazon-bedrock": "Bedrock",
    "azure": "Azure",
    "cloudflare-ai-gateway": "Cloudflare",
    "cloudflare-workers-ai": "Cloudflare",
    "google-vertex": "Vertex",
}

# Explicit allowlist of non-preset compatible endpoints for providers that have
# a static preset on a different protocol.
COMPATIBLE_ENDPOINTS: dict[tuple[str, str], str] = {
    (
        "google",
        "OpenAiChat",
    ): "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
}

LOOPBACK_HOSTS: frozenset[str] = frozenset({"localhost", "127.0.0.1", "::1"})

_REQUIRED_STRUCT_FIELDS: dict[str, str] = {
    "id": "str",
    "protocol": "Protocol",
    "base_url": "str",
    "auth": "AuthStyle",
    "default_version_header": "str",
    "default_beta_header": "str",
}

_CONST_RE = re.compile(
    r'^\s*(?:(?:pub|priv)\s+)?const\s+([A-Za-z_][A-Za-z0-9_]*)\s*:\s*str\s*=\s*"((?:\\.|[^"\\])*)"\s*$',
    re.MULTILINE,
)
_AUTH_ENUM_RE = re.compile(r"\b(?:(?:pub|priv)\s+)?enum\s+AuthStyle\s*\{")
_STRUCT_RE = re.compile(r"\b(?:(?:pub|priv)\s+)?struct\s+ProviderPreset\s*\{")
_STRUCT_FIELD_RE = re.compile(
    r"^(?:(?:pub|priv)\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*:\s*([A-Za-z_][A-Za-z0-9_]*)(?:\s*=\s*(.+))?$",
    re.DOTALL,
)
_PRESETS_RE = re.compile(
    r"\b(?:(?:pub|priv)\s+)?const\s+AIP_PRESETS\s*:\s*\[\s*ProviderPreset\s*;\s*(\d+)\s*\]\s*=\s*\["
)
_ENTRY_FIELD_RE = re.compile(r"^([A-Za-z_][A-Za-z0-9_]*)\s*:\s*(.+)$", re.DOTALL)
_ENUM_REF_RE = re.compile(r"^(?:([A-Za-z_][A-Za-z0-9_]*))?\.([A-Za-z_][A-Za-z0-9_]*)$")
_IDENT_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
# Single RFC 3986 percent-encoded path segment produced by `ait_encode_google_model`.
_GOOGLE_MODEL_SEG_RE = re.compile(r"^(?:[A-Za-z0-9._~-]|%[0-9A-Fa-f]{2})+$")


class CliError(Exception):
    """Raised for parse, environment, or I/O problems (exit 2)."""


@dataclasses.dataclass(frozen=True)
class _EnumRef:
    type_name: str | None
    variant: str


@dataclasses.dataclass(frozen=True)
class Preset:
    id: str
    protocol: str
    base_url: str
    auth: str
    default_version_header: str
    default_beta_header: str


@dataclasses.dataclass(frozen=True)
class CoreRow:
    path: str
    protocol: str
    interaction: int
    status: int | None
    is_http_error: bool
    index_row: dict[str, Any]


def _decode_string_literal(raw: str) -> str:
    try:
        value = json.loads(f'"{raw}"')
    except json.JSONDecodeError as exc:
        raise CliError(f"invalid string literal in providers.blood: {exc.msg}") from exc
    if not isinstance(value, str):
        raise CliError("string literal did not decode to a string")
    return value


def _parse_const_strings(text: str, into: dict[str, str]) -> None:
    for match in _CONST_RE.finditer(text):
        into[match.group(1)] = _decode_string_literal(match.group(2))


def _strip_comments(text: str) -> str:
    """Remove // line comments outside double-quoted strings."""
    out: list[str] = []
    in_string = False
    escaped = False
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        if in_string:
            out.append(ch)
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_string = False
            i += 1
            continue
        if ch == '"':
            in_string = True
            out.append(ch)
            i += 1
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "/":
            while i < n and text[i] != "\n":
                i += 1
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def _find_matching(text: str, open_index: int, open_ch: str, close_ch: str) -> int:
    depth = 0
    in_string = False
    escaped = False
    i = open_index
    n = len(text)
    while i < n:
        ch = text[i]
        if in_string:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_string = False
            i += 1
            continue
        if ch == '"':
            in_string = True
        elif ch == open_ch:
            depth += 1
        elif ch == close_ch:
            depth -= 1
            if depth == 0:
                return i
        i += 1
    raise CliError(f"unbalanced {open_ch}{close_ch} in providers.blood")


def _split_top_level_commas(body: str) -> list[str]:
    """Split a brace/bracket body on top-level commas outside strings."""
    items: list[str] = []
    start = 0
    depth = 0
    in_string = False
    escaped = False
    for i, ch in enumerate(body):
        if in_string:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_string = False
            continue
        if ch == '"':
            in_string = True
        elif ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth -= 1
            if depth < 0:
                raise CliError("unbalanced delimiter in providers.blood")
        elif ch == "," and depth == 0:
            item = body[start:i].strip()
            if not item:
                raise CliError("empty comma-separated item in providers.blood")
            items.append(item)
            start = i + 1
    if in_string or depth != 0:
        raise CliError("unterminated string or delimiter in providers.blood")
    tail = body[start:].strip()
    if tail:
        items.append(tail)
    return items


def _parse_field_value(raw: str, constants: dict[str, str]) -> Any:
    value = raw.strip()
    if not value:
        raise CliError("empty field value in providers.blood")
    if len(value) >= 2 and value.startswith('"') and value.endswith('"'):
        return _decode_string_literal(value[1:-1])
    if value.startswith('"') or value.endswith('"'):
        raise CliError("unterminated string literal in providers.blood")
    enum_match = _ENUM_REF_RE.fullmatch(value)
    if enum_match is not None:
        return _EnumRef(type_name=enum_match.group(1), variant=enum_match.group(2))
    if value == "true":
        return True
    if value == "false":
        return False
    if re.fullmatch(r"-?\d+", value):
        return int(value)
    if value in constants:
        return constants[value]
    raise CliError(f"unknown value in providers.blood: {value}")


def _coerce_typed_value(field: str, expected_type: str, value: Any, context: str) -> Any:
    if expected_type == "str":
        if not isinstance(value, str):
            raise CliError(f"{context}: field {field} must be str")
        return value
    if expected_type == "bool":
        if not isinstance(value, bool):
            raise CliError(f"{context}: field {field} must be bool")
        return value
    if expected_type == "Protocol":
        if (
            not isinstance(value, _EnumRef)
            or value.type_name not in (None, "Protocol")
            or value.variant not in CORE_PROTOCOL_SET
        ):
            raise CliError(f"{context}: field {field} has invalid Protocol value")
        return value.variant
    if expected_type == "AuthStyle":
        if (
            not isinstance(value, _EnumRef)
            or value.type_name not in (None, "AuthStyle")
            or value.variant not in AUTH_STYLES
        ):
            raise CliError(f"{context}: field {field} has invalid AuthStyle value")
        return value.variant
    raise CliError(f"{context}: unsupported ProviderPreset field type {expected_type!r} for {field}")


def _verify_auth_style_enum(text: str) -> None:
    match = _AUTH_ENUM_RE.search(text)
    if match is None:
        raise CliError("AuthStyle enum not found in providers.blood")
    open_brace = match.end() - 1
    close_brace = _find_matching(text, open_brace, "{", "}")
    variants: set[str] = set()
    for item in _split_top_level_commas(text[open_brace + 1 : close_brace]):
        if not _IDENT_RE.fullmatch(item):
            raise CliError(f"malformed AuthStyle variant in providers.blood: {item!r}")
        variants.add(item)
    if variants != AUTH_STYLES:
        raise CliError(
            f"AuthStyle variants drifted from AUTH_HEADER_NAMES: {sorted(variants)} vs {sorted(AUTH_STYLES)}"
        )


def _parse_preset_schema(
    text: str, constants: dict[str, str]
) -> tuple[dict[str, str], dict[str, Any]]:
    """Derive `ProviderPreset` field types and default values from `src/providers.blood`."""
    match = _STRUCT_RE.search(text)
    if match is None:
        raise CliError("ProviderPreset struct not found in providers.blood")
    open_brace = match.end() - 1
    close_brace = _find_matching(text, open_brace, "{", "}")
    field_types: dict[str, str] = {}
    field_defaults: dict[str, Any] = {}
    for item in _split_top_level_commas(text[open_brace + 1 : close_brace]):
        fmatch = _STRUCT_FIELD_RE.fullmatch(item)
        if fmatch is None:
            raise CliError("malformed field in ProviderPreset struct")
        name, ftype, raw_default = fmatch.group(1), fmatch.group(2), fmatch.group(3)
        if name in field_types:
            raise CliError(f"duplicate field {name} in ProviderPreset struct")
        field_types[name] = ftype
        if raw_default is not None:
            parsed_default = _parse_field_value(raw_default, constants)
            field_defaults[name] = _coerce_typed_value(
                name, ftype, parsed_default, "ProviderPreset default"
            )
    for req_name, req_type in _REQUIRED_STRUCT_FIELDS.items():
        if field_types.get(req_name) != req_type:
            raise CliError(
                f"ProviderPreset struct missing required field {req_name}: {req_type}"
            )
    return field_types, field_defaults


def _parse_preset_body(body: str, constants: dict[str, str]) -> dict[str, Any]:
    fields: dict[str, Any] = {}
    for item in _split_top_level_commas(body):
        match = _ENTRY_FIELD_RE.fullmatch(item)
        if match is None:
            raise CliError("malformed field in AIP_PRESETS entry")
        key = match.group(1)
        if key in fields:
            raise CliError(f"duplicate field {key} in AIP_PRESETS entry")
        fields[key] = _parse_field_value(match.group(2), constants)
    return fields


def parse_presets(providers_src: pathlib.Path) -> list[Preset]:
    """Parse `ProviderPreset` schema and `AIP_PRESETS` from `src/providers.blood`."""
    try:
        text = _strip_comments(providers_src.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError) as exc:
        raise CliError(f"failed to read presets: {exc}") from exc
    constants: dict[str, str] = {}
    transport_path = providers_src.parent / "transport.blood"
    if transport_path.is_file():
        try:
            transport_text = _strip_comments(transport_path.read_text(encoding="utf-8"))
            _parse_const_strings(transport_text, constants)
        except (OSError, UnicodeDecodeError) as exc:
            raise CliError(f"failed to read transport constants: {exc}") from exc
    _parse_const_strings(text, constants)

    _verify_auth_style_enum(text)
    field_types, field_defaults = _parse_preset_schema(text, constants)

    match = _PRESETS_RE.search(text)
    if match is None:
        raise CliError("AIP_PRESETS table not found in providers.blood")
    expected_count = int(match.group(1))
    open_bracket = match.end() - 1
    close_bracket = _find_matching(text, open_bracket, "[", "]")
    block = text[open_bracket + 1 : close_bracket]

    raw_presets: list[dict[str, Any]] = []
    for item in _split_top_level_commas(block):
        if not item.startswith("ProviderPreset"):
            raise CliError("unexpected entry in AIP_PRESETS (expected ProviderPreset { ... })")
        rest = item[len("ProviderPreset") :].lstrip()
        if not rest.startswith("{") or not rest.endswith("}"):
            raise CliError("malformed ProviderPreset entry in AIP_PRESETS")
        if _find_matching(rest, 0, "{", "}") != len(rest) - 1:
            raise CliError("trailing tokens after ProviderPreset entry in AIP_PRESETS")
        raw_presets.append(_parse_preset_body(rest[1:-1], constants))

    if len(raw_presets) != expected_count:
        raise CliError(
            f"AIP_PRESETS declared {expected_count} entries but parsed {len(raw_presets)}"
        )

    presets: list[Preset] = []
    seen_pairs: set[tuple[str, str]] = set()
    previous_id = ""
    for index, fields in enumerate(raw_presets, start=1):
        unknown = sorted(set(fields) - set(field_types))
        if unknown:
            raise CliError(f"AIP_PRESETS entry #{index} has unknown field(s): {', '.join(unknown)}")
        resolved: dict[str, Any] = {}
        for fname, ftype in field_types.items():
            if fname in fields:
                resolved[fname] = _coerce_typed_value(
                    fname, ftype, fields[fname], f"AIP_PRESETS entry #{index}"
                )
            elif fname in field_defaults:
                resolved[fname] = field_defaults[fname]
            else:
                raise CliError(f"AIP_PRESETS entry #{index} missing required field {fname}")
        provider_id: str = resolved["id"]
        protocol: str = resolved["protocol"]
        base_url: str = resolved["base_url"]
        if not provider_id:
            raise CliError(f"AIP_PRESETS entry #{index} has empty id")
        if not base_url:
            raise CliError(f"ProviderPreset {provider_id!r} has empty base_url")
        if provider_id < previous_id:
            raise CliError("AIP_PRESETS ids are not sorted ascending")
        previous_id = provider_id
        pair = (provider_id, protocol)
        if pair in seen_pairs:
            raise CliError(f"duplicate ProviderPreset for {provider_id}/{protocol}")
        seen_pairs.add(pair)
        presets.append(
            Preset(
                id=provider_id,
                protocol=protocol,
                base_url=base_url,
                auth=resolved["auth"],
                default_version_header=resolved["default_version_header"],
                default_beta_header=resolved["default_beta_header"],
            )
        )
    if not presets:
        raise CliError("AIP_PRESETS is empty")
    return presets


def load_core_rows(index_path: pathlib.Path) -> list[CoreRow]:
    try:
        text = index_path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        raise CliError(f"failed to read index: {exc}") from exc
    rows: list[CoreRow] = []
    seen_keys: set[tuple[str, int]] = set()
    for lineno, raw in enumerate(text.splitlines(), start=1):
        line = raw.strip()
        if not line:
            continue
        try:
            obj = json.loads(line)
        except json.JSONDecodeError as exc:
            raise CliError(f"index line {lineno}: invalid JSON: {exc.msg}") from exc
        if not isinstance(obj, dict):
            raise CliError(f"index line {lineno}: expected object")
        proto = obj.get("protocol")
        if not isinstance(proto, str):
            raise CliError(f"index line {lineno}: missing protocol")
        if proto not in CORE_PROTOCOL_SET:
            if proto.startswith("unsupported:"):
                continue
            raise CliError(f"index line {lineno}: unknown protocol")
        rel = obj.get("path")
        idx = obj.get("interaction")
        if not isinstance(rel, str) or not rel:
            raise CliError(f"index line {lineno}: invalid path")
        if isinstance(idx, bool) or not isinstance(idx, int) or idx < 0:
            raise CliError(f"index line {lineno}: invalid interaction")
        key = (rel, idx)
        if key in seen_keys:
            raise CliError(f"index line {lineno}: duplicate core row")
        seen_keys.add(key)
        status = obj.get("status")
        if status is not None and (isinstance(status, bool) or not isinstance(status, int)):
            raise CliError(f"index line {lineno}: invalid status")
        is_http_error = obj.get("is_http_error", False)
        if not isinstance(is_http_error, bool):
            raise CliError(f"index line {lineno}: invalid is_http_error")
        rows.append(
            CoreRow(
                path=rel,
                protocol=proto,
                interaction=idx,
                status=status,
                is_http_error=is_http_error,
                index_row=obj,
            )
        )
    return rows


def _url_parts(url: str) -> tuple[str, str, str, str, str] | None:
    try:
        parsed = urllib.parse.urlsplit(url)
    except ValueError:
        return None
    if not parsed.scheme or not parsed.netloc:
        return None
    return parsed.scheme.lower(), parsed.netloc.lower(), parsed.path, parsed.query, parsed.fragment


def _is_loopback_url(url: str) -> bool:
    try:
        parsed = urllib.parse.urlsplit(url)
    except ValueError:
        return False
    return parsed.hostname in LOOPBACK_HOSTS


def _url_within_base(url: str, base_url: str) -> bool:
    parts = _url_parts(url)
    base = _url_parts(base_url)
    if parts is None or base is None:
        return False
    scheme, netloc, path, _, _ = parts
    base_scheme, base_netloc, base_path, _, _ = base
    if scheme != base_scheme or netloc != base_netloc:
        return False
    base_path = base_path.rstrip("/")
    if base_path and not (path == base_path or path.startswith(base_path + "/")):
        return False
    return True


def _url_matches_exact(url: str, expected_url: str) -> bool:
    parts = _url_parts(url)
    expected = _url_parts(expected_url)
    return parts is not None and expected is not None and parts == expected


def _endpoint_matches(preset: Preset, url: str) -> bool:
    parts = _url_parts(url)
    base = _url_parts(preset.base_url)
    if parts is None or base is None:
        return False
    scheme, netloc, path, query, fragment = parts
    base_scheme, base_netloc, base_path, base_query, base_fragment = base
    if fragment or base_query or base_fragment:
        return False
    if scheme != base_scheme or netloc != base_netloc:
        return False
    if not path.startswith(base_path + "/"):
        return False
    rest = path[len(base_path) :]
    if preset.protocol == "OpenAiChat":
        return rest == "/chat/completions" and query == ""
    if preset.protocol == "OpenAiResponses":
        return rest == "/responses" and query == ""
    if preset.protocol == "Anthropic":
        expected_query = "beta=true" if preset.id == "anthropic" else ""
        return rest == "/messages" and query == expected_query
    if preset.protocol == "Google":
        prefix = "/models/"
        suffix = ":streamGenerateContent"
        if query != "alt=sse" or not rest.startswith(prefix) or not rest.endswith(suffix):
            return False
        model_seg = rest[len(prefix) : -len(suffix)]
        if model_seg in ("", ".", ".."):
            return False
        return _GOOGLE_MODEL_SEG_RE.fullmatch(model_seg) is not None
    return False


def _expected_endpoint(preset: Preset) -> str:
    base = preset.base_url
    if preset.protocol == "OpenAiChat":
        return f"{base}/chat/completions"
    if preset.protocol == "OpenAiResponses":
        return f"{base}/responses"
    if preset.protocol == "Anthropic":
        suffix = "?beta=true" if preset.id == "anthropic" else ""
        return f"{base}/messages{suffix}"
    return f"{base}/models/<model>:streamGenerateContent?alt=sse"


def _headers_lower(raw: Any) -> dict[str, str]:
    result: dict[str, str] = {}
    if not isinstance(raw, dict):
        return result
    for key, value in raw.items():
        if isinstance(key, str):
            result[key.lower()] = str(value)
    return result


def _is_json_content_type(value: str) -> bool:
    media_type = value.split(";", 1)[0].strip().lower()
    return media_type == "application/json"


def _resolve_provider(
    presets: list[Preset],
    provider_tag: str | None,
    url: str,
    protocol: str,
) -> str | None:
    if provider_tag:
        return PROVIDER_TAG_ALIASES.get(provider_tag, provider_tag)
    best: tuple[int, str] | None = None
    for preset in presets:
        if preset.protocol != protocol:
            continue
        if not _url_within_base(url, preset.base_url):
            continue
        base_parts = _url_parts(preset.base_url)
        length = len(base_parts[2].rstrip("/")) if base_parts is not None else 0
        if best is None or length > best[0]:
            best = (length, preset.id)
    return best[1] if best is not None else None


def check_rows(
    presets: list[Preset],
    rows: list[CoreRow],
    recordings_dir: pathlib.Path,
) -> dict[str, Any]:
    """Verify core rows against presets and return stats plus failure list."""
    by_id: dict[str, list[Preset]] = collections.defaultdict(list)
    for preset in presets:
        by_id[preset.id].append(preset)

    failures: list[str] = []
    matched_rows = 0
    unmatched_rows = 0
    matched_files: set[str] = set()
    preset_counts: collections.Counter[str] = collections.Counter()
    preset_files: dict[str, set[str]] = collections.defaultdict(set)
    separate_rows: collections.Counter[str] = collections.Counter()
    separate_files: dict[str, set[str]] = collections.defaultdict(set)
    compatible_rows: collections.Counter[str] = collections.Counter()
    compatible_files: dict[str, set[str]] = collections.defaultdict(set)

    verified_endpoints = 0
    verified_methods = 0
    verified_content_type = 0
    verified_anthropic_version = 0
    verified_beta = 0
    omitted_default_version = 0
    omitted_default_beta = 0
    auth_present_verified = 0
    auth_redacted = 0
    errors_verified = 0
    errors_seen = 0

    grouped: dict[str, list[CoreRow]] = collections.defaultdict(list)
    for row in rows:
        grouped[row.path].append(row)

    for rel in sorted(grouped):
        try:
            doc = json.loads((recordings_dir / rel).read_text(encoding="utf-8"))
        except (OSError, UnicodeDecodeError, json.JSONDecodeError) as exc:
            failures.append(f"{rel}: failed to read recording: {exc}")
            continue
        if not isinstance(doc, dict):
            failures.append(f"{rel}: recording root is not an object")
            continue
        metadata = doc.get("metadata")
        tags = metadata.get("tags") if isinstance(metadata, dict) else None
        provider_tag: str | None = None
        if isinstance(tags, list):
            for tag in tags:
                if isinstance(tag, str) and tag.startswith("provider:"):
                    provider_tag = tag.split(":", 1)[1]
                    break
        interactions = doc.get("interactions")
        if not isinstance(interactions, list):
            failures.append(f"{rel}: missing interactions list")
            continue

        for row in sorted(grouped[rel], key=lambda r: r.interaction):
            if row.interaction >= len(interactions):
                failures.append(
                    f"{rel}#{row.interaction}: interaction index out of range"
                )
                continue
            interaction = interactions[row.interaction]
            if not isinstance(interaction, dict):
                failures.append(f"{rel}#{row.interaction}: interaction is not an object")
                continue
            request = interaction.get("request")
            response = interaction.get("response")
            if not isinstance(request, dict) or not isinstance(response, dict):
                failures.append(f"{rel}#{row.interaction}: missing request/response")
                continue
            url = request.get("url")
            if not isinstance(url, str) or not url:
                failures.append(f"{rel}#{row.interaction}: missing request.url")
                continue
            provider_id = _resolve_provider(presets, provider_tag, url, row.protocol)
            provider_presets = by_id.get(provider_id, []) if provider_id else []
            preset = next(
                (p for p in provider_presets if p.protocol == row.protocol),
                None,
            )

            if preset is None:
                compat_url = (
                    COMPATIBLE_ENDPOINTS.get((provider_id, row.protocol))
                    if provider_id is not None and provider_id in by_id
                    else None
                )
                if compat_url is not None and _url_matches_exact(url, compat_url):
                    key = f"{provider_id}/{row.protocol}"
                    compatible_rows[key] += 1
                    compatible_files[key].add(rel)
                elif provider_id in DYNAMIC_CLOUD_PROVIDERS:
                    bucket = DYNAMIC_CLOUD_PROVIDERS[provider_id]
                    separate_rows[bucket] += 1
                    separate_files[bucket].add(rel)
                elif _is_loopback_url(url):
                    separate_rows["localhost"] += 1
                    separate_files["localhost"].add(rel)
                else:
                    unmatched_rows += 1
                    label = provider_id or "unknown"
                    failures.append(
                        f"{rel}#{row.interaction}: unmatched preset provider={label} "
                        f"protocol={row.protocol}"
                    )
                continue

            matched_rows += 1
            matched_files.add(rel)
            key = f"{preset.id}/{preset.protocol}"
            preset_counts[key] += 1
            preset_files[key].add(rel)

            method = str(request.get("method", "")).upper()
            if method == "POST":
                verified_methods += 1
            else:
                failures.append(
                    f"{rel}#{row.interaction}: method={method or 'missing'} expected=POST"
                )
            if _endpoint_matches(preset, url):
                verified_endpoints += 1
            else:
                failures.append(
                    f"{rel}#{row.interaction}: endpoint mismatch provider={preset.id} "
                    f"protocol={preset.protocol} expected={_expected_endpoint(preset)}"
                )

            headers = _headers_lower(request.get("headers"))
            content_type = headers.get("content-type")
            if content_type is None:
                failures.append(
                    f"{rel}#{row.interaction}: missing content-type for {preset.id}/{preset.protocol}"
                )
            elif _is_json_content_type(content_type):
                verified_content_type += 1
            else:
                failures.append(
                    f"{rel}#{row.interaction}: unexpected content-type for {preset.id}/{preset.protocol}"
                )

            expected_auth = AUTH_HEADER_NAMES[preset.auth]
            present_auth = sorted(name for name in PRESET_HEADER_NAMES if name in headers)
            if present_auth:
                if expected_auth is None:
                    failures.append(
                        f"{rel}#{row.interaction}: unexpected auth header for auth=Unauthenticated preset"
                    )
                elif present_auth != [expected_auth]:
                    failures.append(
                        f"{rel}#{row.interaction}: auth header mismatch provider={preset.id} "
                        f"expected={expected_auth}"
                    )
                else:
                    value = headers[expected_auth]
                    if preset.auth == "Bearer" and (
                        not value.startswith("Bearer ") or len(value) <= len("Bearer ")
                    ):
                        failures.append(
                            f"{rel}#{row.interaction}: malformed Bearer auth header"
                        )
                    else:
                        auth_present_verified += 1
            else:
                auth_redacted += 1

            if preset.protocol == "Anthropic":
                version_value = headers.get("anthropic-version")
                if version_value is not None:
                    if (
                        preset.default_version_header
                        and version_value != preset.default_version_header
                    ):
                        failures.append(
                            f"{rel}#{row.interaction}: anthropic-version mismatch provider={preset.id}"
                        )
                    elif preset.default_version_header:
                        verified_anthropic_version += 1
                    else:
                        failures.append(
                            f"{rel}#{row.interaction}: unexpected anthropic-version header provider={preset.id}"
                        )
                elif preset.default_version_header:
                    omitted_default_version += 1

                beta_value = headers.get("anthropic-beta")
                if beta_value is not None:
                    tokens = {tok.strip() for tok in beta_value.split(",") if tok.strip()}
                    if preset.default_beta_header:
                        expected_tokens = {
                            tok.strip()
                            for tok in preset.default_beta_header.split(",")
                            if tok.strip()
                        }
                        if expected_tokens and expected_tokens.issubset(tokens):
                            verified_beta += 1
                        else:
                            failures.append(
                                f"{rel}#{row.interaction}: anthropic-beta mismatch provider={preset.id}"
                            )
                    else:
                        failures.append(
                            f"{rel}#{row.interaction}: unexpected anthropic-beta header provider={preset.id}"
                        )
                elif preset.default_beta_header:
                    omitted_default_beta += 1

            actual_status = response.get("status")
            if isinstance(actual_status, bool) or not isinstance(actual_status, int):
                failures.append(f"{rel}#{row.interaction}: missing/invalid response.status")
            elif 400 <= actual_status <= 599:
                errors_seen += 1
                if (
                    row.is_http_error
                    and row.status == actual_status
                    and isinstance(row.index_row.get("chunks"), list)
                    and row.index_row.get("chunks") == []
                ):
                    errors_verified += 1
                else:
                    failures.append(
                        f"{rel}#{row.interaction}: HTTP error marker mismatch status={actual_status}"
                    )
            elif 200 <= actual_status <= 299:
                if row.is_http_error or row.status is not None:
                    failures.append(
                        f"{rel}#{row.interaction}: unexpected HTTP error marker on status={actual_status}"
                    )
            else:
                failures.append(
                    f"{rel}#{row.interaction}: unexpected response.status={actual_status}"
                )

    return {
        "failures": failures,
        "matched_rows": matched_rows,
        "unmatched_rows": unmatched_rows,
        "matched_files": len(matched_files),
        "preset_counts": dict(sorted(preset_counts.items())),
        "preset_files": {k: len(v) for k, v in sorted(preset_files.items())},
        "separate_rows": dict(sorted(separate_rows.items())),
        "separate_files": {k: len(v) for k, v in sorted(separate_files.items())},
        "compatible_rows": dict(sorted(compatible_rows.items())),
        "compatible_files": {k: len(v) for k, v in sorted(compatible_files.items())},
        "verified_endpoints": verified_endpoints,
        "verified_methods": verified_methods,
        "verified_content_type": verified_content_type,
        "verified_anthropic_version": verified_anthropic_version,
        "verified_beta": verified_beta,
        "omitted_default_version": omitted_default_version,
        "omitted_default_beta": omitted_default_beta,
        "auth_present_verified": auth_present_verified,
        "auth_redacted": auth_redacted,
        "errors_seen": errors_seen,
        "errors_verified": errors_verified,
    }


def main(argv: list[str] | None = None) -> int:
    script_dir = pathlib.Path(__file__).resolve().parent
    repo_root = script_dir.parent
    parser = argparse.ArgumentParser(
        description="Verify core recordings against static provider presets in src/providers.blood."
    )
    parser.add_argument(
        "--recordings-dir",
        required=True,
        type=pathlib.Path,
        help="Directory containing @opencode/http-recorder v1 recording JSONs.",
    )
    parser.add_argument(
        "--providers-src",
        type=pathlib.Path,
        default=repo_root / "src" / "providers.blood",
        help="Path to src/providers.blood (default: repository src/providers.blood).",
    )
    parser.add_argument(
        "--index",
        type=pathlib.Path,
        default=repo_root / "oracle" / "index.jsonl",
        help="Path to oracle/index.jsonl (default: repository oracle/index.jsonl).",
    )
    parser.add_argument("--json", action="store_true", dest="as_json", help="Emit JSON summary.")
    args = parser.parse_args(argv)

    if not args.recordings_dir.is_dir():
        print(
            f"check_provider_parity: recordings dir not found: {args.recordings_dir}",
            file=sys.stderr,
        )
        return 2
    try:
        presets = parse_presets(args.providers_src)
        rows = load_core_rows(args.index)
        stats = check_rows(presets, rows, args.recordings_dir)
    except (CliError, OSError, ValueError) as exc:
        print(f"check_provider_parity: {exc}", file=sys.stderr)
        return 2

    separate_total = sum(stats["separate_rows"].values())
    compatible_total = sum(stats["compatible_rows"].values())
    contract_errors: list[str] = []
    if len(rows) != EXPECTED_CORE_ROWS:
        contract_errors.append(f"core rows={len(rows)} expected={EXPECTED_CORE_ROWS}")
    if stats["matched_rows"] != EXPECTED_MATCHED_ROWS:
        contract_errors.append(
            f"matched rows={stats['matched_rows']} expected={EXPECTED_MATCHED_ROWS}"
        )
    if separate_total != EXPECTED_SEPARATE_ROWS:
        contract_errors.append(
            f"separate rows={separate_total} expected={EXPECTED_SEPARATE_ROWS}"
        )
    if compatible_total != EXPECTED_COMPATIBLE_ROWS:
        contract_errors.append(
            f"compatible rows={compatible_total} expected={EXPECTED_COMPATIBLE_ROWS}"
        )
    if stats["matched_rows"] + separate_total + compatible_total + stats["unmatched_rows"] != len(rows):
        contract_errors.append("core row accounting mismatch")

    ok = not stats["failures"] and not contract_errors
    summary = {
        "ok": ok,
        "presets": len(presets),
        "providers": len({preset.id for preset in presets}),
        "core_rows": len(rows),
        "failures": stats["failures"],
        "contract_errors": contract_errors,
        **{k: v for k, v in stats.items() if k != "failures"},
    }
    if args.as_json:
        print(json.dumps(summary, indent=2, sort_keys=True))
        return 0 if ok else 1

    if contract_errors:
        for error in contract_errors:
            print(f"check_provider_parity: {error}", file=sys.stderr)
    if stats["failures"]:
        print(
            f"provider parity: FAIL (core rows={len(rows)} failures={len(stats['failures'])})"
        )
        for failure in stats["failures"][:25]:
            print(f"FAIL {failure}")
        if len(stats["failures"]) > 25:
            print(f"... and {len(stats['failures']) - 25} more failures")
        return 1
    if contract_errors:
        print(f"provider parity: FAIL (core rows={len(rows)} contract errors={len(contract_errors)})")
        return 1

    print(
        f"provider parity: OK (core rows={len(rows)}/{EXPECTED_CORE_ROWS} across "
        f"{len({r.path for r in rows})} files; presets={len(presets)} across "
        f"{len({p.id for p in presets})} providers; "
        f"matched={stats['matched_rows']}/{EXPECTED_MATCHED_ROWS} "
        f"separate={separate_total}/{EXPECTED_SEPARATE_ROWS} "
        f"compatible={compatible_total}/{EXPECTED_COMPATIBLE_ROWS})"
    )
    print(
        f"verified (observable): rows={stats['matched_rows']} files={stats['matched_files']} "
        f"endpoints={stats['verified_endpoints']} methods={stats['verified_methods']} "
        f"content-type={stats['verified_content_type']} "
        f"anthropic-version={stats['verified_anthropic_version']} "
        f"anthropic-beta={stats['verified_beta']} "
        f"auth-headers-present={stats['auth_present_verified']} "
        f"errors={stats['errors_verified']}/{stats['errors_seen']}"
    )
    print(
        "unobservable (redacted/omitted by recorder): "
        f"auth-redacted={stats['auth_redacted']} "
        f"omitted-default-anthropic-version={stats['omitted_default_version']} "
        f"omitted-default-anthropic-beta={stats['omitted_default_beta']}"
    )
    print("matched provider presets:")
    for key in sorted(stats["preset_counts"]):
        print(
            f"  {key}: rows={stats['preset_counts'][key]} "
            f"files={stats['preset_files'].get(key, 0)}"
        )
    if stats["separate_rows"]:
        print("separate dynamic-URL/cloud/loopback non-preset recordings:")
        for key in sorted(stats["separate_rows"]):
            print(
                f"  {key}: rows={stats['separate_rows'][key]} "
                f"files={stats['separate_files'].get(key, 0)}"
            )
    if stats["compatible_rows"]:
        print("separate allowlisted compatible recordings:")
        for key in sorted(stats["compatible_rows"]):
            print(
                f"  {key}: rows={stats['compatible_rows'][key]} "
                f"files={stats['compatible_files'].get(key, 0)}"
            )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
