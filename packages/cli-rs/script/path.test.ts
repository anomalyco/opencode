import { describe, expect, test } from "bun:test"
import { readFileSync, readdirSync } from "node:fs"
import { join } from "node:path"
import { scriptPath } from "./path.ts"

function tsFiles(directory: string): string[] {
  return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const candidate = join(directory, entry.name)
    if (entry.isDirectory()) return tsFiles(candidate)
    return candidate.endsWith(".ts") || candidate.endsWith(".tsx") ? [candidate] : []
  })
}

describe("scriptPath", () => {
  test("decodes escaped characters in a checkout path", () => {
    const result = scriptPath(
      "file:///tmp/checkout%20with%20space/packages/cli-rs/script/drift.ts",
      "..",
    )
    expect(result.includes("checkout with space")).toBe(true)
    expect(result.includes("%20")).toBe(false)
  })

  test("keeps a Windows drive letter in a native path", () => {
    const result = scriptPath(
      "file:///E:/repo%20with%20space/packages/cli-rs/script/drift.ts",
      "..",
    )
    expect(result.includes("E:")).toBe(true)
    expect(result.includes("repo with space")).toBe(true)
    expect(result.includes("%20")).toBe(false)
  })

  test("no script or parity source derives a filesystem path from URL.pathname", () => {
    const script = scriptPath(import.meta.url, ".")
    const files = [...tsFiles(script), ...tsFiles(scriptPath(import.meta.url, "../parity"))].filter(
      (file) => !file.endsWith("path.test.ts"),
    )
    const offenders = files.filter((file) =>
      /new URL\((?:[^()]|\([^()]*\))*\)\s*\.pathname/.test(readFileSync(file, "utf8")),
    )
    expect(offenders).toEqual([])
  })
})
