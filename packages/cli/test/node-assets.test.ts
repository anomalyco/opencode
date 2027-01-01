import { expect, test } from "bun:test"
import { fileURLToPath } from "node:url"
import { collectNodeAssets } from "../script/node-assets"
import { resolveOpencodePty } from "../script/opencode-pty"
import { nodeTarget, photonWasmAsset } from "../src/node/target"

test("collects each SEA asset key once", async () => {
  const target = nodeTarget(process.platform, process.arch)
  const assets = await collectNodeAssets(target)
  const keys = assets.map((asset) => asset.key)
  const pty = assets.filter((asset) => asset.key === target.opencodePtyAsset)

  expect(new Set(keys).size).toBe(keys.length)
  expect(pty).toHaveLength(1)
  if (process.platform === "linux" && !process.env.OPENCODE_PTY_BIN) {
    expect(pty[0].source).toContain(`@opencode/pty-linux-${process.arch}-musl`)
  }
  expect(assets.filter((asset) => asset.key === photonWasmAsset)).toEqual([
    {
      key: photonWasmAsset,
      source: fileURLToPath(import.meta.resolve(photonWasmAsset)),
    },
  ])
})

if (process.platform === "linux") {
  test("resolves the static musl opencode-pty helper on Linux", async () => {
    if (process.env.OPENCODE_PTY_BIN) return
    const asset = await resolveOpencodePty({ platform: "linux", arch: process.arch })
    expect(asset?.source).toContain(`@opencode/pty-linux-${process.arch}-musl`)
  })
}
