#!/usr/bin/env bun
import { existsSync } from "node:fs"
import { copyFile, mkdir } from "node:fs/promises"
import path from "node:path"

const pkgDir = path.resolve(import.meta.dir, "..")
const srcDir = path.resolve(pkgDir, "..", "desktop", "plugins")
const dstDir = path.join(pkgDir, "gui-experimental")

const files = ["opencode.d.ts", "plugin.schema.json", "types/plugin.d.ts", "types/ui.d.ts"] as const

export async function syncGuiTypes() {
  const missing = files.map((file) => path.join(srcDir, file)).filter((file) => !existsSync(file))
  if (missing.length > 0) {
    throw new Error(
      `Missing generated desktop plugin contract files:\n${missing.map((file) => `  - ${file}`).join("\n")}\nRun \`cargo run -p opencode-plugin-spec -- --write\` from packages/desktop first.`,
    )
  }

  await Promise.all(
    files.map(async (file) => {
      const src = path.join(srcDir, file)
      const dst = path.join(dstDir, file)
      await mkdir(path.dirname(dst), { recursive: true })
      await copyFile(src, dst)
    }),
  )
}

if (import.meta.main) {
  await syncGuiTypes()
}
