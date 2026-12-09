import { createHash, randomUUID } from 'crypto'
import { promises as fs } from 'fs'
import path from 'path'

import { getConfigDir } from './credentials'

import type { ParseCache, ParsedSource } from '@codebuff/code-map/parse'

/** Projects whose parse caches are kept. The least recently used go first. */
const MAX_CACHED_PROJECTS = 20
/** Cap on the whole cache directory. A 6,242-file repository's cache is 3 MB. */
const MAX_CACHE_DIR_BYTES = 200_000_000
/** A file modified this recently could change again within one timestamp tick
 *  at the same size, so its parse is not stored (git's "racy clean" case). */
const RACY_WINDOW_MS = 2_000
/** A temp file this old was left by a write that never finished. */
const STALE_TEMP_MS = 60 * 60 * 1000
/** The names this cache writes. Pruning never touches any other file, since
 *  the directory is the caller's choice. */
const CACHE_FILE_NAME = /^[0-9a-f]{32}\.json$/
const TEMP_FILE_NAME = /^[0-9a-f]{32}\.json\.[0-9a-f-]{36}\.tmp$/

/** One file's stored parse, behind the stat fingerprint it was read at. */
type StoredEntry = [
  fingerprint: string,
  numLines: number,
  bytes: number,
  identifiers: string[],
  calls: string[],
]

export type SymbolIndexCache = {
  parseCache: ParseCache
  hits: () => number
  misses: () => number
  /** Stores this build's parses if they differ from the loaded ones. Never
   *  throws: a cache that cannot be written only costs the next build time. */
  save: () => Promise<void>
}

export function defaultSymbolIndexCacheDir(): string {
  return path.join(getConfigDir(), 'cache', 'symbol-index')
}

/**
 * Opens the parse cache for one project root: one JSON file per root in `dir`,
 * holding only the parses of the root's current files. A missing, corrupt or
 * other-version file reads as empty, so the build re-parses everything.
 * Returns undefined when the cache cannot be used at all.
 */
export async function openSymbolIndexCache(params: {
  dir: string
  projectRoot: string
  getVersion: () => string
}): Promise<SymbolIndexCache | undefined> {
  const { dir } = params
  const projectRoot = path.resolve(params.projectRoot)
  let version: string
  try {
    version = params.getVersion()
  } catch {
    return undefined
  }

  const rootHash = createHash('sha256').update(projectRoot).digest('hex')
  const file = path.join(dir, `${rootHash.slice(0, 32)}.json`)
  const loaded = await loadEntries({ file, version, projectRoot })
  const kept = new Map<string, StoredEntry>()
  const storable = new Map<string, string>()
  let stored = false
  let hits = 0
  let misses = 0

  const statFile = (filePath: string) =>
    fs.stat(path.join(projectRoot, filePath)).catch(() => undefined)
  // Stat every stored file at once: awaited one by one, 6,242 stats take
  // 70 ms; together, 6 ms. Each stat still precedes the file's read.
  const statsByPath = new Map(
    [...loaded.keys()].map((filePath) => [filePath, statFile(filePath)]),
  )

  const parseCache: ParseCache = {
    async get(filePath) {
      const stats = await (statsByPath.get(filePath) ?? statFile(filePath))
      if (!stats) {
        misses++
        return undefined
      }
      const fingerprint = `${stats.size}:${stats.mtimeMs}:${stats.ctimeMs}`
      if (Date.now() - stats.mtimeMs >= RACY_WINDOW_MS) {
        storable.set(filePath, fingerprint)
      }

      const entry = loaded.get(filePath)
      const parsed = decodeEntry(entry, fingerprint)
      if (!parsed) {
        misses++
        return undefined
      }
      hits++
      kept.set(filePath, entry as StoredEntry)
      return parsed
    },
    set(filePath, parsed) {
      const fingerprint = storable.get(filePath)
      if (!fingerprint) return
      kept.set(filePath, [
        fingerprint,
        parsed.numLines,
        parsed.bytes,
        parsed.identifiers,
        parsed.calls,
      ])
      stored = true
    },
  }

  return {
    parseCache,
    hits: () => hits,
    misses: () => misses,
    async save() {
      try {
        if (!stored && kept.size === loaded.size) {
          // Unchanged: only mark it recently used, so pruning keeps it.
          if (loaded.size > 0) await fs.utimes(file, new Date(), new Date())
          return
        }
        await writeAtomically({
          dir,
          file,
          text: JSON.stringify({
            version,
            projectRoot,
            files: Object.fromEntries(kept),
          }),
        })
        await pruneCacheDir({ dir, newest: file })
      } catch {
        // Best effort, see `save`.
      }
    },
  }
}

async function loadEntries(params: {
  file: string
  version: string
  projectRoot: string
}): Promise<Map<string, unknown>> {
  const { file, version, projectRoot } = params
  try {
    const data = JSON.parse(await fs.readFile(file, 'utf8'))
    if (
      data?.version === version &&
      data.projectRoot === projectRoot &&
      typeof data.files === 'object' &&
      data.files !== null &&
      !Array.isArray(data.files)
    ) {
      return new Map(Object.entries(data.files))
    }
  } catch {
    // Missing or unreadable: rebuild.
  }
  return new Map()
}

/** The stored parse when `entry` is well formed and was read at `fingerprint`. */
function decodeEntry(
  entry: unknown,
  fingerprint: string,
): ParsedSource | undefined {
  if (!Array.isArray(entry) || entry.length !== 5 || entry[0] !== fingerprint) {
    return undefined
  }
  const [, numLines, bytes, identifiers, calls] = entry
  if (
    !Number.isInteger(numLines) ||
    !Number.isInteger(bytes) ||
    !isStringArray(identifiers) ||
    !isStringArray(calls)
  ) {
    return undefined
  }
  return { numLines, bytes, identifiers, calls }
}

function isStringArray(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((item) => typeof item === 'string')
}

/** Concurrent writers each rename a complete file into place; the last wins. */
async function writeAtomically(params: {
  dir: string
  file: string
  text: string
}): Promise<void> {
  const { dir, file, text } = params
  await fs.mkdir(dir, { recursive: true, mode: 0o700 })
  const temp = `${file}.${randomUUID()}.tmp`
  try {
    await fs.writeFile(temp, text, { mode: 0o600 })
    await fs.rename(temp, file)
  } finally {
    await fs.rm(temp, { force: true })
  }
}

async function pruneCacheDir(params: {
  dir: string
  newest: string
}): Promise<void> {
  const { dir, newest } = params
  const now = Date.now()
  const caches: { file: string; mtimeMs: number; size: number }[] = []
  for (const name of await fs.readdir(dir)) {
    const file = path.join(dir, name)
    const stats = await fs.stat(file).catch(() => undefined)
    if (!stats?.isFile()) continue
    if (TEMP_FILE_NAME.test(name)) {
      if (now - stats.mtimeMs > STALE_TEMP_MS) {
        await fs.rm(file, { force: true })
      }
    } else if (CACHE_FILE_NAME.test(name)) {
      caches.push({ file, mtimeMs: stats.mtimeMs, size: stats.size })
    }
  }

  caches.sort((a, b) => b.mtimeMs - a.mtimeMs)
  let count = 0
  let bytes = 0
  for (const cache of caches) {
    count++
    bytes += cache.size
    const overBudget =
      count > MAX_CACHED_PROJECTS || bytes > MAX_CACHE_DIR_BYTES
    if (overBudget && cache.file !== newest) {
      await fs.rm(cache.file, { force: true })
    }
  }
}
