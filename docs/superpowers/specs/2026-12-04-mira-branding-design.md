# Mira branding untuk TUI

Tanggal: 2026-12-04
Status: disetujui

## Tujuan

Mengganti branding yang terlihat di TUI OpenCode menjadi "Mira" untuk pemakaian pribadi, dan memakai art braille 9×65 yang diberikan sebagai logo home screen.

## Lingkup

- Logo home screen memakai art 9 baris × 65 kolom.
- Jika lebar terminal < 69 kolom (art 65 + padding 2 kiri/kanan), tampil teks `mira` (bold).
- Jika tinggi < 12 baris, logo disembunyikan; pada tinggi 12–19 baris tampil teks `mira` agar prompt dan footer tetap muat.
- Splash keluar (epilogue) memakai art yang sama dengan warna dim.
- Mini splash memakai label `mira mini`, `[M]` untuk mode mono, dan mark M blok.
- String branding yang terlihat diganti `OpenCode` → `Mira`: title tab/jendela (termasuk prefix `OC |` → `Mira |`), notifikasi, dialog update, layar error, placeholder permission, sidebar, judul halaman stats, dan mini footer.
- Warna logo mengikuti theme (`text.base`), bukan warna hardcoded.

## Di luar lingkup

- Nama binary/perintah `opencode`, folder config, service, package, SDK, dan CLI help.
- Nama layanan `OpenCode Console`, `OpenCode Go`, dan label provider `OpenCode`.
- GUI/desktop app dan mekanisme update.
- Rename penuh (opsi B) dan perubahan logo saja tanpa branding (opsi C) sudah ditolak.

## Pendekatan

A. **TUI-only rebrand (dipilih)** — mengganti logo dan string branding yang terlihat, sambil mempertahankan nama perintah serta nama layanan. Perubahan kecil, tidak menyentuh auth/update/config.

B. **Full rename** — ikut mengganti binary, folder config, service, dan jalur update. Ditolak karena besar dan berisiko.

C. **Logo saja** — hanya mengganti art. Ditolak karena branding tidak konsisten.

## Desain teknis

- `packages/tui/src/logo.ts`: ganti `logo.left`/`logo.right` dengan `logo.art` (9 string) dan `logo.mark` (M blok 4 baris). `go` tetap dipertahankan untuk animasi Go upsell.
- `packages/tui/src/component/logo.tsx`: render `logo.art` per baris; fallback teks `mira` saat sempit atau pendek; semua memakai `text.base`.
- `packages/tui/src/util/presentation.ts`: wordmark epilogue mencetak `logo.art` dengan dim; perintah `opencode` di epilogue tetap.
- `packages/tui/src/mini/splash.ts`: `oc mini` → `mira mini`, `[O]` → `[M]`, mark memakai `logo.mark`.
- File string branding: `app.tsx`, `attention.ts`, `config/index.tsx`, `component/dialog-update.tsx`, `component/error-component.tsx`, `component/terminal-pane.tsx`, `mini/footer.prompt.tsx`, `mini/footer.permission.tsx`, `mini/runtime.lifecycle.ts`, `routes/session/permission.tsx`, `feature-plugins/sidebar/footer.tsx`, `feature-plugins/system/stats.tsx`, `feature-plugins/system/storybook/highlights.tsx`.
- `OpenCode Console`, `OpenCode Go`, provider `OpenCode`, komentar internal, dan nama package tidak diubah.

## Testing

- Unit test: `logo.art` berisi 9 baris dengan lebar 65, dan `epilogue()` memuat art tersebut.
- Manual: jalankan `bun run dev:live` di terminal lebar (≥69 kolom, ≥20 baris) dan sempit (<69 kolom atau <20 baris); cek home, title tab, splash keluar, dan mini splash.
- `bun test` dari `packages/tui`; `bun typecheck` dari `packages/tui`.

## Risiko

- Font terminal harus mendukung braille; jika tidak, art tampil sebagai titik-titik.
- `opencode upgrade` atau `/update` dapat menimpa build ini dengan rilis resmi. Build Mira sebaiknya tidak memakai update resmi.
- Art 65 kolom tidak muat di terminal sempit; fallback teks sudah disiapkan.
