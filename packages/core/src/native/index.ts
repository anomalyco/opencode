export interface NativeGrepMatch {
  readonly path: string
  readonly line: number
  readonly offset: number
  readonly text: string
  readonly submatches: ReadonlyArray<{
    readonly text: string
    readonly start: number
    readonly end: number
  }>
}

export interface NativeFindInput {
  readonly cwd: string
  readonly pattern: string
  readonly limit: number
  readonly exclude?: readonly string[]
  readonly hidden?: boolean
  readonly follow?: boolean
  readonly allowPositiveGlobHidden?: boolean
}

export interface NativeGrepInput {
  readonly cwd: string
  readonly pattern: string
  readonly file?: string
  readonly include?: string
  readonly literal?: boolean
  readonly caseSensitive?: boolean
  readonly limit: number
}

export interface NativeSearchHit {
  readonly path: string
  readonly type: "file" | "directory"
  readonly score: number
}

export interface NativeIndexStats {
  readonly total_entries: number
  readonly file_count: number
  readonly dir_count: number
  readonly arena_bytes: number
  readonly metadata_bytes: number
}

export interface NativeShellCommand {
  readonly resource: string
  readonly words: string[]
  readonly rawWords: string[]
  readonly wordEnds?: number[]
  readonly statementHead?: true
  readonly declaration?: true
  readonly redirectWordCount?: number
  readonly redirectPrefixEnd?: number
}

export type NativeShellScanResult =
  | { readonly kind: "scanned"; readonly commands: NativeShellCommand[] }
  | { readonly kind: "opaque"; readonly reason: string }

export interface NativeAstSymbol {
  readonly kind: string
  readonly name: string
  readonly start_line: number
  readonly end_line: number
  readonly start_col: number
  readonly end_col: number
}

export interface NativeAstParseResult {
  readonly language: string
  readonly node_count: number
  readonly error_count: number
  readonly symbols: NativeAstSymbol[]
  readonly imports: string[]
}

export interface NativeAstFileSummary {
  readonly path: string
  readonly language: string
  readonly bytes: number
  readonly lines: number
  readonly node_count: number
  readonly error_count: number
  readonly symbols: NativeAstSymbol[]
}

export interface NativeAstCodebaseScan {
  readonly files_parsed: number
  readonly total_bytes: number
  readonly total_lines: number
  readonly total_nodes: number
  readonly total_symbols: number
  readonly files: NativeAstFileSummary[]
}

export interface NativeAstQueryMatch {
  readonly path: string
  readonly capture: string
  readonly start_line: number
  readonly end_line: number
  readonly text: string
}

export interface NativeProcessMemoryInfo {
  readonly rss_bytes: number
  readonly peak_rss_bytes: number
  readonly data_bytes: number
}

export interface NativeFileIndex {
  refresh(input: { cwd: string; hidden?: boolean; limit: number; exclude?: readonly string[]; sep?: string }): number
  populate(paths: readonly string[], sep?: string): number
  search(query: string, type: "file" | "directory" | undefined, limit: number): NativeSearchHit[]
  stats(): NativeIndexStats
  destroy(): void
}

export interface NativeModelsStoreStats {
  readonly providers: number
  readonly models: number
  readonly arena_bytes: number
  readonly metadata_bytes: number
  readonly is_v1: boolean
}

export interface NativeModelsProviderSummary {
  readonly key: string
  readonly id: string
  readonly name: string
  readonly env: string[]
  readonly model_count: number
}

export interface NativeModelsRawEntry {
  readonly provider: {
    readonly id: string
    readonly name: string
    readonly env: string[]
  }
  readonly model: unknown
}

export interface NativeModelsRawProvider {
  readonly id: string
  readonly name: string
  readonly env: string[]
  readonly models: Record<string, unknown>
}

export interface NativeModelsProviderRoutes {
  readonly id: string
  readonly name: string
  readonly env: string[]
  readonly models: Array<{
    readonly id: string | null
    readonly type: string | null
    readonly recommended_api?: unknown
    readonly api: Record<string, unknown>
  }>
}

export interface NativeModelsStore {
  stats(): NativeModelsStoreStats
  listProviders(): NativeModelsProviderSummary[]
  getModel(providerId: string, modelId: string): NativeModelsRawEntry | undefined
  getProvider(providerId: string): NativeModelsRawProvider | undefined
  getProviderRoutes(providerId: string): NativeModelsProviderRoutes | undefined
  destroy(): void
}

export interface NativeBackend {
  available(): boolean
  abiVersion(): number
  scanFind(input: NativeFindInput): string[]
  scanGrep(input: NativeGrepInput): NativeGrepMatch[]
  skillScan(root: string): string[]
  createFileIndex(): NativeFileIndex
  openModelsFile(filePath: string): NativeModelsStore
  openModelsJson(json: string): NativeModelsStore
  shellScan(input: string, dialect: "posix" | "bash" | "zsh" | "pwsh"): NativeShellScanResult
  astParse(lang: string, source: string): NativeAstParseResult
  astQuery(lang: string, source: string, query: string, limit?: number): NativeAstQueryMatch[]
  astScanDir(cwd: string, maxFiles?: number, includeSymbols?: boolean): NativeAstCodebaseScan
  countPatch(patch: string): { readonly additions: number; readonly deletions: number }
  alignLines(before: readonly string[], after: readonly string[]): Array<number | undefined>
  memoryTrim(): boolean
  processMemoryInfo(): NativeProcessMemoryInfo
}

export class NativeError extends Error {
  constructor(
    readonly code: number,
    message: string,
  ) {
    super(message)
  }
}

export const STATUS_OK = 0
export const STATUS_ERROR = 1
export const STATUS_INVALID_GLOB = 2
export const STATUS_INVALID_PATTERN = 3
