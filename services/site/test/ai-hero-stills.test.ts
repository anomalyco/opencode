import { describe, expect, test } from "bun:test"
import { createHash } from "node:crypto"
import { existsSync } from "node:fs"
import path from "node:path"
import stamp from "~/component/site/ai-stills.json"
import { extractRegion } from "~/lib/example-region"

const root = path.join(import.meta.dir, "..")
const repo = path.join(root, "../..")

// Mirrors media-manifest.test.ts's sha256 stamp: fails when tools/bash-agent.ts#hero changes until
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
