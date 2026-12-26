/** @jsxImportSource @opentui/solid */
import { InputRenderable } from "@opentui/core"
import { expect, test } from "bun:test"
import { mkdir, symlink } from "node:fs/promises"
import path from "node:path"
import { createAppFixture } from "./fixture/app"
import { copyPlugin, tmpdir } from "./fixture/fixture"
import { updatePluginDirectives } from "../src/plugin/context"

async function createBetaPlugin() {
  const root = await tmpdir()
  const directory = path.join(root.path, "beta")
  const entry = path.join(directory, "tui.tsx")
  const source = (version: string) => `/** @jsxImportSource @opentui/solid */
import { Plugin } from "@opencode/plugin/tui"

export default Plugin.define({
  id: "fixture.beta",
  setup(context) {
    context.ui.slot({ append: "home.footer", render: () => <text>beta ${version}</text> })
  },
})
`
  await mkdir(directory)
  await symlink(path.join(import.meta.dir, "../node_modules"), path.join(directory, "node_modules"))
  await Bun.write(entry, source("v1"))
  return { directory, entry, source, [Symbol.asyncDispose]: root[Symbol.asyncDispose] }
}

test("disabling a configured TUI plugin persists across unrelated plugin hot reload, TUI restart, and re-enable", async () => {
  await using first = await copyPlugin("setup-keymap")
  await using beta = await createBetaPlugin()
  const initialPlugins = [{ package: first.directory, options: { kept: true } }, beta.directory]

  let persisted: Awaited<ReturnType<typeof createAppFixture>> extends infer T
    ? T extends { config: () => infer C }
      ? C
      : never
    : never

  {
    await using setup = await createAppFixture({
      config: { animations: false, plugins: initialPlugins },
    })
    await setup.ready
    await setup.waitForFrame((frame) => frame.includes("beta v1"))

    // Open /plugins and disable fixture.setup-keymap.
    await setup.mockInput.typeText("/plugins")
    await setup.waitForFrame((frame) => frame.includes("/plugins"))
    setup.mockInput.pressEnter()
    await setup.waitForFrame((frame) => frame.includes("fixture.setup-keymap"))
    await setup.waitFor(() => setup.renderer.currentFocusedEditor instanceof InputRenderable)
    await setup.mockInput.typeText("setup-keymap")
    await setup.waitForFrame((frame) => frame.includes("disable"))
    setup.mockInput.pressEnter()
    await setup.waitForFrame((frame) => frame.includes("inactive"))
    setup.mockInput.pressEscape()

    // Package declaration + options must stay intact alongside the disable directive.
    await setup.waitFor(() => (setup.config().plugins ?? []).includes("-fixture.setup-keymap"))
    expect(setup.config().plugins).toEqual([
      { package: first.directory, options: { kept: true } },
      beta.directory,
      "-fixture.setup-keymap",
    ])

    // Editing the unrelated second plugin triggers hot reload; the disabled plugin must stay inactive.
    await Bun.write(beta.entry, beta.source("v2"))
    await setup.waitForFrame((frame) => frame.includes("beta v2"))
    await setup.mockInput.typeText("/plugins")
    await setup.waitForFrame((frame) => frame.includes("/plugins"))
    setup.mockInput.pressEnter()
    await setup.waitForFrame((frame) => frame.includes("fixture.setup-keymap"))
    await setup.waitFor(() => setup.renderer.currentFocusedEditor instanceof InputRenderable)
    await setup.mockInput.typeText("setup-keymap")
    await setup.waitForFrame((frame) => frame.includes("fixture.setup-keymap"))
    expect(setup.captureCharFrame()).toContain("inactive")

    persisted = setup.config()
  }

  // Restarting with the saved config must keep fixture.setup-keymap inactive until re-enabled.
  await using restarted = await createAppFixture({ config: persisted! })
  await restarted.ready
  await restarted.waitForFrame((frame) => frame.includes("beta v2"))
  await restarted.mockInput.typeText("/plugins")
  await restarted.waitForFrame((frame) => frame.includes("/plugins"))
  restarted.mockInput.pressEnter()
  await restarted.waitForFrame((frame) => frame.includes("fixture.setup-keymap"))
  await restarted.waitFor(() => restarted.renderer.currentFocusedEditor instanceof InputRenderable)
  await restarted.mockInput.typeText("setup-keymap")
  await restarted.waitForFrame((frame) => frame.includes("inactive"))

  // Re-enabling activates the plugin and removes the disable directive while keeping options.
  restarted.mockInput.pressEnter()
  await restarted.waitForFrame((frame) => frame.includes("Fixture ready generation 1"))
  await restarted.waitFor(() => !(restarted.config().plugins ?? []).includes("-fixture.setup-keymap"))
  expect(restarted.config().plugins).toEqual([{ package: first.directory, options: { kept: true } }, beta.directory])
})

test("updatePluginDirectives preserves package declarations, options, and wildcard precedence", () => {
  // Builtin toggle adds/removes -<id> cleanly.
  expect(updatePluginDirectives(undefined, { id: "opencode.stats", enabled: false })).toEqual(["-opencode.stats"])
  expect(updatePluginDirectives(["-opencode.stats"], { id: "opencode.stats", enabled: true })).toEqual([])

  // External package whose npm spec equals its plugin ID keeps the package entry intact.
  expect(updatePluginDirectives(["my-plugin"], { id: "my-plugin", enabled: false, target: "my-plugin" })).toEqual([
    "my-plugin",
    "-my-plugin",
  ])
  expect(
    updatePluginDirectives(["my-plugin", "-my-plugin"], { id: "my-plugin", enabled: true, target: "my-plugin" }),
  ).toEqual(["my-plugin"])

  // Wildcard disable directive keeps an explicit positive directive on re-enable.
  expect(updatePluginDirectives(["-*", "-repro.alpha"], { id: "repro.alpha", enabled: true })).toEqual([
    "-*",
    "repro.alpha",
  ])
})
