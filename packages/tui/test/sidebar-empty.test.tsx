import { expect, test } from "bun:test"
import { InputRenderable } from "@opentui/core"
import { createAppFixture } from "./fixture/app"
import { copyPlugin } from "./fixture/fixture"
import { agent, model, session } from "./fixture/local"
import { directory, json } from "./fixture/tui-client"

test("an empty sidebar keeps its slots available to plugins", async () => {
  await using plugin = await copyPlugin("sidebar-content")
  const sessionID = "ses_sidebar_empty"
  await using setup = await createAppFixture({
    width: 140,
    height: 30,
    config: {
      animations: false,
      keybinds: { "opencode.settings": "f6" },
      tabs: { mode: "off" },
      session: { sidebar: "auto" },
      plugins: [plugin.directory],
    },
    args: { sessionID },
    fetch: async (url) => {
      const location = { directory }
      if (url.pathname === "/api/agent") return json({ location, data: [agent("build")] })
      if (url.pathname === "/api/model") return json({ location, data: [model("Sidebar Model")] })
      if (url.pathname === `/api/session/${sessionID}`)
        return json({ data: { ...session(sessionID), title: "Sidebar Title" } })
      if (url.pathname.endsWith("/message") || url.pathname.endsWith("/inbox")) return json({ data: [], cursor: {} })
    },
  })
  await setup.ready
  await setup.waitForFrame(
    (frame) => frame.includes("Sidebar Title") && frame.includes("Plugin sidebar ready") && frame.includes(directory),
  )

  setup.mockInput.pressKey("F6")
  await setup.waitForFrame((frame) => frame.includes("Settings"))
  await setup.waitFor(() => setup.renderer.currentFocusedRenderable instanceof InputRenderable)
  setup.mockInput.typeText("Sidebar contents")
  await setup.waitForFrame((frame) => frame.includes("Sidebar contents") && frame.includes("show"))
  setup.mockInput.pressArrow("right")
  await setup.waitForFrame((frame) => frame.includes("Sidebar contents") && frame.includes("empty"))
  setup.mockInput.pressEscape()

  const frame = await setup.waitForFrame(
    (frame) => !frame.includes("Sidebar Title") && !frame.includes(directory) && frame.includes("Plugin sidebar ready"),
  )
  expect(frame).not.toContain("Context")
})
