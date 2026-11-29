import { dlopen, FFIType, ptr, type Pointer } from "bun:ffi"
import { existsSync } from "node:fs"
import path from "node:path"
import { fileURLToPath } from "node:url"
import {
  NativeError,
  STATUS_OK,
  type NativeAstCodebaseScan,
  type NativeAstParseResult,
  type NativeAstQueryMatch,
  type NativeBackend,
  type NativeFileIndex,
  type NativeFindInput,
  type NativeGrepInput,
  type NativeGrepMatch,
  type NativeIndexStats,
  type NativeModelsProviderRoutes,
  type NativeModelsProviderSummary,
  type NativeModelsRawEntry,
  type NativeModelsRawProvider,
  type NativeModelsStore,
  type NativeModelsStoreStats,
  type NativeProcessMemoryInfo,
  type NativeSearchHit,
  type NativeShellScanResult,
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
      opencode_models_open_file: { args: [FFIType.ptr, FFIType.u64, FFIType.ptr], returns: FFIType.u32 },
      opencode_models_open_json: { args: [FFIType.ptr, FFIType.u64, FFIType.ptr], returns: FFIType.u32 },
      opencode_models_close: { args: [FFIType.u64], returns: FFIType.void },
      opencode_models_list_providers: { args: [FFIType.u64, FFIType.ptr], returns: FFIType.u32 },
      opencode_models_get_model: {
        args: [FFIType.u64, FFIType.ptr, FFIType.u64, FFIType.ptr, FFIType.u64, FFIType.ptr],
        returns: FFIType.u32,
      },
      opencode_models_get_provider: {
        args: [FFIType.u64, FFIType.ptr, FFIType.u64, FFIType.ptr],
        returns: FFIType.u32,
      },
      opencode_models_get_provider_routes: {
        args: [FFIType.u64, FFIType.ptr, FFIType.u64, FFIType.ptr],
        returns: FFIType.u32,
      },
      opencode_index_search: {
        args: [FFIType.u64, FFIType.ptr, FFIType.u64, FFIType.i32, FFIType.u64, FFIType.ptr],
        returns: FFIType.u32,
      },
      opencode_index_stats: { args: [FFIType.u64, FFIType.ptr], returns: FFIType.u32 },
      opencode_shell_scan: {
        args: [FFIType.ptr, FFIType.u64, FFIType.ptr, FFIType.u64, FFIType.ptr],
        returns: FFIType.u32,
      },
      opencode_ast_parse: {
        args: [FFIType.ptr, FFIType.u64, FFIType.ptr, FFIType.u64, FFIType.ptr],
        returns: FFIType.u32,
      },
      opencode_ast_query: {
        args: [FFIType.ptr, FFIType.u64, FFIType.ptr, FFIType.u64, FFIType.ptr, FFIType.u64, FFIType.u64, FFIType.ptr],
        returns: FFIType.u32,
      },
      opencode_ast_scan_dir: {
        args: [FFIType.ptr, FFIType.u64, FFIType.u64, FFIType.u8, FFIType.ptr],
        returns: FFIType.u32,
      },
      opencode_diff_count_patch: { args: [FFIType.ptr, FFIType.u64, FFIType.ptr], returns: FFIType.u32 },
      opencode_diff_align_lines: { args: [FFIType.ptr, FFIType.u64, FFIType.ptr], returns: FFIType.u32 },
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

  openModelsFile: (filePath) => {
    const s = requireSymbols()
    const arg = encodeArg(filePath)
    const opened = callOutJson<{ id: string; stats: NativeModelsStoreStats }>(s, (out) =>
      s.opencode_models_open_file(arg.address, arg.len, out),
    )
    return wrapModelsStore(s, opened)
  },

  openModelsJson: (json) => {
    const s = requireSymbols()
    const arg = encodeArg(json)
    const opened = callOutJson<{ id: string; stats: NativeModelsStoreStats }>(s, (out) =>
      s.opencode_models_open_json(arg.address, arg.len, out),
    )
    return wrapModelsStore(s, opened)
  },

  shellScan: (input, dialect) => {
    const s = requireSymbols()
    const a = encodeArg(input)
    const d = encodeArg(dialect)
    return callOutJson<NativeShellScanResult>(s, (out) =>
      s.opencode_shell_scan(a.address, a.len, d.address, d.len, out),
    )
  },

  astParse: (lang, source) => {
    const s = requireSymbols()
    const l = encodeArg(lang)
    const src = encodeArg(source)
    return callOutJson<NativeAstParseResult>(s, (out) =>
      s.opencode_ast_parse(l.address, l.len, src.address, src.len, out),
    )
  },

  astQuery: (lang, source, query, limit = 200) => {
    const s = requireSymbols()
    const l = encodeArg(lang)
    const src = encodeArg(source)
    const q = encodeArg(query)
    return callOutJson<NativeAstQueryMatch[]>(s, (out) =>
      s.opencode_ast_query(l.address, l.len, src.address, src.len, q.address, q.len, limit, out),
    )
  },

  astScanDir: (cwd, maxFiles = 10_000, includeSymbols = true) => {
    const s = requireSymbols()
    const c = encodeArg(cwd)
    return callOutJson<NativeAstCodebaseScan>(s, (out) =>
      s.opencode_ast_scan_dir(c.address, c.len, maxFiles, includeSymbols ? 1 : 0, out),
    )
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

function wrapModelsStore(s: Symbols, opened: { id: string; stats: NativeModelsStoreStats }): NativeModelsStore {
  let handle: bigint | null = BigInt(opened.id)
  const check = () => {
    if (handle === null || handle === 0n) throw new NativeError(1, "ModelsStore already destroyed")
    return handle
  }
  return {
    stats: () => opened.stats,
    listProviders: () => {
      const h = check()
      return callOutJson<NativeModelsProviderSummary[]>(s, (out) => s.opencode_models_list_providers(h, out))
    },
    getModel: (providerId, modelId) => {
      const h = check()
      const p = encodeArg(providerId)
      const m = encodeArg(modelId)
      return (
        callOutJson<NativeModelsRawEntry | null>(s, (out) =>
          s.opencode_models_get_model(h, p.address, p.len, m.address, m.len, out),
        ) ?? undefined
      )
    },
    getProvider: (providerId) => {
      const h = check()
      const p = encodeArg(providerId)
      return (
        callOutJson<NativeModelsRawProvider | null>(s, (out) =>
          s.opencode_models_get_provider(h, p.address, p.len, out),
        ) ?? undefined
      )
    },
    getProviderRoutes: (providerId) => {
      const h = check()
      const p = encodeArg(providerId)
      return (
        callOutJson<NativeModelsProviderRoutes | null>(s, (out) =>
          s.opencode_models_get_provider_routes(h, p.address, p.len, out),
        ) ?? undefined
      )
    },
    destroy: () => {
      if (handle !== null && handle !== 0n) {
        s.opencode_models_close(handle)
        handle = null
      }
    },
  }
}
