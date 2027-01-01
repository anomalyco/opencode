import { readdir, readFile, realpath, stat } from "node:fs/promises"
import path from "node:path"
import { FSUtil } from "@opencode/util/fs-util"
import { Hash } from "@opencode/util/hash"

const MAX_GUI_WALK_DEPTH = 16
const MAX_GUI_FILES = 512
const MAX_GUI_FILE_BYTES = 2 * 1024 * 1024
const MAX_GUI_TOTAL_BYTES = 16 * 1024 * 1024
const TAR_BLOCK = 512
const TAR_NAME_MAX = 100
const TAR_PREFIX_MAX = 155
const MAX_ETAG_CACHE = 256
// Only cache stat fingerprints once every file is past coarse filesystem timestamp ticks (up to 2 s on FAT32,
// 1 s on HFS+, ~4–16 ms on ext4/NTFS) so same-tick, same-size in-place edits never hit a stale ETag.
const STABLE_AGE_MS = 2_000
const utf8Decoder = new TextDecoder("utf-8", { fatal: true })
const utf8Encoder = new TextEncoder()
const etagCache = new Map<string, { readonly fingerprint: string; readonly etag: string }>()

type GuiTextFile = { readonly path: string; readonly content: string }
type ResolvedGuiFile = {
  readonly rel: string
  readonly path: string
  readonly size: number
  readonly dev: bigint
  readonly ino: bigint
  readonly mode: bigint
  readonly mtimeNs: bigint
  readonly ctimeNs: bigint
}
type PackedGuiBundle = { readonly tar: Uint8Array; readonly etag: string }
type UnmodifiedGuiBundle = { readonly etag: string }

function isSkippedSegment(segment: string): boolean {
  return segment.startsWith(".") || segment === "node_modules" || segment === "target"
}

function hasSkippedSegment(rel: string): boolean {
  return rel.split("/").some(isSkippedSegment)
}

// Mirrors `opencode_plugin_runtime::sources::kept` so bundle packing, caps, and revision hashing match native disk reads.
function isKeptGuiFile(rel: string): boolean {
  const parts = rel.split("/")
  const name = parts.pop()
  if (!name || isSkippedSegment(name)) return false
  if (parts.some(isSkippedSegment)) return false
  if (parts[0] === "icons" && parts.length <= 3 && name.endsWith(".svg")) return true
  if (name === "plugin.toml") return true
  if (name.endsWith(".d.ts")) return false
  return (
    name.endsWith(".js") ||
    name.endsWith(".jsx") ||
    name.endsWith(".ts") ||
    name.endsWith(".tsx") ||
    name.endsWith(".json") ||
    name.endsWith(".html") ||
    name.endsWith(".css") ||
    name.endsWith(".wgsl")
  )
}

function decodeUtf8(bytes: Uint8Array): string | undefined {
  try {
    return utf8Decoder.decode(bytes)
  } catch {
    return undefined
  }
}

async function walkGuiFiles(
  directory: string,
  filter?: (rel: string) => boolean,
): Promise<{ readonly root: string; readonly entries: ResolvedGuiFile[] } | { readonly error: string } | undefined> {
  const root = await realpath(directory).catch(() => undefined)
  if (!root) return undefined
  const visited = new Set<string>([root])
  const entries: ResolvedGuiFile[] = []
  const state = { error: undefined as string | undefined }

  async function walk(rootDir: string, dir: string, depth: number): Promise<void> {
    if (depth >= MAX_GUI_WALK_DEPTH || state.error) return
    const items = await readdir(dir, { withFileTypes: true }).catch(() => [])
    for (const entry of items) {
      if (state.error) return
      if (isSkippedSegment(entry.name)) continue
      const full = path.join(dir, entry.name)
      const resolved = entry.isSymbolicLink() ? await realpath(full).catch(() => undefined) : full
      if (!resolved || !FSUtil.contains(rootDir, resolved)) continue
      const info = entry.isSymbolicLink() ? await stat(resolved, { bigint: true }).catch(() => undefined) : undefined
      const isDir = info ? info.isDirectory() : entry.isDirectory()
      if (isDir) {
        const canonDir = entry.isSymbolicLink() ? resolved : await realpath(full).catch(() => undefined)
        if (!canonDir || !FSUtil.contains(rootDir, canonDir) || visited.has(canonDir)) continue
        const canonRel = path.relative(rootDir, canonDir).replaceAll("\\", "/")
        if (canonRel && hasSkippedSegment(canonRel)) continue
        visited.add(canonDir)
        await walk(rootDir, full, depth + 1)
        continue
      }
      const isFile = info ? info.isFile() : entry.isFile()
      if (!isFile) continue
      const rel = path.relative(rootDir, full).replaceAll("\\", "/")
      if (hasSkippedSegment(rel)) continue
      if (entry.isSymbolicLink() && hasSkippedSegment(path.relative(rootDir, resolved).replaceAll("\\", "/"))) continue
      if (filter && !filter(rel)) continue
      if (entries.length >= MAX_GUI_FILES) {
        state.error = `plugin folder exceeds ${MAX_GUI_FILES} file limit`
        return
      }
      const fileInfo = info ?? (await stat(resolved, { bigint: true }).catch(() => undefined))
      if (!fileInfo || !fileInfo.isFile()) continue
      entries.push({
        rel,
        path: resolved,
        size: Number(fileInfo.size),
        dev: fileInfo.dev,
        ino: fileInfo.ino,
        mode: fileInfo.mode,
        mtimeNs: fileInfo.mtimeNs,
        ctimeNs: fileInfo.ctimeNs,
      })
    }
  }

  await walk(root, root, 0)
  if (state.error) return { error: state.error }
  entries.sort((a, b) => (a.rel < b.rel ? -1 : a.rel > b.rel ? 1 : 0))
  return { root, entries }
}

