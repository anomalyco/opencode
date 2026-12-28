/**
 * Extracts a named `// #region <id>` slice from a TypeScript/Rust example file string, matching
 * `packages/ai/script/examples.ts` (supports repeated region IDs joined with a blank line, named
 * `// #endregion <id>` markers, marker filtering, and common-indent stripping).
 */
export function extractRegion(source: string, id: string) {
  const lines = source.split("\n")
  const marker = /^\s*\/\/ #(?:region|endregion)\b/
  const parts: string[] = []
  for (let i = 0; i < lines.length; i++) {
    if (lines[i].trim() !== `// #region ${id}`) continue
    const end = lines.findIndex((line, at) => {
      if (at <= i) return false
      const match = /^\s*\/\/ #endregion(?:\s+(\S+))?\s*$/.exec(line)
      return match !== null && (match[1] === undefined || match[1] === id)
    })
    if (end === -1) throw new Error(`Region ${id} has no #endregion`)
    const slice = lines.slice(i + 1, end).filter((line) => !marker.test(line))
    const indent = Math.min(...slice.filter((line) => line.trim() !== "").map((line) => /^ */.exec(line)![0].length))
    parts.push(slice.map((line) => line.slice(indent)).join("\n").trimEnd())
  }
  if (!parts.length) throw new Error(`Region ${id} not found`)
  return parts.join("\n\n")
}
