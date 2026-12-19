export * as VcsPatch from "./patch.js"

import { formatPatch, structuredPatch } from "diff"

// Effectively "full file" context; adapters use it when no context is requested. Git doubles this
// value when merging nearby hunks, in a C `long` that is 32-bit on Windows: from 2^30 up it
// overflows and git emits the whole file once per change, so stay well below that.
export const PATCH_CONTEXT_LINES = 1_000_000
export const MAX_PATCH_BYTES = 10_000_000
export const MAX_TOTAL_PATCH_BYTES = 10_000_000

const GIT_DIFF_HEADER = "diff --git "
const GIT_DIFF_BOUNDARY = "\ndiff --git "

export interface Patch {
  readonly text: string
  readonly truncated: boolean
}

export const emptyPatch = (file: string) =>
  `Index: ${file}\n===================================================================\n--- ${file}\t\n+++ ${file}\t\n`

export const addPatch = (file: string, content: string) =>
  formatPatch(structuredPatch(file, file, "", content, "", "", { context: 0 }))

export const deletePatch = (file: string, content: string) =>
  formatPatch(structuredPatch(file, file, content, "", "", "", { context: 0 }))

/** Count changed lines in a unified diff by scanning hunk bodies after `@@ ` headers. */
export const countPatch = (patch: string) => {
  let additions = 0
  let deletions = 0
  let inHunk = false
  let pos = 0
  const length = patch.length
  while (pos < length) {
    const end = patch.indexOf("\n", pos)
    const lineEnd = end === -1 ? length : end
    const first = patch.charCodeAt(pos)
    if (first === 100 && patch.startsWith(GIT_DIFF_HEADER, pos)) {
      inHunk = false
      pos = lineEnd + 1
      continue
    }
    if (first === 64 && patch.startsWith("@@ ", pos)) {
      inHunk = true
      pos = lineEnd + 1
      continue
    }
    if (inHunk) {
      if (first === 43) additions++
      if (first === 45) deletions++
    }
    pos = lineEnd + 1
  }
  return { additions, deletions }
}

const parseQuotedPath = (value: string) => {
  let out = ""
  for (let idx = 1; idx < value.length; idx++) {
    const char = value[idx]
    if (char === '"') return { value: out, end: idx + 1 }
    if (char !== "\\") {
      out += char
      continue
    }

    const next = value[++idx]
    if (next === "t") {
      out += "\t"
      continue
    }
    if (next === "n") {
      out += "\n"
      continue
    }
    if (next === "r") {
      out += "\r"
      continue
    }
    if (next === '"' || next === "\\") {
      out += next
      continue
    }
    out += next ?? ""
  }
}

const parsePathToken = (value: string) => {
  if (!value.startsWith('"')) return value.split("\t")[0]
  return parseQuotedPath(value)?.value ?? value
}

const fileFromDiffPath = (value: string | undefined) => {
  if (!value || value === "/dev/null") return
  const file = parsePathToken(value)
  if (file.startsWith("a/") || file.startsWith("b/")) return file.slice(2)
  return file
}

const fileFromGitHeader = (header: string) => {
  if (header.startsWith('"')) {
    const first = parseQuotedPath(header)
    const second = first ? header.slice(first.end).trimStart() : undefined
    if (!second) return
    if (!second.startsWith('"')) return fileFromDiffPath(second)
    return fileFromDiffPath(parseQuotedPath(second)?.value)
  }

  const separator = header.indexOf(" b/")
  if (separator === -1) return
  return fileFromDiffPath(header.slice(separator + 1))
}

const fileFromPatchChunk = (chunk: string) => {
  const next = /^\+\+\+ (.+)$/m.exec(chunk)?.[1]
  const before = /^--- (.+)$/m.exec(chunk)?.[1]
  const file = fileFromDiffPath(next) ?? fileFromDiffPath(before)
  if (file) return file

  const header = /^diff --git (.+)$/m.exec(chunk)?.[1]
  return fileFromGitHeader(header ?? "")
}

/** Split `git diff`-format output into per-file chunks, dropping a trailing partial chunk when truncated. */
export const splitGitPatch = (patch: Patch) => {
  const text = patch.text
  if (!text) return []
  const chunks: string[] = []
  const initial = text.startsWith(GIT_DIFF_HEADER) ? 0 : text.indexOf(GIT_DIFF_BOUNDARY)
  if (initial === -1) return []
  let start = initial > 0 || text.charCodeAt(0) === 10 ? initial + 1 : 0
  while (true) {
    const next = text.indexOf(GIT_DIFF_BOUNDARY, start)
    if (next === -1) {
      if (!patch.truncated) chunks.push(text.slice(start))
      return chunks
    }
    chunks.push(text.slice(start, next + 1))
    start = next + 1
  }
}

/** Map per-file chunks by the file they touch, concatenating chunks for the same file. */
export const chunksByFile = (patch: Patch, fallback: (index: number) => string | undefined) =>
  splitGitPatch(patch).reduce((acc, chunk, index) => {
    const file = fileFromPatchChunk(chunk) ?? fallback(index)
    if (!file) return acc
    acc.set(file, (acc.get(file) ?? "") + chunk)
    return acc
  }, new Map<string, string>())