function fingerprintEntries(entries: readonly ResolvedGuiFile[]): string {
  return Hash.sha256(
    entries
      .map((entry) => `${entry.rel.length}:${entry.rel}\0${entry.dev}:${entry.ino}:${entry.mode}:${entry.size}:${entry.mtimeNs}:${entry.ctimeNs}`)
      .join("\n"),
  )
}

function splitTarPath(rel: string): { readonly prefix: Uint8Array; readonly name: Uint8Array } | undefined {
  const encoded = utf8Encoder.encode(rel)
  if (encoded.byteLength <= TAR_NAME_MAX) return { prefix: new Uint8Array(0), name: encoded }
  if (encoded.byteLength > TAR_PREFIX_MAX + 1 + TAR_NAME_MAX) return undefined
  for (let i = encoded.byteLength - 1; i > 0; i--) {
    if (encoded[i] !== 0x2f) continue
    const prefixLen = i
    const nameLen = encoded.byteLength - i - 1
    if (nameLen > TAR_NAME_MAX) return undefined
    if (prefixLen <= TAR_PREFIX_MAX && nameLen > 0) {
      return { prefix: encoded.subarray(0, i), name: encoded.subarray(i + 1) }
    }
  }
  return undefined
}

function writeAscii(target: Uint8Array, offset: number, value: string) {
  for (let i = 0; i < value.length; i++) target[offset + i] = value.charCodeAt(i)
}

function encodeUstar(
  files: readonly { readonly rel: string; readonly bytes: Uint8Array }[],
): { readonly tar: Uint8Array } | { readonly error: string } {
  const records: Array<{ readonly prefix: Uint8Array; readonly name: Uint8Array; readonly bytes: Uint8Array }> = []
  let total = TAR_BLOCK * 2
  for (const file of files) {
    const split = splitTarPath(file.rel)
    if (!split) return { error: `plugin file path exceeds tar limit: ${file.rel}` }
    records.push({ prefix: split.prefix, name: split.name, bytes: file.bytes })
    total += TAR_BLOCK + Math.ceil(file.bytes.byteLength / TAR_BLOCK) * TAR_BLOCK
  }
  const tar = new Uint8Array(total)
  let offset = 0
  for (const record of records) {
    const header = tar.subarray(offset, offset + TAR_BLOCK)
    header.set(record.name, 0)
    writeAscii(header, 100, "0000644\0")
    writeAscii(header, 108, "0000000\0")
    writeAscii(header, 116, "0000000\0")
    writeAscii(header, 124, `${record.bytes.byteLength.toString(8).padStart(11, "0")}\0`)
    // Fixed zero mtime keeps bundle bytes and ETags deterministic across identical file contents.
    writeAscii(header, 136, "00000000000\0")
    writeAscii(header, 148, "        ")
    header[156] = 0x30
    writeAscii(header, 257, "ustar\0")
    writeAscii(header, 263, "00")
    if (record.prefix.byteLength > 0) header.set(record.prefix, 345)
    let checksum = 0
    for (let i = 0; i < TAR_BLOCK; i++) checksum += header[i]
    writeAscii(header, 148, `${checksum.toString(8).padStart(6, "0")}\0 `)
    tar.set(record.bytes, offset + TAR_BLOCK)
    offset += TAR_BLOCK + Math.ceil(record.bytes.byteLength / TAR_BLOCK) * TAR_BLOCK
  }
  return { tar }
}

