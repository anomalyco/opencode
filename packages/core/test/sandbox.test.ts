import path from "node:path"
import { describe, expect, test } from "bun:test"
import { Sandbox } from "@opencode/core/sandbox"
import { AbsolutePath } from "@opencode/core/schema"
import { Document, Info } from "@opencode/schema/config"
import { ConfigExperimental } from "@opencode/schema/config/experimental"
import { ConfigSandbox } from "@opencode/schema/config/sandbox"

const directory = path.resolve("project")
const global = AbsolutePath.make(path.resolve("global", "opencode.jsonc"))
const project = AbsolutePath.make(path.join(directory, "opencode.json"))
const document = (file: AbsolutePath, experimental: ConstructorParameters<typeof ConfigExperimental.Info>[0]) =>
  new Document({
    type: "document",
    path: file,
    info: new Info({ experimental: new ConfigExperimental.Info(experimental) }),
  })

describe("Sandbox.status", () => {
  test("reports the host when no config sets a sandbox", () => {
    expect(Sandbox.status([document(global, {})], directory)).toEqual({ enabled: false, problems: [] })
  })

  test("follows the highest-precedence config that sets the sandbox, including a turned-off one", () => {
    const mxc = new ConfigSandbox.Mxc({ backend: "mxc" })
    const off = new ConfigSandbox.Mxc({ backend: "mxc", enabled: false })
    expect(
      Sandbox.status([document(global, { sandbox: mxc }), document(project, { sandbox: off })], directory),
    ).toEqual({ enabled: false, source: project, problems: [] })
    expect(Sandbox.active([document(global, { sandbox: mxc }), document(project, { sandbox: off })])).toBeUndefined()
    expect(
      Sandbox.status([document(global, { sandbox: false }), document(project, { sandbox: mxc })], directory),
    ).toMatchObject({ enabled: true, source: project, policy: { backend: "mxc", mount: { host: directory } } })
  })

  test("is not hidden by a later config that sets other experimental options", () => {
    const mxc = new ConfigSandbox.Mxc({ backend: "mxc" })
    const entries = [document(global, { sandbox: mxc }), document(project, { subagent_depth: 2 })]
    expect(Sandbox.active(entries)).toBe(mxc)
    expect(Sandbox.status(entries, directory)).toMatchObject({ enabled: true, source: global })
  })
})
