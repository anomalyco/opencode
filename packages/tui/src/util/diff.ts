export interface PatchHunk {
  readonly patch: string
  readonly header?: string
  readonly rows?: number
}

export interface AddedPatchChunk {
  readonly patch: string
  readonly lines: readonly string[]
  readonly rows: number
}

/**
 * Splits a new-file patch into chunks of `size` lines, each a valid patch with its own `@@ -0,0 +start,count @@`
 * header. Returns undefined for anything else: patches with context or removed lines would need old and new line
 * numbers recomputed at every cut, so they are not split.
 */
export function splitAddedPatch(patch: string, size: number): AddedPatchChunk[] | undefined {
  const header = /^@@ -0,0 \+1,(\d+) @@[^\n]*\n/m.exec(patch)
  if (!header) return
  const count = Number(header[1])
  const lines = patch
    .slice(header.index + header[0].length)
    .replace(/\n$/, "")
    .split("\n")
  const marker = lines.at(-1)?.startsWith("\\ No newline at end of file") ? lines.pop() : undefined
  if (lines.length !== count || lines.some((line) => !line.startsWith("+"))) return
  const prefix = patch.slice(0, header.index)
  return Array.from({ length: Math.ceil(count / size) }, (_, index) => {
    const start = index * size
    const slice = lines.slice(start, start + size)
    return {
      patch: `${prefix}@@ -0,0 +${start + 1},${slice.length} @@\n${slice.join("\n")}${marker && start + size >= count ? `\n${marker}` : ""}`,
      lines: slice,
      rows: slice.length,
    }
  })
}

export function splitPatchHunks(patch: string): PatchHunk[] {
  const starts = [...patch.matchAll(/^@@ -\d+(?:,\d+)? \+\d+(?:,\d+)? @@.*$/gm)].map((match) => match.index)
  if (starts.length <= 1) return [{ patch }]

  const prefix = patch.slice(0, starts[0])
  return starts.map((start, index) => {
    const end = starts[index + 1] ?? patch.length
    const lineEnd = patch.indexOf("\n", start)
    return {
      header: patch.slice(start, lineEnd === -1 ? end : lineEnd),
      patch: prefix + patch.slice(start, end),
      rows: splitRows(patch.slice(start, end)),
    }
  })
}

function splitRows(hunk: string) {
  const end = hunk.endsWith("\n") ? hunk.length - 1 : hunk.length
  let index = hunk.indexOf("\n") + 1
  if (index === 0 || index > end) return 0

  let rows = 0
  const lineEnd = (start: number) => {
    const newline = hunk.indexOf("\n", start)
    return newline === -1 || newline > end ? end : newline
  }
  while (index <= end) {
    const line = lineEnd(index)
    const prefix = index < line ? hunk.charCodeAt(index) : 0
    if (prefix === 32 || prefix === 0) {
      rows++
      index = line + 1
      continue
    }
    if (prefix === 92) {
      index = line + 1
      continue
    }

    let additions = 0
    let deletions = 0
    while (index <= end) {
      const next = lineEnd(index)
      const marker = index < next ? hunk.charCodeAt(index) : 0
      if (marker === 43) additions++
      else if (marker === 45) deletions++
      else break
      index = next + 1
    }
    if (additions === 0 && deletions === 0) index = line + 1
    rows += Math.max(additions, deletions)
  }

  return rows
}
