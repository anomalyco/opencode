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

export interface NativeBackend {
  available(): boolean
  abiVersion(): number
  scanFind(input: NativeFindInput): string[]
  scanGrep(input: NativeGrepInput): NativeGrepMatch[]
  skillScan(root: string): string[]
  createFileIndex(): NativeFileIndex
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
