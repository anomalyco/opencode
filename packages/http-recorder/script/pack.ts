#!/usr/bin/env bun
import { $ } from "bun"
import { fileURLToPath } from "node:url"

const dir = fileURLToPath(new URL("..", import.meta.url))

export const pack = async () => {
  process.chdir(dir)
  await $`bun run build`
  const original = await Bun.file("package.json").text()
  // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion -- package.json is validated by the package schema and build checks.
  const pkg = JSON.parse(original) as {
    readonly name: string
    readonly version: string
    exports: Record<string, string | { readonly types: string; readonly import: string }>
  }

  for (const [key, value] of Object.entries(pkg.exports)) {
    if (typeof value !== "string") continue
    const file = value.replace("./src/", "./dist/").replace(/\.ts$/, "")
    pkg.exports[key] = { types: `${file}.d.ts`, import: `${file}.js` }
  }
  await Bun.write("package.json", JSON.stringify(pkg, null, 2))
  try {
    const archive = `${pkg.name.replace(/^@/, "").replace("/", "-")}-${pkg.version}.tgz`
    await $`bun pm pack --filename ${archive}`
    return fileURLToPath(new URL(`../${archive}`, import.meta.url))
  } finally {
    await Bun.write("package.json", original)
  }
}

export const withPackedArchive = async <A>(use: (archive: string) => Promise<A>) => {
  const archive = await pack()
  try {
    return await use(archive)
  } finally {
    const file = Bun.file(archive)
    if (await file.exists()) await file.delete()
  }
}

if (import.meta.main) await pack()
