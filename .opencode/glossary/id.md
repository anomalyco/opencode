# id Glossary

## Sources

- Existing product copy: `packages/ui/src/i18n/id.ts` and `packages/desktop/crates/opencode-i18n/locales/official/id.json`

## Do Not Translate (Locale Additions)

- `OpenCode` (preserve casing in prose; keep lowercase `opencode` only in commands, package names, paths, URLs, and code)
- `OpenCode Models`, `OpenCode Go`, `OpenCode Go Plus`, `OpenCode Go Teams`, `OpenCode Console`, `Anomaly`
- `CLI`, `TUI`, `MCP`, `SDK`, `API`, `ACP`, `LSP`, `IMO`-style acronyms and protocol names
- Product, provider, model, app and company names: Claude, GPT, Gemini, Anthropic, OpenAI, GitHub, Discord, X, Desktop, Terminal, Mobile, Models.dev, SST, OpenTUI, Hex, OpenTunnel
- Commands, flags, config keys and values, environment variables, file paths, and code literals

## Preferred Terms

| English | Preferred | Notes |
| --- | --- | --- |
| open source coding agent | agen pengodean sumber terbuka | Never add "AI" to this phrase |
| agent, subagent | agen, subagen | Product UI uses these forms |
| session | sesi | |
| skill | keahlian | `Agent Skills` as a spec name stays as written |
| plugin | plugin | |
| workspace | ruang kerja | |
| provider | penyedia | |
| permission | izin | |
| tool | alat | Tool names and config keys stay as written |
| command | perintah | Slash commands stay as written |
| prompt | prompt | |
| config / configuration | konfigurasi | `opencode.json` and config keys stay as written |
| theme | tema | |
| keybind / shortcut | pintasan tombol | |
| compaction | perangkuman sesi | Product UI also uses "ringkas sesi" / "dikompak" |
| snapshot | snapshot | Kept as written in product UI |
| diff | diff | Viewer term; general difference can be "perbedaan" |
| provider key | kunci penyedia | |
| API key | kunci API | |
| rate limit | batas laju | Request quota context can use "batas permintaan" |
| credit / balance | kredit / saldo | |
| subscription | langganan | |
| billing | penagihan | |
| budget | anggaran | |
| team | tim | |
| member | anggota | |
| owner / admin | pemilik / admin | Bold English UI labels stay in English |
| usage | penggunaan | |
| request | permintaan | |
| token | token | |
| inference | inferensi | |
| web search | pencarian web | |

## Guidance

- Use clear, direct Indonesian in the "Anda" form. Use imperative verbs for instructions.
- Prefer natural Indonesian phrasing over word-for-word translation. Avoid colons and rhetorical questions in marketing copy.
- Keep UI labels quoted from the product in English, including bold labels such as **Settings › Billing**.
- Keep numbers, prices, dates, versions and model IDs exact.
- Use "tidak" for negation and keep standard Indonesian punctuation.
- Avoid mixing multiple Indonesian terms for the same recurring UI action once a preferred term exists.

## Avoid

- Do not translate `opencode` to `OpenCode` inside commands, package names, URLs, paths, or code literals.
- Do not call OpenCode an "agen pengodean AI" or add "AI" to the "agen pengodean sumber terbuka" phrase.
- Avoid "workspace" for "ruang kerja" when the Indonesian term reads naturally; keep `workspace` only in identifiers and configuration keys.
- Avoid literal calques such as "agen AI" for the product phrase and "aplikasi kode" for coding apps.