/** Packs a plugin's `./gui-experimental` folder into a deterministic POSIX ustar tar archive. */
export async function packGuiBundle(
  directory: string,
  isNotModified?: (etag: string) => boolean,
): Promise<PackedGuiBundle | UnmodifiedGuiBundle | { readonly error: string } | undefined> {
  const cutoffNs = BigInt(Date.now() - STABLE_AGE_MS) * 1_000_000n
  const walked = await walkGuiFiles(directory, isKeptGuiFile)
  if (!walked || "error" in walked) return walked
  const stable = walked.entries.every((entry) => entry.mtimeNs <= cutoffNs && entry.ctimeNs <= cutoffNs)
  const fingerprint = stable ? fingerprintEntries(walked.entries) : undefined
  if (fingerprint && isNotModified) {
    const cached = etagCache.get(walked.root)
    if (cached && cached.fingerprint === fingerprint && isNotModified(cached.etag)) {
      etagCache.delete(walked.root)
      etagCache.set(walked.root, cached)
      return { etag: cached.etag }
    }
  }
  const files: Array<{ readonly rel: string; readonly bytes: Uint8Array }> = []
  let totalBytes = 0
  let complete = true
  for (const entry of walked.entries) {
    if (entry.size > MAX_GUI_FILE_BYTES) {
      return { error: `plugin file exceeds ${MAX_GUI_FILE_BYTES / (1024 * 1024)} MiB limit` }
    }
    const bytes = await readFile(entry.path).catch(() => undefined)
    if (!bytes) {
      complete = false
      continue
    }
    if (bytes.byteLength !== entry.size) complete = false
    if (bytes.byteLength > MAX_GUI_FILE_BYTES) {
      return { error: `plugin file exceeds ${MAX_GUI_FILE_BYTES / (1024 * 1024)} MiB limit` }
    }
    totalBytes += bytes.byteLength
    if (totalBytes > MAX_GUI_TOTAL_BYTES) {
      return { error: `plugin folder exceeds ${MAX_GUI_TOTAL_BYTES / (1024 * 1024)} MiB total size limit` }
    }
    files.push({ rel: entry.rel, bytes })
  }
  const encoded = encodeUstar(files)
  if ("error" in encoded) return encoded
  const etag = `"${Hash.sha256(Buffer.from(encoded.tar.buffer, encoded.tar.byteOffset, encoded.tar.byteLength))}"`
  etagCache.delete(walked.root)
  if (fingerprint && complete) {
    if (etagCache.size >= MAX_ETAG_CACHE) {
      const oldest = etagCache.keys().next().value
      if (oldest !== undefined) etagCache.delete(oldest)
    }
    etagCache.set(walked.root, { fingerprint, etag })
  }
  return { tar: encoded.tar, etag }
}

export async function readGuiFiles(
  directory: string,
): Promise<{ readonly files: GuiTextFile[] } | { readonly error: string }> {
  const walked = await walkGuiFiles(directory, isKeptGuiFile)
  if (!walked) return { files: [] }
  if ("error" in walked) return walked
  const out: GuiTextFile[] = []
  let totalBytes = 0
  for (const entry of walked.entries) {
    if (entry.size > MAX_GUI_FILE_BYTES) {
      return { error: `plugin file exceeds ${MAX_GUI_FILE_BYTES / (1024 * 1024)} MiB limit` }
    }
    const bytes = await readFile(entry.path).catch(() => undefined)
    if (!bytes) continue
    if (bytes.byteLength > MAX_GUI_FILE_BYTES) {
      return { error: `plugin file exceeds ${MAX_GUI_FILE_BYTES / (1024 * 1024)} MiB limit` }
    }
    const content = decodeUtf8(bytes)
    if (content === undefined) continue
    totalBytes += bytes.byteLength
    if (totalBytes > MAX_GUI_TOTAL_BYTES) {
      return { error: `plugin folder exceeds ${MAX_GUI_TOTAL_BYTES / (1024 * 1024)} MiB total size limit` }
    }
    out.push({ path: entry.rel, content })
  }
  return { files: out }
}
