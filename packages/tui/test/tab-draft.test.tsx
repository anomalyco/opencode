import { expect, test } from "bun:test"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"
import { tmpdir } from "./fixture/fixture"
import { takeDraft } from "../src/component/prompt/draft-stash"

test("switching tabs restores the draft and cursor in the focused composer", async () => {
  const sessions = ["ses_draft_a", "ses_draft_b"].map((id) => ({
    id,
    title: id,
    projectID: "project",
    location: { directory },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 1, updated: 2 },
  }))
  for (const session of sessions) takeDraft(session.id)
  await using plugin = await tmpdir()
  await Bun.write(
    `${plugin.path}/tui.tsx`,
    `export default {id: "draft-tabs", setup(ctx) {
      ctx.keymap.layer(() => ({commands: [{id: "open.second", title: "Second", bind: "f8",
        run: () => ctx.ui.router.navigate({type: "session", sessionID: "ses_draft_b"})}]}))
    }}`,
  )
  await using app = await createAppFixture({
    config: {
      animations: false,
      experimental: { "new-designs": true },
      tabs: { mode: "on", scope: "cwd" },
      keybinds: { "session.tab.previous": "<leader>k", "session.tab.next": "<leader>j" },
      plugins: [plugin.path],
    },
    args: { sessionID: sessions[0].id },
    fetch: ({ pathname }) => {
      if (pathname === "/api/session") return json({ data: sessions, cursor: {} })
      const session = sessions.find((s) => pathname.startsWith(`/api/session/${s.id}`))
      if (!session) return
      if (pathname.endsWith(session.id)) return json({ data: session })
      if (pathname.endsWith("/message"))
        return json({
          data: [{ type: "user", id: session.id, text: `content ${session.id}`, time: { created: 1 } }],
          cursor: {},
        })
      return json({ data: [] })
    },
  })
  await app.ready
  const ready = async (index: number) => {
    await app.waitForFrame((frame) => frame.includes(`content ${sessions[index].id}`))
    await app.waitForVisualIdle()
  }
  await ready(0)
  app.mockInput.pressKey("F8")
  await ready(1)
  app.mockInput.pressKey("x", { ctrl: true })
  app.mockInput.pressKey("k")
  await ready(0)
  await app.mockInput.typeText("unfinished")
  app.mockInput.pressArrow("left")
  app.mockInput.pressKey("x", { ctrl: true })
  app.mockInput.pressKey("j")
  await ready(1)
  expect(app.renderer.currentFocusedEditor?.plainText).toBe("")
  app.mockInput.pressKey("x", { ctrl: true })
  app.mockInput.pressKey("k")
  await ready(0)
  expect(app.renderer.currentFocusedEditor?.plainText).toBe("unfinished")
  expect(app.renderer.currentFocusedEditor?.cursorOffset).toBe(9)
})
