import { expect, test } from "bun:test"
import path from "node:path"
import { takeDraft } from "../../src/component/prompt/draft-stash"
import type { Config } from "../../src/config"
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

test("with session history on, a session recalls only its own prompts while home recalls every session's", async () => {
  await using state = await tmpdir()
  await using setup = await sessionComposer(state.path, { experimental: { "session-history": true } })

  setup.mockInput.pressArrow("up")
  expect(editorText(setup)).toBe("hello")
  setup.mockInput.pressArrow("up")
  expect(editorText(setup)).toBe("hello")
  // Leave each composer empty so it stashes no draft for later tests.
  newer(setup)
  expect(editorText(setup)).toBe("")

  setup.mockInput.pressKey("F6")
  await setup.waitFor(() => setup.renderer.currentFocusedEditor !== undefined && editorText(setup) === "")
  setup.mockInput.pressArrow("up")
  expect(editorText(setup)).toBe("hello")
  setup.mockInput.pressArrow("up")
  expect(editorText(setup)).toBe("elsewhere")
  newer(setup)
  expect(editorText(setup)).toBe("hello")
  setup.mockInput.pressArrow("down")
  expect(editorText(setup)).toBe("")
})

test("a session recalls every session's prompts until session history is turned on", async () => {
  await using state = await tmpdir()
  await using setup = await sessionComposer(state.path, { debug: { devtools: true } })

  setup.mockInput.pressArrow("up")
  expect(editorText(setup)).toBe("hello")
  setup.mockInput.pressArrow("up")
  expect(editorText(setup)).toBe("elsewhere")
  newer(setup)
  expect(editorText(setup)).toBe("hello")
  setup.mockInput.pressArrow("down")
  expect(editorText(setup)).toBe("")

  await enableSessionHistory(setup)

  setup.mockInput.pressArrow("up")
  expect(editorText(setup)).toBe("hello")
  setup.mockInput.pressArrow("up")
  expect(editorText(setup)).toBe("hello")
  newer(setup)
  expect(editorText(setup)).toBe("")
})

test("turning session history on mid-recall restarts at the session's newest prompt and keeps the draft", async () => {
  await using state = await tmpdir()
  await using setup = await sessionComposer(state.path, { debug: { devtools: true } })

  await setup.mockInput.typeText("unsent")
  // The first Up moves the cursor to the start of the draft.
  setup.mockInput.pressArrow("up")
  setup.mockInput.pressArrow("up")
  expect(editorText(setup)).toBe("hello")
  setup.mockInput.pressArrow("up")
  expect(editorText(setup)).toBe("elsewhere")

  await enableSessionHistory(setup)

  // An edited recalled entry still blocks recall.
  await setup.mockInput.typeText("x")
  setup.mockInput.pressArrow("up")
  setup.mockInput.pressArrow("up")
  expect(editorText(setup)).toBe("xelsewhere")
  setup.mockInput.pressKey("DELETE")
  setup.mockInput.pressArrow("up")
  expect(editorText(setup)).toBe("hello")
  newer(setup)
  expect(editorText(setup)).toBe("unsent")
  setup.mockInput.pressKey("c", { ctrl: true })
  expect(editorText(setup)).toBe("")
})

test("turning session history on mid-recall in a session with no prompts of its own still returns to the draft", async () => {
  await using state = await tmpdir()
  await using setup = await sessionComposer(state.path, { debug: { devtools: true } }, true)

  await setup.mockInput.typeText("unsent")
  setup.mockInput.pressArrow("up")
  setup.mockInput.pressArrow("up")
  expect(editorText(setup)).toBe("hello")
  setup.mockInput.pressArrow("up")
  expect(editorText(setup)).toBe("elsewhere")

  await enableSessionHistory(setup)

  setup.mockInput.pressArrow("up")
  expect(editorText(setup)).toBe("elsewhere")
  newer(setup)
  expect(editorText(setup)).toBe("unsent")
  setup.mockInput.pressKey("c", { ctrl: true })
  expect(editorText(setup)).toBe("")
})

test("clearing a long prompt records it under its session", async () => {
  await using state = await tmpdir()
  await using setup = await sessionComposer(state.path, { experimental: { "session-history": true } })
  const text = "long enough to be kept in history"
  const last = async () =>
    JSON.parse((await Bun.file(path.join(state.path, "prompt-history.jsonl")).text()).trimEnd().split("\n").at(-1)!)

  await setup.mockInput.typeText(text)
  setup.mockInput.pressKey("c", { ctrl: true })
  expect(editorText(setup)).toBe("")
  await setup.waitFor(async () => (await last()).text === text)
  expect(await last()).toMatchObject({ text, sessionID: "ses_chosen" })

  setup.mockInput.pressArrow("up")
  expect(editorText(setup)).toBe(text)
  newer(setup)
  expect(editorText(setup)).toBe("")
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

// Submits "hello" from home into ses_chosen; history also holds "elsewhere" from ses_other. With `open`, ses_other
// sent "hello" too and ses_chosen opens with no prompts of its own.
async function sessionComposer(state: string, config: Pick<Config.Info, "experimental" | "debug"> = {}, open = false) {
  takeDraft(undefined)
  takeDraft("ses_chosen")
  const file = path.join(state, "prompt-history.jsonl")
  await Bun.write(
    file,
    (open ? ["elsewhere", "hello"] : ["elsewhere"])
      .map((text) => JSON.stringify({ text, pasted: [], sessionID: "ses_other" }))
      .join("\n"),
  )
  const location = {
    directory: "/tmp/opencode/packages/tui",
    project: { id: "project", directory: "/tmp/opencode", canonical: "/tmp/opencode" },
  }
  const prompts: string[] = []
  const setup = await createAppFixture({
    state,
    args: open ? { sessionID: "ses_chosen" } : { newSessionID: "ses_chosen" },
    config: { animations: false, keybinds: { "session.new": "f6" }, ...config },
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
  if (open) return setup
  const home = setup.renderer.currentFocusedEditor!

  await setup.mockInput.typeText("hello")
  setup.mockInput.pressEnter()
  await setup.waitFor(() => prompts.length === 1)
  await setup.waitFor(() => setup.renderer.currentFocusedEditor !== home && editorText(setup) === "")
  return setup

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
}

async function enableSessionHistory(setup: AppFixture) {
  const composer = setup.renderer.currentFocusedEditor
  const lines = setup.captureCharFrame().split("\n")
  const y = lines.findIndex((line) => line.includes("Experiments"))
  await setup.mockMouse.click(lines[y]!.indexOf("Experiments") + 1, y)
  await setup.waitForFrame((frame) => frame.includes("Session history"))
  await setup.mockInput.typeText("Session history")
  setup.mockInput.pressEnter()
  await setup.waitFor(() => setup.config().experimental?.["session-history"] === true)
  setup.mockInput.pressEscape()
  await setup.waitFor(() => setup.renderer.currentFocusedEditor === composer)
}

// An entry recalled by Up puts the cursor at the start; the first Down moves it to the end.
function newer(setup: AppFixture) {
  setup.mockInput.pressArrow("down")
  setup.mockInput.pressArrow("down")
}

function editorText(setup: AppFixture) {
  return setup.renderer.currentFocusedEditor?.plainText
}

type AppFixture = Awaited<ReturnType<typeof createAppFixture>>
