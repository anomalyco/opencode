export interface NativeProcessMemoryInfo {
  readonly rss_bytes: number
  readonly peak_rss_bytes: number
  readonly data_bytes: number
}

export interface NativeBackend {
  available(): boolean
  abiVersion(): number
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
