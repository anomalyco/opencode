// Writes the page (index.html), its external CSP scripts (boot.js, warm.js) and its
// service worker (sw.js) into a built web folder:
// - the page gets the build's id and the English messages it shows before the module is in
//   (the `rune.web.*` keys), with the catalog's locales, so it picks the user's language as the
//   app does and fetches that locale's `i18n/<id>.json` (the module reads the same file a moment
//   later);
// - boot.js gets the shared bounded response reader (`crates/ureq-web/src/body.js`);
// - static `./snippets/**/*.js` ES modules imported by `app.js` are inlined into lexically isolated
//   IIFEs (with safe bailout to external files) so cold loads skip extra module fetches and digests;
// - the worker gets the build's id and the files the first frame needs;
// - emitted JS, HTML/CSS, split-manifest.json, themes.json, and manifest.webmanifest are minified/compacted before hashing.
// Usage: node (or bun) scripts/web-page.mjs <built folder> [--playground]
import { createHash } from "node:crypto"
import { existsSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { dirname, join, relative, sep } from "node:path"
import { fileURLToPath } from "node:url"
import { minifyJs, scanString } from "./web-minify.mjs"
import { inlineSnippets } from "./web-snippets.mjs"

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
const SNIPPET_IMPORT_RE = /((?:\bfrom\s*|\bimport\s*\(\s*|\bimport\s*)['"]\.\/snippets\/[^'"?]+\.js)(?:\?v=[0-9a-f]{12})?(['"])/g

const CSS_NB = new Set("{};,>~)"), CSS_NA = new Set("{};,>~:(")
const HTML_TRIM = new Set("!doctype html head body title meta link style base div section article aside main header footer nav ul ol li dl dt dd table thead tbody tfoot tr th td form fieldset legend p h1 h2 h3 h4 h5 h6 hr br pre".split(" "))
const COND_RE = /^<!--(?:<!)?\[(?:if\b|endif\])/
const TAG_RE = /<(\/?)([A-Za-z][A-Za-z0-9:-]*)(?=[ \t\n\f\r\/>])/y
const TAG_END_RE = /(?:[^>"']|"[^"]*"|'[^']*')*>/y
const TAG_WS_RE = /"[^"]*"|'[^']*'|[ \t\n\f\r]+/g
const URL_RE = /url\([ \t\n\f\r]*(?:("(?:\\[\s\S]|[^"\\])*"|'(?:\\[\s\S]|[^'\\])*')[ \t\n\f\r]*|((?:\\[\s\S]|[^"'\\)])(?:\\[\s\S]|[^)\\])*)?)\)/iy
const isAsciiWs = (c) => c === 32 || c === 9 || c === 10 || c === 12 || c === 13
const scanTagEnd = (s, i) => ((TAG_END_RE.lastIndex = i + 1), TAG_END_RE.test(s) ? TAG_END_RE.lastIndex - 1 : -1)

// Quote- and url()-aware CSS minifier; preserves spaces before `:`, before `(`, and around `+-*/`.
function minifyCss(src) {
  const out = []
  let prev = "", ws = 0 // 0 = none, 1 = comment separator, 2 = whitespace
  const push = (tok, next, nextPrev = "") => {
    const sep = ws === 2 || (ws === 1 && /[A-Za-z0-9_-]/.test(prev) && /[A-Za-z0-9_(-]/.test(next))
    if (sep && out.length && !CSS_NA.has(prev) && !CSS_NB.has(next)) out.push(" ")
    ws = 0; out.push(tok); prev = nextPrev
  }
  for (let i = 0, m; i < src.length; ) {
    const c = src.charCodeAt(i)
    if (isAsciiWs(c)) { ws = 2; i++ }
    else if (c === 47 && src.charCodeAt(i + 1) === 42) {
      const end = src.indexOf("*/", i + 2)
      if (end === -1) throw new SyntaxError("unterminated CSS comment")
      if (!ws) ws = 1; i = end + 2
    } else if (c === 92 && i + 1 < src.length) { push(src.slice(i, i + 2), "\\"); i += 2 }
    else if (c === 34 || c === 39) { const rawEnd = scanString(src, i, c), end = rawEnd === -1 ? src.length : rawEnd; push(src.slice(i, end), src[i]); i = end }
    else if ((c === 117 || c === 85) && !/[A-Za-z0-9_-]/.test(src[i - 1] ?? "") && ((URL_RE.lastIndex = i), (m = URL_RE.exec(src)))) {
      push(`url(${m[1] ?? (m[2] ?? "").replace(/((?:^|[^\\])(?:\\\\)*)[ \t\n\f\r]+$/, "$1")})`, "u")
      i = URL_RE.lastIndex
    } else { const ch = src[i++]; if (ch === "}" && out.at(-1) === ";") out.pop(); push(ch, ch, ch) }
  }
  return out.join("")
}

function peekTag(s, j) {
  for (; j < s.length; ) {
    if (isAsciiWs(s.charCodeAt(j))) j++
    else if (s.startsWith("<!--", j) && !COND_RE.test(s.slice(j, j + 16))) {
      const e = s.indexOf("-->", j + 4); if (e === -1) return ""; j = e + 3
    } else {
      TAG_RE.lastIndex = j
      return TAG_RE.exec(s)?.[2].toLowerCase() ?? (s.slice(j, j + 9).toLowerCase() === "<!doctype" ? "!doctype" : "")
    }
  }
  return ""
}

// Strips non-conditional HTML comments, collapses tag whitespace, minifies <style>, keeps
// <script>/<textarea>/<pre>/<code> verbatim, and trims whitespace adjacent to block/head tags.
function minifyHtml(src) {
  const out = []
  let prev = "", preserve = 0
  for (let i = 0; i < src.length; ) {
    if (src.startsWith("<!--", i)) {
      const end = src.indexOf("-->", i + 4), stop = end === -1 ? src.length : end + 3
      if (preserve || end === -1 || COND_RE.test(src.slice(i, i + 16))) out.push(src.slice(i, stop))
      i = stop; continue
    }
    if (src.charCodeAt(i) === 60) {
      const nc = src.charCodeAt(i + 1)
      const m = nc === 33 || nc === 63 ? null : ((TAG_RE.lastIndex = i), TAG_RE.exec(src))
      if (nc === 33 || nc === 63 || m) {
        const end = scanTagEnd(src, i)
        if (end === -1) { out.push(src.slice(i)); break }
        const raw = src.slice(i, end + 1); i = end + 1
        if (!m) { out.push(raw); if (!preserve) prev = raw.slice(0, 9).toLowerCase() === "<!doctype" ? "!doctype" : ""; continue }
        const isClose = m[1] === "/", name = m[2].toLowerCase()
        if (preserve) { out.push(raw); if (name === "pre" || name === "code") preserve += isClose ? -1 : 1; if (!preserve) prev = name; continue }
        out.push(raw.replace(TAG_WS_RE, (s, off) => (s[0] === '"' || s[0] === "'" ? s : raw[off + s.length] === ">" ? "" : " ")))
        prev = name
        if (!isClose && (name === "pre" || name === "code")) preserve = 1
        else if (!isClose && (name === "style" || name === "script" || name === "textarea")) {
          const re = new RegExp(`</${name}(?=[ \\t\\n\\f\\r/>])`, "gi"); re.lastIndex = i
          const cm = re.exec(src), closeEnd = cm ? src.indexOf(">", cm.index + 2 + name.length) : -1
          if (closeEnd === -1) { out.push(src.slice(i)); break }
          out.push(name === "style" ? minifyCss(src.slice(i, cm.index)) : src.slice(i, cm.index), `</${name}>`)
          i = closeEnd + 1
        }
        continue
      }
    }
    const j = src.indexOf("<", i + 1), stop = j === -1 ? src.length : j, text = src.slice(i, stop)
    i = stop; if (preserve) { out.push(text); continue }
    let t = text.replace(/[ \t\n\f\r]+/g, " ")
    if (t[0] === " " && (!out.length || HTML_TRIM.has(prev) || out.at(-1).endsWith(" "))) t = t.slice(1)
    if (t.endsWith(" ") && (i === src.length || HTML_TRIM.has(peekTag(src, i)))) t = t.slice(0, -1)
    if (t) { out.push(t); prev = "" }
  }
  return out.join("")
}

// Strip any prior `?v=<build>` stamp from `app.js` snippet imports before mode checks and
// hashing so `-SkipCargo` re-runs stay idempotent and produce the exact same build hash.
const rawAppJs = minifyJs(readFileSync(join(out, "app.js"), "utf8")).replace(SNIPPET_IMPORT_RE, "$1$2")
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
const allSnippets = files(join(out, "snippets"))
  .map(rel)
  .filter((f) => f.endsWith(".js"))
  .sort()
const allSnippetJs = new Map(allSnippets.map((snippet) => [snippet, minifyJs(readFileSync(join(out, snippet), "utf8"))]))
const bundled = inlineSnippets(rawAppJs, allSnippetJs)
const appJs = bundled.inlined.size > 0 ? minifyJs(bundled.code) : rawAppJs
const snippets = allSnippets.filter((snippet) => !bundled.inlined.has(snippet))
const snippetJs = new Map(snippets.map((snippet) => [snippet, allSnippetJs.get(snippet)]))
const pluginPacks = files(join(out, "plugins"))
  .map(rel)
  .filter((f) => f.endsWith(".psbcpack"))
  .sort()

const wasm = readFileSync(join(out, "app_bg.wasm"))
const SPLIT_CHUNK_RE = /^[a-z0-9][a-z0-9_-]*(?:\.[a-z0-9][a-z0-9_-]*)?\.[0-9a-f]{12}\.wasm$/
const splitManifestPath = join(out, "split-manifest.json")
const chunkLoaderPath = join(out, "chunk-loader.js")
const hasSplit = existsSync(splitManifestPath) && existsSync(chunkLoaderPath)
const chunkLoaderJs = hasSplit ? minifyJs(readFileSync(chunkLoaderPath, "utf8")) : ""
const splitChunks = []
let splitManifestJson = ""
if (hasSplit) {
  const splitManifest = JSON.parse(readFileSync(splitManifestPath, "utf8"))
  splitManifestJson = JSON.stringify(splitManifest)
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
const warmJs = minifyJs(readFileSync(join(root, "apps", "web", "warm.js"), "utf8"))
const swTemplate = minifyJs(readFileSync(join(root, "apps", "web", "sw.js"), "utf8"))
const bootTemplate = readFileSync(join(root, "apps", "web", "boot.js"), "utf8")
if (!bootTemplate.includes(BODY_MARKER)) {
  throw new Error("apps/web/boot.js is missing the bounded-response-reader placeholder")
}
const bodyJs = readFileSync(join(root, "crates", "ureq-web", "src", "body.js"), "utf8")
  .replace(/\bexport\s+(?=(?:async\s+)?function\b)/g, "")
const bootJs = minifyJs(bootTemplate.replace(BODY_MARKER, () => bodyJs))

// Hash the Wasm binary together with generated JS bindings (`app.js`, remaining `snippets/**/*.js`),
// the boot module, the shell templates, WOFF2 fonts, and lazy Rune Wasm/math assets so
// service-worker cache versions stay atomic across updates.
const hasher = createHash("sha256")
  .update(wasm)
  .update("\0app.js\0")
  .update(appJs)
  .update("\0index.html\0")
  .update(minifyHtml(htmlTemplate.replace(PRELOAD_MARKER, "<link>").replace(WASM_PRELOAD_MARKER, "<meta>")))
  .update("\0boot.js\0")
  .update(bootJs)
  .update("\0warm.js\0")
  .update(warmJs)
  .update("\0sw.js\0")
  .update(swTemplate)
for (const [snippet, content] of snippetJs) {
  hasher.update(`\0${snippet}\0`).update(content)
}
for (const pack of pluginPacks) {
  hasher.update(`\0${pack}\0`).update(readFileSync(join(out, pack)))
}
if (hasSplit) {
  hasher.update("\0chunk-loader.js\0").update(chunkLoaderJs)
  hasher.update("\0split-manifest.json\0").update(splitManifestJson)
  for (const chunk of splitChunks) {
    hasher.update(`\0${chunk}\0`).update(readFileSync(join(out, chunk)))
  }
}
for (const asset of ["themes.json", "manifest.webmanifest"]) {
  const file = join(out, asset)
  if (existsSync(file)) writeFileSync(file, JSON.stringify(JSON.parse(readFileSync(file, "utf8"))))
}
for (const asset of [
  "manifest.webmanifest",
  "themes.json",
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
  "fonts/CommitMono-400-Regular.woff2", "fonts/CommitMono-700-Regular.woff2",
  "fonts/CommitMono-400-Italic.woff2", "fonts/CommitMono-700-Italic.woff2",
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
const stampedAppJs = appJs.replace(SNIPPET_IMPORT_RE, `$1?v=${build}$2`)
const wasmPreload = `<link rel="preload" href="app_bg.wasm?v=${build}" as="fetch" type="application/wasm" crossorigin>`
const preloads = snippets
  .map((f) => `<link rel="modulepreload" href="${f.replaceAll("&", "&amp;").replaceAll('"', "&quot;")}?v=${build}">`)
  .join("\n")
const html = minifyHtml((preloads ? htmlTemplate.replace(PRELOAD_MARKER, () => preloads) : htmlTemplate.replace(/\r?\n<!-- modulepreload -->/, ""))
  .replace(BOOT_PRELOAD_MARKER, () => `<link rel="modulepreload" href="boot.js?v=${build}">`)
  .replace(APP_PRELOAD_MARKER, () => `<link rel="modulepreload" href="app.js?v=${build}">`)
  .replace(BOOT_SCRIPT_MARKER, () => `<script type="module" blocking="render" src="boot.js?v=${build}"></script>`)
  .replace(WASM_PRELOAD_MARKER, () => wasmPreload)
  .replace(PAGE_MARKER, () => `<script id="page" type="application/json">${json}</script>`))
writeFileSync(join(out, "app.js"), stampedAppJs)
const snippetsRoot = join(out, "snippets")
const snippetsPrefix = snippetsRoot + sep
for (const snippet of bundled.inlined) {
  const file = join(out, snippet)
  rmSync(file, { force: true })
  for (let dir = dirname(file); dir.startsWith(snippetsPrefix); dir = dirname(dir)) {
    if (readdirSync(dir).length > 0) break
    rmSync(dir, { recursive: true, force: true })
  }
}
if (bundled.inlined.size > 0 && existsSync(snippetsRoot) && readdirSync(snippetsRoot).length === 0) {
  rmSync(snippetsRoot, { recursive: true, force: true })
}
writeFileSync(join(out, "index.html"), html)
writeFileSync(join(out, "boot.js"), bootJs)
writeFileSync(join(out, "warm.js"), warmJs)
for (const [snippet, content] of snippetJs) {
  writeFileSync(join(out, snippet), content)
}
if (hasSplit) { writeFileSync(chunkLoaderPath, chunkLoaderJs); writeFileSync(splitManifestPath, splitManifestJson) }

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
for (const [snippet, content] of snippetJs) {
  digests[snippet] = sha256Hex(Buffer.from(content, "utf8"))
}
for (const pack of pluginPacks) {
  digests[pack] = sha256Hex(readFileSync(join(out, pack)))
}
if (hasSplit) {
  digests["chunk-loader.js"] = sha256Hex(Buffer.from(chunkLoaderJs, "utf8"))
  digests["split-manifest.json"] = sha256Hex(Buffer.from(splitManifestJson, "utf8"))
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
console.log(`web page: build ${build}, ${Object.keys(english).length} messages, ${snippets.length} preloaded snippets (${bundled.inlined.size} inlined), ${shell.length} files in the shell`)
