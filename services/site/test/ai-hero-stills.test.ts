import { describe, expect, test } from "bun:test"
import { createHash } from "node:crypto"
import { existsSync } from "node:fs"
import path from "node:path"
import stamp from "~/component/site/ai-stills.json"

const root = path.join(import.meta.dir, "..")
const repo = path.join(root, "../..")

function extractRegion(source: string, id: string) {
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

// Mirrors media-manifest.test.ts's sha256 stamp: fails when basics/text.ts#docs changes until
// `bun script/ai-hero-stills.ts` re-renders the /ai hero and card WebP stills.
describe("/ai hero stills", () => {
  test("all three stills exist on disk", () => {
    for (const file of [
      "public/product-videos/heroes/ai-landscape-light.webp",
      "public/product-videos/heroes/ai-landscape-dark.webp",
      "public/product-videos/card-loops/ai.webp",
    ]) {
      expect(existsSync(path.join(root, file))).toBe(true)
    }
  })

  test("stills match the current tools/bash-agent.ts#hero region (run `bun script/ai-hero-stills.ts` if stale)", async () => {
    const code = extractRegion(await Bun.file(path.join(repo, stamp.source)).text(), stamp.region)
    const current = createHash("sha256").update(code).digest("hex").slice(0, 16)
    expect(current).toBe(stamp.sha256)
  })
})