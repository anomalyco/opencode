import { dlopen, FFIType, ptr, type Pointer } from "bun:ffi"
import { existsSync } from "node:fs"
import path from "node:path"
import { fileURLToPath } from "node:url"
import {
  NativeError,
  STATUS_OK,
  type NativeBackend,
  type NativeProcessMemoryInfo,
  type NativeFileIndex,
  type NativeIndexStats,
  type NativeSearchHit,
  type NativeFindInput,
  type NativeGrepInput,
  type NativeGrepMatch,
} from "./index.js"

const encoder = new TextEncoder()
const decoder = new TextDecoder()

function resolveLibraryPath(): string | undefined {
  const env = process.env.OPENCODE_NATIVE_LIB
  if (env && existsSync(env)) return env
  const ext = process.platform === "darwin" ? "dylib" : process.platform === "win32" ? "dll" : "so"
  const name = process.platform === "win32" ? `opencode_native.${ext}` : `libopencode_native.${ext}`
  const here = path.dirname(fileURLToPath(import.meta.url))
  const candidates = [
    path.resolve(here, "../../../native-rs/target/release", name),
    path.resolve(here, "../../../../packages/native-rs/target/release", name),
    path.resolve(here, "../../../native-rs/target/debug", name),
  ]
  return candidates.find((p) => existsSync(p))
}

function loadSymbols() {
  const libPath = resolveLibraryPath()
  if (!libPath) return undefined
  try {
    return dlopen(libPath, {
      opencode_native_abi_version: { args: [], returns: FFIType.u32 },
      opencode_buf_take: { args: [FFIType.u64, FFIType.u64, FFIType.u64, FFIType.ptr], returns: FFIType.void },
      opencode_buf_free: { args: [FFIType.u64, FFIType.u64, FFIType.u64], returns: FFIType.void },
      opencode_memory_trim: { args: [], returns: FFIType.u8 },
      opencode_process_memory_info: { args: [FFIType.ptr], returns: FFIType.u32 },
      opencode_diff_count_patch: { args: [FFIType.ptr, FFIType.u64, FFIType.ptr], returns: FFIType.u32 },
      opencode_diff_align_lines: { args: [FFIType.ptr, FFIType.u64, FFIType.ptr], returns: FFIType.u32 },
      opencode_scan_find: { args: [FFIType.ptr, FFIType.u64, FFIType.ptr], returns: FFIType.u32 },
      opencode_scan_grep: { args: [FFIType.ptr, FFIType.u64, FFIType.ptr], returns: FFIType.u32 },
      opencode_skill_scan: { args: [FFIType.ptr, FFIType.u64, FFIType.ptr], returns: FFIType.u32 },
      opencode_index_create: { args: [], returns: FFIType.u64 },
      opencode_index_destroy: { args: [FFIType.u64], returns: FFIType.void },
      opencode_index_refresh: { args: [FFIType.u64, FFIType.ptr, FFIType.u64, FFIType.ptr], returns: FFIType.u32 },
      opencode_index_populate: { args: [FFIType.u64, FFIType.ptr, FFIType.u64, FFIType.ptr], returns: FFIType.u32 },
      opencode_index_populate_lines: {
        args: [FFIType.u64, FFIType.ptr, FFIType.u64, FFIType.u32, FFIType.ptr],
        returns: FFIType.u32,
      },
      opencode_index_search: {
        args: [FFIType.u64, FFIType.ptr, FFIType.u64, FFIType.i32, FFIType.u64, FFIType.ptr],
        returns: FFIType.u32,
      },
      opencode_index_stats: { args: [FFIType.u64, FFIType.ptr], returns: FFIType.u32 },
    }).symbols
  } catch {
    return undefined
  }
}

type Symbols = NonNullable<ReturnType<typeof loadSymbols>>
let cachedSymbols: Symbols | null | undefined

function getSymbols(): Symbols | undefined {
  if (cachedSymbols === undefined) {
    cachedSymbols = loadSymbols() ?? null
  }
  return cachedSymbols ?? undefined
}

function encodeArg(value: string): { buf: Uint8Array; address: Pointer | null; len: number } {
  if (value.length === 0) return { buf: EMPTY_BUF, address: null, len: 0 }
  const buf = encoder.encode(value)
  return { buf, address: ptr(buf), len: buf.byteLength }
}

const EMPTY_BUF = new Uint8Array(0)
const scratchOut = new Uint8Array(32)
const scratchView = new DataView(scratchOut.buffer)
const reusableDest = new Uint8Array(256 * 1024)

