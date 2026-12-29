import { readdir, readFile, realpath, stat } from "node:fs/promises"
import path from "node:path"
import { Plugin } from "@opencode/schema/plugin"
import { FSUtil } from "@opencode/util/fs-util"

const MAX_GUI_WALK_DEPTH = 16
const MAX_GUI_FILES = 512
const MAX_GUI_FILE_BYTES = 2 * 1024 * 1024
const MAX_GUI_TOTAL_BYTES = 16 * 1024 * 1024
const utf8Decoder = new TextDecoder("utf-8", { fatal: true })

// Mirrors `opencode_plugin_runtime::sources::kept` so web/remote clients receive the exact file set
// native desktop reads from disk.
function isKeptGuiFile(rel: string): boolean {
  const parts = rel.split("/")
  const name = parts.pop()
  if (!name) return false
  if (parts.some((dir) => dir.startsWith(".") || dir === "node_modules" || dir === "target")) return false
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

export async function readGuiFiles(
  directory: string,
): Promise<{ readonly files: Plugin.GuiFile[] } | { readonly error: string }> {
  const root = await realpath(directory).catch(() => undefined)
  if (!root) return { files: [] }
  const visited = new Set<string>([root])
  const out: Plugin.GuiFile[] = []
  const state = { totalBytes: 0, error: undefined as string | undefined }

  async function walk(rootDir: string, dir: string, depth: number): Promise<void> {
    if (depth >= MAX_GUI_WALK_DEPTH || state.error) return
    const entries = await readdir(dir, { withFileTypes: true }).catch(() => [])
    for (const entry of entries) {
      if (state.error) return
      const full = path.join(dir, entry.name)
      const resolved = entry.isSymbolicLink() ? await realpath(full).catch(() => undefined) : full
      if (!resolved || !FSUtil.contains(rootDir, resolved)) continue
      const info = entry.isSymbolicLink() ? await stat(resolved).catch(() => undefined) : undefined
      const isDir = info ? info.isDirectory() : entry.isDirectory()
      if (isDir) {
        if (entry.name.startsWith(".") || entry.name === "node_modules" || entry.name === "target") continue
        const canonDir = entry.isSymbolicLink() ? resolved : await realpath(full).catch(() => undefined)
        if (!canonDir || !FSUtil.contains(rootDir, canonDir) || visited.has(canonDir)) continue
        visited.add(canonDir)
        await walk(rootDir, full, depth + 1)
        continue
      }
      const isFile = info ? info.isFile() : entry.isFile()
      if (!isFile) continue
      const rel = path.relative(rootDir, full).replaceAll("\\", "/")
      if (!isKeptGuiFile(rel)) continue
      if (out.length >= MAX_GUI_FILES) {
        state.error = `plugin folder exceeds ${MAX_GUI_FILES} file limit`
        return
      }
      const fileInfo = info ?? (await stat(resolved).catch(() => undefined))
      if (!fileInfo || !fileInfo.isFile()) continue
      if (fileInfo.size > MAX_GUI_FILE_BYTES) {
        state.error = `plugin file exceeds ${MAX_GUI_FILE_BYTES / (1024 * 1024)} MiB limit`
        return
      }
      const bytes = await readFile(resolved).catch(() => undefined)
      if (!bytes) continue
      if (bytes.byteLength > MAX_GUI_FILE_BYTES) {
        state.error = `plugin file exceeds ${MAX_GUI_FILE_BYTES / (1024 * 1024)} MiB limit`
        return
      }
      const content = decodeUtf8(bytes)
      if (content === undefined) continue
      const nextTotal = state.totalBytes + bytes.byteLength
      if (nextTotal > MAX_GUI_TOTAL_BYTES) {
        state.error = `plugin folder exceeds ${MAX_GUI_TOTAL_BYTES / (1024 * 1024)} MiB total size limit`
        return
      }
      state.totalBytes = nextTotal
      out.push({ path: rel, content })
    }
  }

  await walk(root, root, 0)
  if (state.error) return { error: state.error }
  out.sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0))
  return { files: out }
}
