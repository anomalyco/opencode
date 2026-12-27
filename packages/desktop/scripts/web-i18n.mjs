// The web build's messages: each non-source locale packed as a schema-hashed dense JSON tuple
// `["<fnv1a64_hex16>", <bootMap>, [<string|null>, ...]]`, with layers merged in `locales.json`'s
// order (later layer winning, matching `rune_i18n::codegen`), written as `<out>/<id>.json` for
// `boot.js` and `crates/opencode-i18n/src/web.rs`. The module carries the source locale alone.
// Usage: node (or bun) scripts/web-i18n.mjs <out dir>
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs"
import { join } from "node:path"
import { fileURLToPath } from "node:url"

const PLURAL_CATS = new Set(["zero", "one", "two", "few", "many", "other"])
// Keep in sync with `SHARED` and the `rune.web.` filter in `scripts/web-page.mjs`.
const SHARED = new Set(["server.connect.address.invalid"])
const FNV_OFFSET_BASIS = 0xcbf29ce484222325n
const FNV_PRIME = 0x100000001b3n
const FNV_MASK = 0xffffffffffffffffn

const out = process.argv[2]
if (!out) throw new Error("usage: node scripts/web-i18n.mjs <out dir>")
const dir = join(fileURLToPath(new URL("..", import.meta.url)), "crates", "opencode-i18n", "locales")
const manifest = JSON.parse(readFileSync(join(dir, "locales.json"), "utf8"))
if (!Array.isArray(manifest.locales) || manifest.locales.length === 0) {
  throw new Error("locales.json lists no locales")
}
const layers = Array.isArray(manifest.layers) ? manifest.layers.filter((layer) => typeof layer === "string") : []

const messages = manifest.locales.map((locale) => {
  const merged = Object.create(null)
  for (const layer of layers) {
    const file = join(dir, layer, `${locale.id}.json`)
    if (!existsSync(file)) continue
    for (const [key, value] of Object.entries(JSON.parse(readFileSync(file, "utf8")))) {
      if (typeof value === "string") merged[key] = value
    }
  }
  return merged
})

const source = messages[0]
const plurals = new Set()
for (const key of Object.keys(source)) {
  if (!key.endsWith(".other")) continue
  const base = key.slice(0, -6)
  if (Object.hasOwn(source, `${base}.one`)) plurals.add(base)
}

const pluralKeys = new Set()
const keySet = new Set(Object.keys(source))
for (const locale of messages) {
  for (const key of Object.keys(locale)) {
    const dot = key.lastIndexOf(".")
    if (dot >= 0 && plurals.has(key.slice(0, dot)) && PLURAL_CATS.has(key.slice(dot + 1))) {
      keySet.add(key)
      pluralKeys.add(key)
    }
  }
}
const keys = [...keySet].sort((a, b) => Buffer.compare(Buffer.from(a, "utf8"), Buffer.from(b, "utf8")))

let hash = FNV_OFFSET_BASIS
for (const key of keys) {
  for (const byte of Buffer.from(key, "utf8")) {
    hash = ((hash ^ BigInt(byte)) * FNV_PRIME) & FNV_MASK
  }
  hash = ((hash ^ 0xffn) * FNV_PRIME) & FNV_MASK
}
const keysHash = hash.toString(16).padStart(16, "0")

// Match `rune_i18n::catalog::fallback_parents` (RFC 4647 §3.4) so source-identical strings are
// only deduplicated when fallback resolves directly to the source locale with matching direction
// (avoiding intermediate BCP 47 ancestors and `rune_i18n`'s LRI/PDI isolation on RTL -> LTR misses).
const firstLocaleByTag = new Map()
const normalizedTags = manifest.locales.map((locale, index) => {
  const tag = String(typeof locale.tag === "string" ? locale.tag : locale.id)
    .trim()
    .split(/[-_]/)
    .filter(Boolean)
    .join("-")
    .toLowerCase()
  if (tag && !firstLocaleByTag.has(tag)) firstLocaleByTag.set(tag, index)
  return tag
})
function hasSourceParent(index) {
  let candidate = normalizedTags[index]
  while (true) {
    const dash = candidate.lastIndexOf("-")
    if (dash < 0) return true
    candidate = candidate.slice(0, dash)
    while (candidate.length - candidate.lastIndexOf("-") - 1 === 1) {
      const prev = candidate.lastIndexOf("-")
      if (prev < 0) return true
      candidate = candidate.slice(0, prev)
    }
    const parent = firstLocaleByTag.get(candidate)
    if (parent !== undefined) return parent === 0
  }
}
const sourceRtl = manifest.locales[0].rtl === true

mkdirSync(out, { recursive: true })
let bytes = 0
for (let i = 1; i < manifest.locales.length; i++) {
  const locale = manifest.locales[i]
  const merged = messages[i]
  const boot = Object.create(null)
  for (const key of Object.keys(merged)) {
    if (key.startsWith("rune.web.") || SHARED.has(key)) boot[key] = merged[key]
  }
  const canDedupe = (locale.rtl === true) === sourceRtl && hasSourceParent(i)
  // Phase 1 emits full-length `string | null` arrays so older cached Wasm tabs stay compatible;
  // integer run-length encoding and trailing elision wait for Phase 2 once the updated
  // `web_dense.rs` decoder is deployed or locale JSONs move to a versioned pathname.
  const dense = keys.map((key) => {
    // Keep plural category keys explicit so missing `base.<cat>` stays distinct from `base.other`.
    if (!Object.hasOwn(merged, key) || (canDedupe && !pluralKeys.has(key) && merged[key] === source[key])) {
      return null
    }
    return merged[key]
  })
  const text = JSON.stringify([keysHash, boot, dense])
  bytes += Buffer.byteLength(text, "utf8")
  writeFileSync(join(out, `${locale.id}.json`), text)
}
console.log(`web i18n: ${manifest.locales.length - 1} locales, ${bytes} bytes`)