function callOutString(symbols: Symbols, invoke: (outPtr: Pointer) => number): string {
  scratchOut.fill(0)
  const code = invoke(ptr(scratchOut))
  const dataPtr = scratchView.getBigUint64(0, true)
  const len = Number(scratchView.getBigUint64(8, true))
  const cap = Number(scratchView.getBigUint64(16, true))
  let text = ""
  if (len > 0 && dataPtr !== 0n) {
    const dest = len <= reusableDest.byteLength ? reusableDest.subarray(0, len) : new Uint8Array(len)
    symbols.opencode_buf_take(dataPtr, len, cap, ptr(dest))
    text = decoder.decode(dest)
  } else if (dataPtr !== 0n && cap > 0) {
    symbols.opencode_buf_free(dataPtr, len, cap)
  }
  if (code !== STATUS_OK) {
    throw new NativeError(code, text || `native error code ${code}`)
  }
  return text
}

function callOutJson<T>(symbols: Symbols, invoke: (outPtr: Pointer) => number): T {
  return JSON.parse(callOutString(symbols, invoke)) as T
}

function requireSymbols(): Symbols {
  const s = getSymbols()
  if (!s) throw new NativeError(1, "opencode-native library unavailable")
  return s
}

export const native: NativeBackend = {
  available: () => process.env.OPENCODE_DISABLE_NATIVE !== "1" && getSymbols() !== undefined,
  abiVersion: () => requireSymbols().opencode_native_abi_version(),
  scanFind: (input: NativeFindInput) => {
    const s = requireSymbols()
    const arg = encodeArg(JSON.stringify(input))
    return callOutJson<string[]>(s, (out) => s.opencode_scan_find(arg.address, arg.len, out))
  },

  scanGrep: (input: NativeGrepInput) => {
    const s = requireSymbols()
    const arg = encodeArg(JSON.stringify(input))
    return callOutJson<NativeGrepMatch[]>(s, (out) => s.opencode_scan_grep(arg.address, arg.len, out))
  },

  skillScan: (root: string) => {
    const s = requireSymbols()
    const arg = encodeArg(root)
    return callOutJson<string[]>(s, (out) => s.opencode_skill_scan(arg.address, arg.len, out))
  },
  createFileIndex: (): NativeFileIndex => {
    const s = requireSymbols()
    let handle: bigint | null = s.opencode_index_create()
    const check = () => {
      if (handle === null || handle === 0n) throw new NativeError(1, "FileIndex already destroyed")
      return handle
    }
    return {
      refresh: (input) => {
        const h = check()
        const arg = encodeArg(JSON.stringify(input))
        return callOutJson<number>(s, (out) => s.opencode_index_refresh(h, arg.address, arg.len, out))
      },
      populate: (paths, sep = "/") => {
        const h = check()
        const lines = encodeArg(paths.join("\n"))
        const sepCode = sep.codePointAt(0) ?? 47
        return callOutJson<number>(s, (out) =>
          s.opencode_index_populate_lines(h, lines.address, lines.len, sepCode, out),
        )
      },
      search: (query, type, limit) => {
        const h = check()
        const q = encodeArg(query)
        const kind = type === "file" ? 0 : type === "directory" ? 1 : -1
        return callOutJson<NativeSearchHit[]>(s, (out) =>
          s.opencode_index_search(h, q.address, q.len, kind, limit, out),
        )
      },
      stats: () => {
        const h = check()
        return callOutJson<NativeIndexStats>(s, (out) => s.opencode_index_stats(h, out))
      },
      destroy: () => {
        if (handle !== null && handle !== 0n) {
          s.opencode_index_destroy(handle)
          handle = null
        }
      },
    }
  },
  countPatch: (patch) => {
    const s = requireSymbols()
    const p = encodeArg(patch)
    return callOutJson<{ additions: number; deletions: number }>(s, (out) =>
      s.opencode_diff_count_patch(p.address, p.len, out),
    )
  },

  alignLines: (before, after) => {
    const s = requireSymbols()
    const arg = encodeArg(JSON.stringify({ before, after }))
    const raw = callOutJson<Array<number | null>>(s, (out) => s.opencode_diff_align_lines(arg.address, arg.len, out))
    return raw.map((v) => (v === null ? undefined : v))
  },

  memoryTrim: () => {
    const s = getSymbols()
    return s ? s.opencode_memory_trim() === 1 : false
  },

  processMemoryInfo: () => {
    const s = getSymbols()
    if (!s) {
      const m = process.memoryUsage()
      return { rss_bytes: m.rss, peak_rss_bytes: m.rss, data_bytes: m.heapTotal }
    }
    return callOutJson<NativeProcessMemoryInfo>(s, (out) => s.opencode_process_memory_info(out))
  },
}
