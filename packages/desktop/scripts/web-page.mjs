// Writes the page (index.html), its external CSP scripts (boot.js, warm.js) and its
// service worker (sw.js) into a built web folder:
// - the page gets the build's id and the English messages it shows before the module is in
//   (the `rune.web.*` keys), with the catalog's locales, so it picks the user's language as the
//   app does and fetches that locale's `i18n/<id>.json` (the module reads the same file a moment
//   later);
// - boot.js gets the shared bounded response reader (`crates/ureq-web/src/body.js`);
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
const SHARED = ["server.connect.address.invalid"]
const PAGE_MARKER = '<script id="page" type="application/json">{}</script>'
const PRELOAD_MARKER = "<!-- modulepreload -->"
const WASM_PRELOAD_MARKER = "<!-- wasm-preload -->"
const BOOT_PRELOAD_MARKER = '<link rel="modulepreload" href="boot.js">'
const APP_PRELOAD_MARKER = '<link rel="modulepreload" href="app.js">'
const BOOT_SCRIPT_MARKER = '<script type="module" blocking="render" src="boot.js"></script>'
const BODY_MARKER = "/* bounded-response-reader */"
const SNIPPET_IMPORT_RE = /((?:\bfrom\s*|\bimport\s*\(\s*|\bimport\s+)['"]\.\/snippets\/[^'"?]+\.js)(?:\?v=[0-9a-f]{12})?(['"])/g

// Strip any prior `?v=<build>` stamp from `app.js` snippet imports before mode checks and
// hashing so `-SkipCargo` re-runs stay idempotent and produce the exact same build hash.
const rawAppJs = readFileSync(join(out, "app.js"), "utf8").replace(SNIPPET_IMPORT_RE, "$1$2")
const hasPlaygroundExport = /\bexport\s+function\s+playground_mode\s*\(/.test(rawAppJs)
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
const pluginPacks = files(join(out, "plugins"))
  .map(rel)
  .filter((f) => f.endsWith(".psbcpack"))
  .sort()

const wasm = readFileSync(join(out, "app_bg.wasm"))
const SPLIT_CHUNK_RE = /^[a-z0-9][a-z0-9_-]*(?:\.[a-z0-9][a-z0-9_-]*)?\.[0-9a-f]{12}\.wasm$/
const splitManifestPath = join(out, "split-manifest.json")
const chunkLoaderPath = join(out, "chunk-loader.js")
const hasSplit = existsSync(splitManifestPath) && existsSync(chunkLoaderPath)
const splitChunks = []
if (hasSplit) {
  const splitManifest = JSON.parse(readFileSync(splitManifestPath, "utf8"))
  const seenChunks = new Set()
  const addChunk = (entry) => {
    if (!entry || typeof entry !== "object" || typeof entry.file !== "string") return
    if (!SPLIT_CHUNK_RE.test(entry.file)) {
      throw new Error(`unsafe split chunk filename in split-manifest.json: ${entry.file}`)
    }
    if (!existsSync(join(out, entry.file))) {
      throw new Error(`missing split chunk listed in split-manifest.json: ${entry.file}`)
    }
    if (!seenChunks.has(entry.file)) {
      seenChunks.add(entry.file)
      splitChunks.push(entry.file)
    }
  }
  addChunk(splitManifest.shared)
  for (const chunk of splitManifest.chunks ?? []) addChunk(chunk)
  splitChunks.sort()
}
const htmlTemplate = readFileSync(join(root, "apps", "web", "index.html"), "utf8")
for (const [marker, label] of [
  [PAGE_MARKER, "page JSON placeholder"],
  [PRELOAD_MARKER, "modulepreload placeholder"],
  [WASM_PRELOAD_MARKER, "wasm-preload placeholder"],
  [BOOT_PRELOAD_MARKER, "boot.js modulepreload tag"],
  [APP_PRELOAD_MARKER, "app.js modulepreload tag"],
  [BOOT_SCRIPT_MARKER, "boot.js script tag"],
]) {
  if (!htmlTemplate.includes(marker)) {
    throw new Error(`apps/web/index.html is missing the ${label}`)
  }
}
const warmJs = readFileSync(join(root, "apps", "web", "warm.js"), "utf8")
const swTemplate = readFileSync(join(root, "apps", "web", "sw.js"), "utf8")
const bootTemplate = readFileSync(join(root, "apps", "web", "boot.js"), "utf8")
if (!bootTemplate.includes(BODY_MARKER)) {
  throw new Error("apps/web/boot.js is missing the bounded-response-reader placeholder")
}
const bodyJs = readFileSync(join(root, "crates", "ureq-web", "src", "body.js"), "utf8")
  .replace(/\bexport\s+(?=(?:async\s+)?function\b)/g, "")
const bootJs = bootTemplate.replace(BODY_MARKER, () => bodyJs)

// Hash the Wasm binary together with generated JS bindings (`app.js`, `snippets/**/*.js`),
// the boot module, the shell templates, WOFF2 fonts, and lazy Rune Wasm/math assets so
// service-worker cache versions stay atomic across updates.
const hasher = createHash("sha256")
  .update(wasm)
  .update("\0app.js\0")
  .update(rawAppJs)
  .update("\0index.html\0")
  .update(htmlTemplate)
  .update("\0boot.js\0")
  .update(bootJs)
  .update("\0warm.js\0")
  .update(warmJs)
  .update("\0sw.js\0")
  .update(swTemplate)
for (const snippet of snippets) {
  hasher.update(`\0${snippet}\0`).update(readFileSync(join(out, snippet)))
}
for (const pack of pluginPacks) {
  hasher.update(`\0${pack}\0`).update(readFileSync(join(out, pack)))
}
if (hasSplit) {
  hasher.update("\0chunk-loader.js\0").update(readFileSync(chunkLoaderPath))
  hasher.update("\0split-manifest.json\0").update(readFileSync(splitManifestPath))
  for (const chunk of splitChunks) {
    hasher.update(`\0${chunk}\0`).update(readFileSync(join(out, chunk)))
  }
}
for (const asset of [
  "manifest.webmanifest",
  "highlights.wasm",
  "mermaid.wasm",
  "spell.wasm",
  "terminal.wasm",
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
  ...(hasSplit ? { split: true } : {}),
  shared: SHARED,
  locales: manifest.locales.map((l) => (l.rtl ? [l.id, l.tag, 1] : [l.id, l.tag])),
  en: english,
}
// `</` can't end the script element early: JSON never needs it raw.
const json = JSON.stringify(page).replaceAll("</", "<\\/")
// Stamp `?v=${build}` on every build-coupled script, modulepreload, and wasm-bindgen snippet
// import so an in-process PWA reload never pairs a new Wasm binary with a stale JS module from
// Blink/WebKit's renderer MemoryCache or an upstream URL-keyed proxy cache.
const stampedAppJs = rawAppJs.replace(SNIPPET_IMPORT_RE, `$1?v=${build}$2`)
const wasmPreload = `<link rel="preload" href="app_bg.wasm?v=${build}" as="fetch" type="application/wasm" crossorigin>`
const preloadLinks = snippets.map(
  (f) => `<link rel="modulepreload" href="${f.replaceAll("&", "&amp;").replaceAll('"', "&quot;")}?v=${build}">`,
)
if (hasSplit) {
  preloadLinks.push(`<link rel="modulepreload" href="chunk-loader.js?v=${build}">`)
}
const preloads = preloadLinks.join("\n")
const html = (preloads ? htmlTemplate.replace(PRELOAD_MARKER, () => preloads) : htmlTemplate.replace(/\r?\n<!-- modulepreload -->/, ""))
  .replace(BOOT_PRELOAD_MARKER, () => `<link rel="modulepreload" href="boot.js?v=${build}">`)
  .replace(APP_PRELOAD_MARKER, () => `<link rel="modulepreload" href="app.js?v=${build}">`)
  .replace(BOOT_SCRIPT_MARKER, () => `<script type="module" blocking="render" src="boot.js?v=${build}"></script>`)
  .replace(WASM_PRELOAD_MARKER, () => wasmPreload)
  .replace(PAGE_MARKER, () => `<script id="page" type="application/json">${json}</script>`)
writeFileSync(join(out, "app.js"), stampedAppJs)
writeFileSync(join(out, "index.html"), html)
writeFileSync(join(out, "boot.js"), bootJs)
writeFileSync(join(out, "warm.js"), warmJs)

// Compute exact SHA-256 digests strictly for build-coupled JS and Wasm artifacts so `sw.js`
// verifies every script/Wasm response before writing it into Cache Storage (preventing
// mixed-version installs or pathname-routed cache-miss refills during rolling deploys) while
// allowing reverse proxies and CDNs to transform `index.html` (verified by build marker + `?v=`).
const sha256Hex = (data) => createHash("sha256").update(data).digest("hex")
const digests = {
  "boot.js": sha256Hex(Buffer.from(bootJs, "utf8")),
  "warm.js": sha256Hex(Buffer.from(warmJs, "utf8")),
  "app.js": sha256Hex(Buffer.from(stampedAppJs, "utf8")),
  "app_bg.wasm": sha256Hex(wasm),
}
const terminalWasm = join(out, "terminal.wasm")
if (existsSync(terminalWasm)) {
  digests["terminal.wasm"] = sha256Hex(readFileSync(terminalWasm))
}
for (const snippet of snippets) {
  digests[snippet] = sha256Hex(readFileSync(join(out, snippet)))
}
for (const pack of pluginPacks) {
  digests[pack] = sha256Hex(readFileSync(join(out, pack)))
}
if (hasSplit) {
  digests["chunk-loader.js"] = sha256Hex(readFileSync(chunkLoaderPath))
  digests["split-manifest.json"] = sha256Hex(readFileSync(splitManifestPath))
  for (const chunk of splitChunks) {
    digests[chunk] = sha256Hex(readFileSync(join(out, chunk)))
  }
}

// Keep SHELL minimal: `sw.js` caches `SHELL` and `app_bg.wasm?v=<build>` atomically during install
// (reusing the browser's byte-0 preload HTTP cache for Wasm), while heavy lazy assets (`icons/*`,
// `fonts/*`, `i18n/*`, `spell/*`, `sounds/*`) stay cached on demand.
const shell = [
  "",
  "boot.js",
  "warm.js",
  "app.js",
  "manifest.webmanifest",
  ...(hasSplit ? ["chunk-loader.js", "split-manifest.json"] : []),
  ...snippets,
]
const worker = swTemplate
  .replace("'__BUILD__'", () => JSON.stringify(build))
  .replace("__SHELL__", () => JSON.stringify(shell))
  .replace("__DIGESTS__", () => JSON.stringify(digests))
writeFileSync(join(out, "sw.js"), worker)
console.log(`web page: build ${build}, ${Object.keys(english).length} messages, ${snippets.length} preloaded snippets, ${shell.length} files in the shell`)