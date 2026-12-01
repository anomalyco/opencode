import { Result } from "effect"

const FENCE = /```(?:(json)\b[ \t]*\r?\n?|[ \t]*\r?\n)([\s\S]*?)```/gi
const MAX_SPAN_ATTEMPTS = 64

export interface ExtractJsonOptions {
  /** Whether to scan prose for an outermost balanced `{ ... }` or `[ ... ]` span. Defaults to `true`. */
  readonly balanced?: boolean
}

/**
 * Extracts and parses a single JSON value from model text without mutating or guessing broken JSON:
 * 1. Direct `JSON.parse` of the trimmed text.
 * 2. Last fenced ```json ... ``` (or bare ``` ... ```) code block.
 * 3. When `balanced` is not `false`, outermost balanced `{ ... }` or `[ ... ]` span (respecting JSON strings and escapes).
 */
export function extractJson(text: string, options?: ExtractJsonOptions): Result.Result<unknown, string> {
  const trimmed = text.trim()
  if (trimmed.length === 0) return Result.fail("Empty response: expected JSON.")

  const direct = parseJson(trimmed)
  if (Result.isSuccess(direct)) return direct

  const fenced = extractFenced(trimmed)
  if (fenced !== undefined && Result.isSuccess(fenced)) return fenced

  const balanced = options?.balanced === false ? undefined : extractBalanced(trimmed)
  if (balanced !== undefined && Result.isSuccess(balanced)) return balanced

  if (fenced !== undefined) return fenced
  if (balanced !== undefined) return balanced
  return direct
}

function parseJson(input: string): Result.Result<unknown, string> {
  return Result.try({
    try: () => JSON.parse(input) as unknown,
    catch: (error) => (error instanceof Error ? error.message : String(error)),
  })
}

function extractFenced(text: string): Result.Result<unknown, string> | undefined {
  const jsonBlocks: Array<string> = []
  const bareBlocks: Array<string> = []
  for (const match of text.matchAll(FENCE)) {
    const body = match[2]?.trim()
    if (!body) continue
    if (match[1]) {
      jsonBlocks.push(body)
      continue
    }
    bareBlocks.push(body)
  }
  const ordered = [...jsonBlocks.toReversed(), ...bareBlocks.toReversed()]
  if (ordered.length === 0) return undefined
  let lastFailure: Result.Result<unknown, string> | undefined
  for (const block of ordered) {
    const parsed = parseJson(block)
    if (Result.isSuccess(parsed)) return parsed
    lastFailure ??= parsed
  }
  return lastFailure
}

function extractBalanced(text: string): Result.Result<unknown, string> | undefined {
  const lastClose = Math.max(text.lastIndexOf("}"), text.lastIndexOf("]"))
  if (lastClose === -1) return undefined
  let lastFailure: Result.Result<unknown, string> | undefined
  let attempts = 0
  for (let start = 0; start < lastClose && attempts < MAX_SPAN_ATTEMPTS; start++) {
    const ch = text[start]
    if (ch !== "{" && ch !== "[") continue
    const end = findBalancedEnd(text, start, lastClose)
    if (end === -1) continue
    attempts++
    const parsed = parseJson(text.slice(start, end + 1))
    if (Result.isSuccess(parsed)) return parsed
    lastFailure ??= parsed
  }
  return lastFailure
}

function findBalancedEnd(text: string, start: number, limit: number): number {
  const stack: Array<string> = [text[start] === "{" ? "}" : "]"]
  let inString = false
  let escaped = false
  for (let i = start + 1; i <= limit; i++) {
    const ch = text[i]
    if (inString) {
      if (escaped) {
        escaped = false
        continue
      }
      if (ch === "\\") {
        escaped = true
        continue
      }
      if (ch === '"') inString = false
      continue
    }
    if (ch === '"') {
      inString = true
      continue
    }
    if (ch === "{") {
      stack.push("}")
      continue
    }
    if (ch === "[") {
      stack.push("]")
      continue
    }
    if (ch === "}" || ch === "]") {
      if (stack.pop() !== ch) return -1
      if (stack.length === 0) return i
    }
  }
  return -1
}
