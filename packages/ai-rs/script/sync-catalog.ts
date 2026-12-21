#!/usr/bin/env bun
/**
 * Syncs the bundled models.dev provider catalogs for `opencode-ai`
 * (`crates/opencode-ai/catalog/<provider>.json`).
 *
 * Called automatically by `packages/ai/script/catalog.ts` (`bun run --cwd packages/ai catalog`).
 *
 * Usage:
 *   bun script/sync-catalog.ts                     # copy from packages/ai/src/providers/catalog/
 *   bun script/sync-catalog.ts --check             # verify zero drift against packages/ai
 *   bun script/sync-catalog.ts --from-models-dev [path-or-url]
 *                                                  # regenerate both TS and Rust catalogs via packages/ai/script/catalog.ts
 */
import path from "node:path"

const root = path.resolve(import.meta.dir, "..")
const tsCatalogDir = path.resolve(root, "../ai/src/providers/catalog")
const rsCatalogDir = path.resolve(root, "crates/opencode-ai/catalog")

function listCatalogFiles(dir: string) {
  return [...new Bun.Glob("*.json").scanSync(dir)].sort()
}

export async function syncCatalogs(options?: { check?: boolean; providers?: readonly string[] }) {
  const check = options?.check ?? false
  const files = options?.providers
    ? [...options.providers].sort().map((provider) => `${provider}.json`)
    : check
      ? [...new Set([...listCatalogFiles(tsCatalogDir), ...listCatalogFiles(rsCatalogDir)])].sort()
      : listCatalogFiles(tsCatalogDir)

  let drifted = false
  for (const file of files) {
    const srcFile = Bun.file(path.join(tsCatalogDir, file))
    const dstPath = path.join(rsCatalogDir, file)
    const dstFile = Bun.file(dstPath)
    const srcText = (await srcFile.exists()) ? await srcFile.text() : null
    if (check) {
      const dstText = (await dstFile.exists()) ? await dstFile.text() : null
      if (dstText !== srcText) {
        console.error(`Catalog drift detected for ${file} — run \`bun run --cwd packages/ai catalog\``)
        drifted = true
      }
      continue
    }
    if (srcText === null) {
      throw new Error(`Missing TS catalog ${file} in ${tsCatalogDir}`)
    }
    await Bun.write(dstPath, srcText)
    console.log(`Synced ${file} (${srcText.length} bytes)`)
  }

  return !drifted
}

if (import.meta.main) {
  const args = process.argv.slice(2)
  const check = args.includes("--check")
  const fromModelsDevIndex = args.indexOf("--from-models-dev")

  if (fromModelsDevIndex !== -1) {
    const source = args[fromModelsDevIndex + 1]
    const cmd = [process.execPath, path.resolve(root, "../ai/script/catalog.ts"), ...(source ? [source] : [])]
    const proc = Bun.spawn(cmd, { stdout: "inherit", stderr: "inherit" })
    process.exit(await proc.exited)
  }

  if (!(await syncCatalogs({ check }))) process.exit(1)
}
