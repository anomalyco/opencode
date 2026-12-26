import { Global } from "@opencode/util/global"
import { Effect } from "effect"
import { createHash, randomUUID } from "node:crypto"
import { mkdir, readFile, rename, writeFile } from "node:fs/promises"
import path from "node:path"
import { SpellCatalog } from "./spell-catalog"

interface Asset {
  readonly path: string
  readonly sha256: string
  readonly bytes: number
}

export interface Dictionary {
  readonly tag: string
  readonly aff: Asset
  readonly dic: Asset
  readonly notices: readonly Asset[]
}

export interface Catalog {
  readonly source: string
  readonly commit: string
  readonly dictionaries: readonly Dictionary[]
}

const DICTIONARY_PATH = /^spell\/([A-Za-z0-9_-]+)\.(aff|dic|LICENSE\.txt)$/

export namespace SpellDictionaries {
  export interface Options {
    readonly base?: string
    readonly cache?: string
    readonly fetch?: (url: string) => Promise<Response>
  }

  export type Resolver = (key: string) => Effect.Effect<string | Uint8Array | undefined>

  export function matches(key: string) {
    return DICTIONARY_PATH.test(key)
  }

  export function make(options?: Options, catalog: Catalog = SpellCatalog): Resolver {
    const root = path.join(options?.cache ?? path.join(Global.Path.cache, "spell"), catalog.commit)
    const base = (
      options?.base ??
      process.env.OPENCODE_SPELL_DICTIONARY_URL ??
      "https://raw.githubusercontent.com/LibreOffice/dictionaries"
    ).replace(/\/+$/, "")
    const fetcher = options?.fetch ?? fetch
    const dictionaries = new Map<string, Dictionary>(catalog.dictionaries.map((entry) => [entry.tag, entry]))
    const pending = new Map<string, Promise<string | Uint8Array | undefined>>()

    async function cached(file: string, asset: Asset) {
      const bytes = await readFile(file).catch(() => undefined)
      if (!bytes || bytes.byteLength !== asset.bytes) return
      if (createHash("sha256").update(bytes).digest("hex") !== asset.sha256) return
      return bytes
    }

    async function download(asset: Asset) {
      const url = `${base}/${catalog.commit}/${asset.path.split("/").map(encodeURIComponent).join("/")}`
      const response = await fetcher(url)
      if (!response.ok) return
      const bytes = Buffer.from(await response.arrayBuffer())
      if (bytes.byteLength !== asset.bytes) return
      if (createHash("sha256").update(bytes).digest("hex") !== asset.sha256) return
      return bytes
    }

    async function ensure(asset: Asset, file: string) {
      const existing = await cached(file, asset)
      if (existing) return existing
      const bytes = await download(asset)
      if (!bytes) return
      const temporary = `${file}.${randomUUID()}.tmp`
      await mkdir(path.dirname(file), { recursive: true })
      await writeFile(temporary, bytes)
      await rename(temporary, file)
      return bytes
    }

    async function resolve(key: string) {
      const match = DICTIONARY_PATH.exec(key)
      if (!match) return
      const entry = dictionaries.get(match[1])
      if (!entry) return
      if (match[2] === "LICENSE.txt") {
        const file = path.join(root, `${entry.tag}.LICENSE.txt`)
        const existing = await readFile(file).catch(() => undefined)
        if (existing) return existing.toString("utf8")
        const notices = await Promise.all(
          entry.notices.map(async (notice) => {
            const bytes = await ensure(notice, path.join(root, "notices", notice.sha256))
            if (!bytes) return
            return `${notice.path}\n${"=".repeat(notice.path.length)}\n\n${bytes.toString("utf8").trim()}\n`
          }),
        )
        if (notices.some((notice) => notice === undefined)) return
        const text = [
          `${entry.tag} Hunspell dictionary`,
          `Source: ${catalog.source}/tree/${catalog.commit}`,
          "",
          ...notices,
        ].join("\n")
        await mkdir(path.dirname(file), { recursive: true })
        await writeFile(file, text)
        return text
      }
      const asset = match[2] === "aff" ? entry.aff : entry.dic
      const bytes = await ensure(asset, path.join(root, `${entry.tag}.${match[2]}`))
      if (!bytes) return
      return new Uint8Array(bytes)
    }

    return (key) => {
      const inflight = pending.get(key)
      if (inflight) return Effect.promise(() => inflight)
      const promise = resolve(key)
        .catch(() => undefined)
        .finally(() => pending.delete(key))
      pending.set(key, promise)
      return Effect.promise(() => promise)
    }
  }
}
