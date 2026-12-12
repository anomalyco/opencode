import { describe, expect, test } from "bun:test"
import path from "node:path"
import { aiContent } from "~/lib/ai-content"

const repository = path.join(import.meta.dirname, "../../..")

function readRegion(file: string, region: string) {
  const lines = file.split("\n")
  const parts: string[] = []
  for (let index = 0; index < lines.length; index++) {
    const id = /^\s*\/\/ #region (\S+)/.exec(lines[index])?.[1]
    if (id !== region) continue
    const end = lines.findIndex((next, at) => at > index && /^\s*\/\/ #endregion/.test(next))
    if (end === -1) throw new Error(`Region ${region} has no #endregion`)
    const slice = lines.slice(index + 1, end)
    const indent = Math.min(...slice.filter((line) => line.trim() !== "").map((line) => /^ */.exec(line)![0].length))
    parts.push(slice.map((line) => line.slice(indent)).join("\n").trimEnd())
  }
  if (parts.length === 0) throw new Error(`Region ${region} not found`)
  return parts.join("\n\n")
}

describe("/ai landing page example", () => {
  test("matches the exact #region in packages/ai/examples", async () => {
    const source = await Bun.file(path.join(repository, "packages/ai/examples", aiContent.example.file)).text()
    expect(aiContent.example.code).toBe(readRegion(source, aiContent.example.region))
  })
})