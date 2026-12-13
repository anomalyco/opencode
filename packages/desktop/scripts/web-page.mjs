// Writes the page (index.html), its external CSP scripts (boot.js, warm.js) and its
// service worker (sw.js) into a built web folder:
// - the page gets the build's id and the English messages it shows before the module is in
//   (the `rune.web.*` keys and the shared ones it uses), with the catalog's locales, so it picks
//   the user's language as the app does and fetches that locale's `i18n/<id>.json` (the module
//   reads the same file a moment later);
// - boot-pairing.js gets the shared bounded response reader (`crates/ureq-web/src/body.js`);
// - the worker gets the build's id and the files the first frame needs.
// Usage: node (or bun) scripts/web-page.mjs <built folder> [--playground]
import { createHash } from "node:crypto"
import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs"
import { join, relative, sep } from "node:path"
import { fileURLToPath } from "node:url"

const out = process.argv[2]
const playground = process.argv.includes("--playground")
if (!out) throw new Error("usage: node scripts/web-page.mjs <built folder> [--playground]")
const root = fileURLToPath(new URL("..", import.meta.url))
const locales = join(root, "crates", "opencode-i18n", "locales")
const SHARED = ["common.connect", "common.ok", "server.connect.link.expired"]
const PAGE_MARKER = '<script id="page" type="application/json">{}</script>'
const PRELOAD_MARKER = "<!-- modulepreload -->"
const WASM_PRELOAD_MARKER = "<!-- wasm-preload -->"
const BODY_MARKER = "/* bounded-response-reader */"

