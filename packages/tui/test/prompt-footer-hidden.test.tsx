import { expect, test } from "bun:test"
import { createAppFixture } from "./fixture/app"
import { agent, model, session } from "./fixture/local"
import { directory, json } from "./fixture/tui-client"

test("hides the whole prompt footer when configured", async () => {
  const sessionID = "ses_footer_hidden"
  await using setup = await createAppFixture({
    config: {
      animations: false,
      tabs: { mode: "off" },
      session: { sidebar: "hide" },
      prompt: { footer: "hide" },
    },
    args: { sessionID },
    fetch: async (url) => {
      const location = { directory }
      if (url.pathname === "/api/agent") return json({ location, data: [agent("build")] })
      if (url.pathname === "/api/model") return json({ location, data: [model("Footer Model")] })
      if (url.pathname === `/api/session/${sessionID}`) return json({ data: session(sessionID) })
      if (url.pathname.endsWith("/message") || url.pathname.endsWith("/inbox")) return json({ data: [], cursor: {} })
    },
  })
  await setup.ready
  const frame = await setup.waitForFrame((frame) => frame.includes("Footer Model"))

  expect(frame).not.toContain("commands")
  expect(frame).not.toContain("ctrl+p")
  expect(frame).not.toContain(directory)
})
