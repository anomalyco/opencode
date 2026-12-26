# Daftar istilah dan panduan gaya Bahasa Indonesia (docs V2)

Panduan untuk terjemahan `src/docs/content/id/`. Aturan bersama di `src/docs/i18n/glossary.md` tetap berlaku: nama produk, akronim, kode, perintah, kunci konfigurasi, dan label UI Inggris yang dikutip tidak diterjemahkan. File ini mencatat pilihan khusus Bahasa Indonesia.

## Gaya penulisan

- Pakai Bahasa Indonesia baku yang jelas dan langsung, dengan sapaan "Anda" dan kata kerja imperatif untuk petunjuk ("Jalankan perintah", "Buka berkas", "Tambahkan opsi").
- Hindari kalimat bertele-tele dan terjemahan kata per kata. Jaga panjang paragraf tetap dekat dengan bahasa Inggris.
- Tanpa "mohon" atau "harap" yang berlebihan. Gunakan kalimat aktif dan ringkas.
- Pertahankan tanda baca Indonesia dan spasi setelah koma. Jangan menambahkan titik dua kecuali untuk daftar atau definisi.
- Tulis istilah Inggris yang lazim dipakai pengembang dalam huruf miring hanya bila perlu; jangan mengubah kode atau nama identifier.
- Pertahankan semua angka, harga, tanggal, versi, ID model, dan batas persis seperti aslinya.

## Tetap dalam bahasa Inggris

- Nama produk dan perusahaan: OpenCode, opencode (perintah/biner), OpenCode Models, Zen, Go, Go Plus, Go Teams, OpenCode Console, Console, Desktop, OpenCode Desktop, Anomaly.
- Penyedia, model, aplikasi, alat: Anthropic, Claude, Claude Code, OpenAI, Codex, GitHub, GitHub Copilot, Cursor, Zed, Neovim, VS Code, Docker, WSL, Cloudflare, Stripe, Slack, Figma, dan lainnya.
- Akronim: MCP, LSP, SDK, CLI, API, TUI, JSON, JSONC, YAML, SSO, SCIM, OIDC, SAML, ZDR, ACP, HTTP, HTTPS, URL, IP, DNS, TLS, CORS, CI, CD, PR, UI, UX, VCS, AST, RPC, SSE.
- Perintah, flag, kunci dan nilai konfigurasi, variabel lingkungan, jalur, kode, URL, dan kunci.
- Label UI Inggris yang dikutip dari produk, terutama label tebal: **Settings › Billing**, **Add credits**, **Regions**, **Global**, **Credit**, **Manage subscription**, **Privacy**.
- "Dynamic client registration" saat merujuk spesifikasi OAuth (RFC 7591).
- "harness" dan "profile" (Codex) sebagai istilah teknis.

## Istilah

| Inggris | Indonesia | Catatan |
| --- | --- | --- |
| agent, subagent | agen, subagen | Jangan pakai "agent" di prosa; nama agen dan `mode: subagent` tidak diubah |
| coding agent | agen pengodean | Untuk OpenCode: "agen pengodean sumber terbuka", tanpa "AI" |
| open source coding agent | agen pengodean sumber terbuka | Jangan pernah menambahkan "AI" pada frasa ini |
| primary agent | agen utama | |
| parent / child session | sesi induk / sesi anak | |
| session | sesi | |
| workspace | ruang kerja | `workspace` di kode/konfigurasi tidak diubah |
| team | tim | Go Teams tetap |
| member | anggota | |
| owner / admin | pemilik / admin | Label UI tebal tetap Inggris |
| provider (model) | penyedia | provider key → kunci penyedia |
| model | model | ID model tidak diubah |
| tool | alat | Kunci `tools` di konfigurasi tetap kode |
| skill | keahlian | `Agent Skills` sebagai nama spesifikasi tetap |
| prompt | prompt | system prompt → prompt sistem |
| command | perintah | `/command` tetap kode |
| plugin | plugin | |
| permission | izin | |
| config / configuration | konfigurasi | config file → berkas konfigurasi; `opencode.json` tetap |
| formatter | formatter | |
| linter | linter | |
| theme | tema | |
| keybind / shortcut | pintasan tombol | |
| snapshot | snapshot | |
| checkpoint | titik pemeriksaan | |
| compaction | perangkuman | Ringkas sesi; `compaction` di kode tetap |
| reasoning effort | tingkat penalaran | `effort` dan `reasoningEffort` tetap |
| loopback | loopback | Misalnya alamat loopback atau port loopback |
| composer | kolom input | |
| transcript | transkrip | |
| scrollback | scrollback | |
| harness | harness | |
| inference | inferensi | "Inference API" tetap sebagai nama API |
| endpoint | endpoint | |
| base URL | base URL | |
| API key | kunci API | |
| rate limit | batas laju | Kuota permintaan dapat memakai "batas permintaan" |
| usage | penggunaan | |
| request | permintaan | |
| token | token | |
| credit / balance | kredit / saldo | |
| invoice | faktur | |
| subscription | langganan | |
| budget | anggaran | |
| billing | penagihan | |
| web search | pencarian web | |
| Free (label harga) | Gratis | "Free" sebagai nama paket/tombol tetap |
| Diff (penampil) | Diff | Perbedaan umum → "perbedaan" |
| directory / path / file | direktori / jalur / berkas | |
| worktree | worktree | Di prosa dapat ditulis "worktree"; identifier tetap |
| install / run | instal / jalankan | |
| build (bagian pengembangan) | build | "build" sebagai nomor versi/build tetap; kata kerja dapat memakai "membangun" |

## Hindari

- "agen AI" atau "agen pengodean AI" untuk menyebut OpenCode.
- "workspace" di prosa jika "ruang kerja" terasa alami.
- Menerjemahkan "plugin" menjadi "ekstensi" atau sebaliknya; keduanya konsep berbeda.
- Menerjemahkan nama perintah, flag, kunci konfigurasi, atau nilai kode.
- Menambah atau mengurangi jumlah, kedalaman, atau urutan heading dari halaman bahasa Inggris.
