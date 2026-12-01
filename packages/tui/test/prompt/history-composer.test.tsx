import { expect, test } from "bun:test"
import path from "node:path"
import { takeDraft } from "../../src/component/prompt/draft-stash"
import { createAppFixture } from "../fixture/app"
import { tmpdir } from "../fixture/fixture"
import { json } from "../fixture/tui-client"

async function composerWithHistory(state: string) {
  takeDraft(undefined)
  const file = path.join(state, "prompt-history.jsonl")
  // Matching the oldest entry lets Up recall "previous" even before the draft restoration fix.
  const entries = ["echo pen", "previous"].map((text) => JSON.stringify({ text, mode: "normal", pasted: [] }))
  await Bun.write(file, entries.join("\n"))
  const setup = await createAppFixture({ state })
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("commands"))
  // Loading history rewrites the file with a trailing newline.
  await setup.waitFor(async () => (await Bun.file(file).text()).endsWith("\n"))
  return setup
}

test("down past the newest entry restores the draft text and shell mode", async () => {
  await using state = await tmpdir()
  await using setup = await composerWithHistory(state.path)
  const editor = setup.renderer.currentFocusedEditor!

  await setup.mockInput.typeText("!echo pen")
  setup.mockInput.pressKey("HOME")
  setup.mockInput.pressArrow("up")
  expect(editor.plainText).toBe("previous")
  await setup.waitForFrame((frame) => frame.includes("previous") && !frame.includes("Shell"))

  setup.mockInput.pressKey("END")
  setup.mockInput.pressArrow("down")
  expect(editor.plainText).toBe("echo pen")
  await setup.waitForFrame((frame) => frame.includes("Shell"))
})

test("a session recalls only its own prompts while home recalls every session's", async () => {
  takeDraft(undefined)
  takeDraft("ses_chosen")
  await using state = await tmpdir()
  const file = path.join(state.path, "prompt-history.jsonl")
  await Bun.write(file, JSON.stringify({ text: "elsewhere", pasted: [], sessionID: "ses_other" }))
  const location = {
    directory: "/tmp/opencode/packages/tui",
    project: { id: "project", directory: "/tmp/opencode", canonical: "/tmp/opencode" },
  }
  const prompts: string[] = []
  await using setup = await createAppFixture({
    state: state.path,
    args: { newSessionID: "ses_chosen" },
    config: { animations: false, keybinds: { "session.new": "f6" } },
    fetch: async (url, request) => {
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider") return json({ location, data: [{ id: "demo", name: "Demo" }] })
      if (url.pathname === "/api/model")
        return json({ location, data: [{ id: "model", providerID: "demo", name: "Demo Model", variants: [] }] })
      if (url.pathname === "/api/session" && request.method === "POST") {
        const record: { id: string } = await request.json()
        return json({ data: session(record.id) })
      }
      if (/^\/api\/session\/[^/]+\/prompt$/.test(url.pathname)) {
        prompts.push(url.pathname.split("/")[3] ?? "")
        return json({ data: {} })
      }
      if (/^\/api\/session\/[^/]+\/(message|inbox|permission)$/.test(url.pathname))
        return json({ data: [], cursor: {} })
      if (/^\/api\/session\/[^/]+\/(agent|model)$/.test(url.pathname)) return new Response(null, { status: 204 })
      if (url.pathname === "/api/session/ses_chosen") return json({ data: session("ses_chosen") })
      return undefined
    },
  })
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("Demo Model"))
  await setup.waitFor(async () => (await Bun.file(file).text()).endsWith("\n"))
  const home = setup.renderer.currentFocusedEditor!

  await setup.mockInput.typeText("hello")
  setup.mockInput.pressEnter()
  await setup.waitFor(() => prompts.length === 1)
  await setup.waitFor(() => setup.renderer.currentFocusedEditor !== home && editorText() === "")
  setup.mockInput.pressArrow("up")
  expect(editorText()).toBe("hello")
  setup.mockInput.pressArrow("up")
  expect(editorText()).toBe("hello")
  // Leave each composer empty so it stashes no draft for later tests.
  newer()
  expect(editorText()).toBe("")

  setup.mockInput.pressKey("F6")
  await setup.waitFor(() => setup.renderer.currentFocusedEditor !== undefined && editorText() === "")
  setup.mockInput.pressArrow("up")
  expect(editorText()).toBe("hello")
  setup.mockInput.pressArrow("up")
  expect(editorText()).toBe("elsewhere")
  newer()
  newer()
  expect(editorText()).toBe("")

  // A recalled entry puts the cursor at the start; the first Down moves it to the end.
  function newer() {
    setup.mockInput.pressArrow("down")
    setup.mockInput.pressArrow("down")
  }

  function editorText() {
    return setup.renderer.currentFocusedEditor?.plainText
  }

  function session(id: string) {
    return {
      id,
      location: { directory: location.directory },
      projectID: "project",
      cost: 0,
      tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
      time: { created: 0, updated: 0 },
    }
  }
})

test("clearing a recalled entry drops the draft so down stays empty", async () => {
  await using state = await tmpdir()
  await using setup = await composerWithHistory(state.path)
  const editor = setup.renderer.currentFocusedEditor!

  await setup.mockInput.typeText("unsent")
  setup.mockInput.pressKey("HOME")
  setup.mockInput.pressArrow("up")
  expect(editor.plainText).toBe("previous")

  setup.mockInput.pressKey("c", { ctrl: true })
  expect(editor.plainText).toBe("")
  setup.mockInput.pressArrow("down")
  expect(editor.plainText).toBe("")
})
