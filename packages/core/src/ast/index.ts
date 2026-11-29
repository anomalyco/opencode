export * as CodeAst from "./index.js"

import { native } from "#native"
import type { NativeAstCodebaseScan, NativeAstParseResult, NativeAstQueryMatch } from "../native/index.js"

export type {
  NativeAstCodebaseScan as CodebaseAstScan,
  NativeAstFileSummary as AstFileSummary,
  NativeAstParseResult as AstParseResult,
  NativeAstQueryMatch as AstQueryMatch,
  NativeAstSymbol as AstSymbol,
} from "../native/index.js"

export function available(): boolean {
  return native.available()
}

export function parse(language: string, source: string): NativeAstParseResult {
  return native.astParse(language, source)
}

export function query(language: string, source: string, sexp: string, limit = 200): NativeAstQueryMatch[] {
  return native.astQuery(language, source, sexp, limit)
}

export function scanDirectory(
  cwd: string,
  options?: { maxFiles?: number; includeSymbols?: boolean },
): NativeAstCodebaseScan {
  return native.astScanDir(cwd, options?.maxFiles ?? 10_000, options?.includeSymbols ?? true)
}
