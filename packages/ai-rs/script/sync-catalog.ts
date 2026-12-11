#!/usr/bin/env bun
/**
 * Syncs the bundled models.dev provider catalogs for `opencode-ai`
 * (`crates/opencode-ai/catalog/<provider>.json`).
 *
 * Usage:
 *   bun script/sync-catalog.ts                     # copy from packages/ai/src/providers/catalog/
 *   bun script/sync-catalog.ts --check             # verify zero drift against packages/ai
 *   bun script/sync-catalog.ts --from-models-dev [path-or-url]
 *                                                  # regenerate via packages/ai/script/catalog.ts then sync
 */
import path from "node:path"

const PROVIDERS = ["anthropic", "openai", "opencode"] as const
const root = path.resolve(import.meta.dir, "..")
const tsCatalogDir = path.resolve(root, "../ai/src/providers/catalog")
const rsCatalogDir = path.resolve(root, "crates/opencode-ai/catalog")

const args = process.argv.slice(2)
const check = args.includes("--check")
const fromModelsDevIndex = args.indexOf("--from-models-dev")

if (fromModelsDevIndex !== -1) {
  const source = args[fromModelsDevIndex + 1]
  const cmd = [process.execPath, path.resolve(root, "../ai/script/catalog.ts"), ...(source ? [source] : [])]
  const proc = Bun.spawn(cmd, { stdout: "inherit", stderr: "inherit" })
  if ((await proc.exited) !== 0) process.exit(1)
}

let drifted = false
for (const provider of PROVIDERS) {
  const srcPath = path.join(tsCatalogDir, `${provider}.json`)
  const dstPath = path.join(rsCatalogDir, `${provider}.json`)
  const srcText = await Bun.file(srcPath).text()
  if (check) {
    const dstFile = Bun.file(dstPath)
    const dstText = (await dstFile.exists()) ? await dstFile.text() : null
    if (dstText !== srcText) {
      console.error(`Catalog drift detected for ${provider}.json — run \`bun script/sync-catalog.ts\``)
      drifted = true
    }
    continue
  }
  await Bun.write(dstPath, srcText)
  console.log(`Synced ${provider}.json (${srcText.length} bytes)`)
}

if (drifted) process.exit(1)