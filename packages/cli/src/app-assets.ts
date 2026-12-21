import { Effect, Option } from "effect"
import { readFileSync, statSync } from "node:fs"
import path from "node:path"
import { brotliDecompressSync } from "node:zlib"
import { AppArchive } from "./app-archive"
import { OPENCODE_LOCAL } from "./version"

export type AssetMap = Readonly<Record<string, string | Uint8Array>>
/** Each asset's brotli-compressed bytes, when the build embedded them. */
export type BrotliMap = Readonly<Record<string, Uint8Array>>

const DEFAULT_WEB_DIR = path.resolve(import.meta.dirname, "../../desktop/target/web")

export const load = Effect.fn("cli.app-assets.load")(function* () {
  const embedded = yield* Effect.tryPromise(() => import("virtual:opencode-app-assets")).pipe(
    Effect.map((module) => AppArchive.decode(module.default())),
    Effect.option,
  )
  if (Option.isSome(embedded) && Object.keys(embedded.value).length > 0)
    return {
      files: lazy(embedded.value, (key) => brotliDecompressSync(embedded.value[key]!)),
      brotli: embedded.value,
      immutable: true,
    }
  if (process.env.OPENCODE_WEB_DIR?.trim()) {
    return { files: diskAssets(), brotli: undefined, immutable: false }
  }
  if (!OPENCODE_LOCAL) {
    // Explicit headless binaries (`--skip-web-ui`) embed an empty archive; keep API routes working cleanly.
    if (Option.isSome(embedded)) return { files: {} as AssetMap, brotli: undefined, immutable: true }
    return yield* Effect.fail(new Error("Web UI assets are missing from the CLI build"))
  }
  return { files: diskAssets(), brotli: undefined, immutable: false }
})

// Resolves local Rune Web assets on demand from OPENCODE_WEB_DIR (or packages/desktop/target/web), so a running dev
// server picks up the first build, newly generated snippets, removed files, and overwritten bytes without restarting.
function diskAssets(): AssetMap {
  return new Proxy(
    {},
    {
      get: (_, key) => {
        if (typeof key !== "string" || key.length === 0 || key.endsWith(".br") || key.endsWith(".map")) return
        const explicit = process.env.OPENCODE_WEB_DIR?.trim()
        const root = explicit ? path.resolve(explicit) : DEFAULT_WEB_DIR
        const target = path.resolve(root, key)
        if (!target.startsWith(root + path.sep)) return
        try {
          if (!statSync(target).isFile()) return
          const body = readFileSync(target)
          return isText(key) ? body.toString() : body
        } catch {
          return
        }
      },
    },
  )
}

function lazy(assets: Readonly<Record<string, unknown>>, load: (key: string) => Uint8Array): AssetMap {
  // ETag revalidation makes retaining decompressed copies in the server unnecessary.
  return new Proxy(
    {},
    {
      get: (_, key) => {
        if (typeof key !== "string" || assets[key] === undefined) return
        const body = load(key)
        return isText(key) ? Buffer.from(body).toString() : body
      },
    },
  )
}

function isText(file: string) {
  return file === "_headers" || /\.(?:css|html|js|json|svg|txt|webmanifest|xml)$/.test(file)
}
