# A10: URL hosts must be ASCII

TypeScript: `new URL` follows the WHATWG URL standard, which maps an international host name to
its punycode form with UTS 46. `https://bücher.example` parses as `https://xn--bcher-kva.example/`.

Rust: the `url` crate is built with the `idna_adapter` 1.0.0 stub (pinned in the root
`Cargo.toml`, used by `crates/api`), which turns IDNA off. A host with a non-ASCII character fails
to parse. A punycode host (`https://xn--bcher-kva.example`) and every ASCII host parse as before.

Every URL a user types goes through one parse boundary, `opencode_api::js::parse_url`, which
rejects a host that is not ASCII after percent-decoding before `url` sees it (the stub asserts on
some such hosts, for example `https://Bücher.example`). The message is "<url>: a host name must be
ASCII; write an international name in its punycode (xn--) form", from:

- any base URL given to `opencode_api::Client`;
- `auth login <url>`, `mcp add --url`, `session import <url>` and opening a link in the TUI;
- `--server` and `pair --url`, as a usage error: "Invalid value for flag --url: "<url>". Expected: a
  host name must be ASCII; ...";
- MCP and form URL fields (`format: uri`), in the CLI prompt and the TUI form.

A pasted `file://` path with a non-ASCII host stays as typed, as any other non-local host does.

URLs from other sources go through the same boundary (`parse_url`, `join_url` and `set_host`),
and `clippy.toml` forbids calling `url`'s parsers anywhere else:

- a service registration whose URL has a non-ASCII host is an error with the message above, and
  discovery treats it as not answering;
- a server URL with a non-ASCII host (`pair`, `/pair`) gets no link in the TUI, and in the CLI
  keeps the `<url>/auth/connect/<code>` fallback;
- a bare URL with a non-ASCII host in a user prompt stays plain text in the transcript;
- in a collapsed execute call, a URL argument with a non-ASCII host is no URL to `fitExecuteCallSummary`:
  it is cut like any other argument, keeping no host, and without another URL argument the summary stays whole
  and the row cuts it at its end;
- an ACP resource or link whose URI has a non-ASCII host is treated as an unparsable URI: its
  name comes from the last path segment, and an embedded text resource is labelled with the URI;
- an OTLP endpoint (`OTEL_EXPORTER_OTLP_ENDPOINT`) with a non-ASCII host exports nothing;
- a redirect whose `Location` has a non-ASCII host fails the request with the message above,
  where Bun's `fetch` follows it to the punycode host. Requests follow redirects in
  `opencode_api::transport::fetch`, which resolves `Location` with `join_url`; `clippy.toml`
  forbids reqwest's own `send` and `execute`. reqwest still resolves `Location` itself before it
  consults its redirect policy, so the root `Cargo.toml` turns off debug assertions in `idna` and
  `idna_adapter`; the result of that parse is discarded.

The stub also stops `url` from checking UTS 46 rules on punycode labels, so a malformed `xn--`
label parses where TypeScript rejects it; the server or DNS rejects it later.

`url` also differs from Bun's parser on URLs nobody types: `file:////x` and `file://h//x` lose empty path
segments, `zed://@` parses, a non-special URL with a host and an empty path gets no `/`, and an opaque path keeps a
space before `#` that Bun writes as `%20`.

Reason: dependency weight. Full IDNA pulls ICU4X into the build, 21 crates with 2 build scripts
and 4 proc macros, for host names that a user can write in punycode.