// Verify the packaged wasm bindings match the requested mode so -SkipCargo cannot mix
// a production opencode_web.wasm with a playground HTML shell or vice versa.
const appJs = readFileSync(join(out, "app.js"), "utf8")
const hasPlaygroundExport = /\bexport\s+function\s+playground_mode\s*\(/.test(appJs)
if (playground && !hasPlaygroundExport) {
  throw new Error("built wasm does not include the `playground` feature; rebuild with -Playground (without -SkipCargo)")
}
if (!playground && hasPlaygroundExport) {
  throw new Error("built wasm includes the `playground` feature; rebuild default opencode-web without -Playground (without -SkipCargo)")
}

const files = (dir) =>
  existsSync(dir)
    ? readdirSync(dir, { withFileTypes: true })
        .flatMap((e) => (e.isDirectory() ? files(join(dir, e.name)) : [join(dir, e.name)]))
        .sort()
    : []
const rel = (file) => relative(out, file).split(sep).join("/")
const snippets = files(join(out, "snippets"))
  .map(rel)
  .filter((f) => f.endsWith(".js"))
  .sort()

const wasm = readFileSync(join(out, "app_bg.wasm"))
const htmlTemplate = readFileSync(join(root, "apps", "web", "index.html"), "utf8")
if (!htmlTemplate.includes(PAGE_MARKER)) {
  throw new Error("apps/web/index.html is missing the page JSON placeholder")
}
if (!htmlTemplate.includes(PRELOAD_MARKER)) {
  throw new Error("apps/web/index.html is missing the modulepreload placeholder")
}
if (!htmlTemplate.includes(WASM_PRELOAD_MARKER)) {
  throw new Error("apps/web/index.html is missing the wasm-preload placeholder")
}
const warmJs = readFileSync(join(root, "apps", "web", "warm.js"), "utf8")
const swTemplate = readFileSync(join(root, "apps", "web", "sw.js"), "utf8")
const bootJs = readFileSync(join(root, "apps", "web", "boot.js"), "utf8")
const bootUiJs = readFileSync(join(root, "apps", "web", "boot-ui.js"), "utf8")
const bootSwJs = readFileSync(join(root, "apps", "web", "boot-sw.js"), "utf8")
const bootAuthJs = readFileSync(join(root, "apps", "web", "boot-auth.js"), "utf8")
const bootPairingTemplate = readFileSync(join(root, "apps", "web", "boot-pairing.js"), "utf8")
if (!bootPairingTemplate.includes(BODY_MARKER)) {
  throw new Error("apps/web/boot-pairing.js is missing the bounded-response-reader placeholder")
}
const bodyJs = readFileSync(join(root, "crates", "ureq-web", "src", "body.js"), "utf8")
const bootPairingJs = bootPairingTemplate.replace(BODY_MARKER, () => bodyJs)

// Hash the Wasm binary together with generated JS bindings (`app.js`, `snippets/**/*.js`),
// the boot modules, the shell templates, WOFF2 fonts, and lazy Rune Wasm/math assets so
// service-worker cache versions stay atomic across updates.
const hasher = createHash("sha256")
  .update(wasm)
  .update("\0app.js\0")
  .update(appJs)
  .update("\0index.html\0")
  .update(htmlTemplate)
  .update("\0boot.js\0")
  .update(bootJs)
  .update("\0boot-ui.js\0")
  .update(bootUiJs)
  .update("\0boot-sw.js\0")
  .update(bootSwJs)
  .update("\0boot-pairing.js\0")
  .update(bootPairingJs)
  .update("\0boot-auth.js\0")
  .update(bootAuthJs)
  .update("\0warm.js\0")
  .update(warmJs)
  .update("\0sw.js\0")
  .update(swTemplate)
for (const snippet of snippets) {
  hasher.update(`\0${snippet}\0`).update(readFileSync(join(out, snippet)))
}
for (const asset of [
  "manifest.webmanifest",
  "check.js",
  "highlights.wasm",
  "mermaid.wasm",
  "spell.wasm",
  "math/ratex-math.wasm.deflate",
  "math/katex-fonts.pack.deflate",
  "icons/provider-icons.json",
  "icons/file-icons.json",
  "fonts/InterVariable.woff2",
  "fonts/OpenMono-Regular.woff2",
  "fonts/OpenMono-Bold.woff2",
  "fonts/OpenMono-Italic.woff2",
  "fonts/OpenMono-Icons.woff2",
]) {
  const file = join(out, asset)
  if (existsSync(file)) hasher.update(`\0${asset}\0`).update(readFileSync(file))
}
const build = hasher.digest("hex").slice(0, 12)

const english = {}
for (const layer of JSON.parse(readFileSync(join(locales, "locales.json"), "utf8")).layers) {
  const file = join(locales, layer, "en.json")
  if (!existsSync(file)) continue
  const all = JSON.parse(readFileSync(file, "utf8"))
  for (const [key, value] of Object.entries(all)) if (key.startsWith("rune.web.") || SHARED.includes(key)) english[key] = value
}
const manifest = JSON.parse(readFileSync(join(locales, "locales.json"), "utf8"))
const page = {
  build,
  ...(playground ? { playground: true } : {}),
  shared: SHARED,
  locales: manifest.locales.map((l) => (l.rtl ? [l.id, l.tag, 1] : [l.id, l.tag])),
  en: english,
}
// `</` can't end the script element early: JSON never needs it raw.
const json = JSON.stringify(page).replaceAll("</", "<\\/")
const wasmPreload = `<link rel="preload" href="app_bg.wasm?v=${build}" as="fetch" type="application/wasm" crossorigin>`
const preloads = snippets
  .map((f) => `<link rel="modulepreload" href="${f.replaceAll("&", "&amp;").replaceAll('"', "&quot;")}">`)
  .join("\n")
const html = (preloads ? htmlTemplate.replace(PRELOAD_MARKER, () => preloads) : htmlTemplate.replace(/\r?\n<!-- modulepreload -->/, ""))
  .replace(WASM_PRELOAD_MARKER, () => wasmPreload)
  .replace(PAGE_MARKER, () => `<script id="page" type="application/json">${json}</script>`)
writeFileSync(join(out, "index.html"), html)
writeFileSync(join(out, "boot.js"), bootJs)
writeFileSync(join(out, "boot-ui.js"), bootUiJs)
writeFileSync(join(out, "boot-sw.js"), bootSwJs)
writeFileSync(join(out, "boot-pairing.js"), bootPairingJs)
writeFileSync(join(out, "boot-auth.js"), bootAuthJs)
writeFileSync(join(out, "warm.js"), warmJs)

// Keep SHELL minimal: `sw.js` caches `SHELL` and `app_bg.wasm?v=<build>` atomically during install
// (reusing the browser's byte-0 preload HTTP cache for Wasm), while heavy lazy assets (`check.js`,
// `icons/*`, `fonts/*`, `i18n/*`, `spell/*`, `sounds/*`) stay cached on demand.
const shell = [
  "",
  "boot.js",
  "boot-ui.js",
  "boot-sw.js",
  "boot-pairing.js",
  "boot-auth.js",
  "warm.js",
  "app.js",
  "manifest.webmanifest",
  ...snippets,
]
const worker = swTemplate
  .replace("'__BUILD__'", () => JSON.stringify(build))
  .replace("__SHELL__", () => JSON.stringify(shell))
writeFileSync(join(out, "sw.js"), worker)
console.log(`web page: build ${build}, ${Object.keys(english).length} messages, ${snippets.length} preloaded snippets, ${shell.length} files in the shell`)
