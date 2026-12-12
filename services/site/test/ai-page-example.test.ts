import { describe, expect, test } from "bun:test"
import path from "node:path"
import { aiSnippet } from "~/component/site/product-data"

const repository = path.join(import.meta.dirname, "../../..")

function readRegion(file: string, region: string) {
  const lines = file.split("\n")
  const start = lines.findIndex((line) => new RegExp(`^\\s*// #region ${region}\\b`).test(line))
  if (start === -1) throw new Error(`Region ${region} not found`)
  const end = lines.findIndex((line, index) => index > start && /^\s*\/\/ #endregion/.test(line))
  if (end === -1) throw new Error(`Region ${region} has no #endregion`)
  const slice = lines.slice(start + 1, end)
  const indent = Math.min(...slice.filter((line) => line.trim() !== "").map((line) => /^ */.exec(line)![0].length))
  return slice.map((line) => line.slice(indent)).join("\n").trimEnd()
}

describe("/ai product page example", () => {
  test("matches the exact #region text in packages/ai/examples/basics/text.ts", async () => {
    const source = await Bun.file(path.join(repository, "packages/ai/examples/basics/text.ts")).text()
    expect(aiSnippet).toBe(readRegion(source, "text"))
  })
})