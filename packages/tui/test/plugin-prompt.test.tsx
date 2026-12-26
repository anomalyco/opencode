import { beforeEach, expect, test } from "bun:test"
import type { PromptRef } from "../src/component/prompt"
import { takeDraft } from "../src/component/prompt/draft-stash"
import { createPluginContext, type Registry, type usePluginHost } from "../src/plugin/api"
import { createAppFixture } from "./fixture/app"
import { copyPlugin } from "./fixture/fixture"
import { agent, model, session } from "./fixture/local"
import { directory, json } from "./fixture/tui-client"

beforeEach(() => {
  takeDraft(undefined)
})

async function home() {
  const plugin = await copyPlugin("prompt-insert")
  const setup = await createAppFixture({ config: { animations: false, plugins: [plugin.directory] } })
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("Prompt text [none]") || frame.includes("Prompt text []"))
  return { plugin, setup, text: () => setup.renderer.currentFocusedEditor?.plainText }
}

test("insert types into an empty prompt without submitting", async () => {
  const app = await home()
  await using _plugin = app.plugin
  await using setup = app.setup
  setup.mockInput.pressKey("F5")
  await setup.waitForFrame((frame) => frame.includes("Inserted true"))
  expect(app.text()).toBe("dictated")
  await setup.waitForFrame((frame) => frame.includes("Prompt text [dictated]"))
})

test("insert lands at the cursor in the middle of a draft", async () => {
  const app = await home()
  await using _plugin = app.plugin
  await using setup = app.setup
  await setup.mockInput.typeText("ab")
  await setup.waitFor(() => app.text() === "ab")
  setup.mockInput.pressArrow("left")
  setup.mockInput.pressKey("F5")
  await setup.waitFor(() => app.text() === "adictatedb")
  await setup.mockInput.typeText("!")
  await setup.waitFor(() => app.text() === "adictated!b")
})

test("insert keeps selected text, like the GUI composer", async () => {
  const app = await home()
  await using _plugin = app.plugin
  await using setup = app.setup
  await setup.mockInput.typeText("hello")
  await setup.waitFor(() => app.text() === "hello")
  setup.mockInput.pressKey("a", { super: true })
  setup.mockInput.pressKey("F5")
  await setup.waitForFrame((frame) => frame.includes("Inserted true"))
  expect(app.text()).toBe("hellodictated")
})

test("text follows typing", async () => {
  const app = await home()
  await using _plugin = app.plugin
  await using setup = app.setup
  await setup.mockInput.typeText("hello")
  await setup.waitForFrame((frame) => frame.includes("Prompt text [hello]"))
  setup.mockInput.pressBackspace()
  await setup.waitForFrame((frame) => frame.includes("Prompt text [hell]"))
})

test("text follows the prompt across screens", async () => {
  const sessionID = `ses_switch_${crypto.randomUUID()}`
  await using plugin = await copyPlugin("prompt-insert")
  await using setup = await createAppFixture({
    args: { sessionID },
    config: { animations: false, plugins: [plugin.directory] },
    fetch: async (url) => {
      const location = { directory }
      if (url.pathname === "/api/agent") return json({ location, data: [agent("build")] })
      if (url.pathname === "/api/model") return json({ location, data: [model("Switch Model")] })
      if (url.pathname === `/api/session/${sessionID}`) return json({ data: session(sessionID) })
      if (url.pathname.endsWith("/message") || url.pathname.endsWith("/inbox")) return json({ data: [], cursor: {} })
    },
  })
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("Switch Model"))
  await setup.mockInput.typeText("draft")
  await setup.waitForFrame((frame) => frame.includes("App prompt [draft]"))
  setup.mockInput.pressKey("x", { ctrl: true })
  setup.mockInput.pressKey("n")
  await setup.waitForFrame((frame) => frame.includes("Prompt text []") && frame.includes("App prompt []"))
  expect(takeDraft(sessionID)?.prompt.text).toBe("draft")
})

test("focus returns true while a prompt is mounted", async () => {
  const app = await home()
  await using _plugin = app.plugin
  await using setup = app.setup
  setup.mockInput.pressKey("F6")
  await setup.waitForFrame((frame) => frame.includes("Focused true"))
})

test("a paste chip before the inserted text still expands on submit", async () => {
  const sessionID = `ses_insert_${crypto.randomUUID()}`
  const prompted = Promise.withResolvers<{ text: string }>()
  await using plugin = await copyPlugin("prompt-insert")
  await using setup = await createAppFixture({
    args: { sessionID },
    config: { animations: false, plugins: [plugin.directory] },
    fetch: async (url, request) => {
      const location = { directory }
      if (url.pathname === "/api/agent") return json({ location, data: [agent("build")] })
      if (url.pathname === "/api/model") return json({ location, data: [model("Insert Model")] })
      if (url.pathname === `/api/session/${sessionID}`) return json({ data: session(sessionID) })
      if (url.pathname.endsWith("/message") || url.pathname.endsWith("/inbox")) return json({ data: [], cursor: {} })
      if (url.pathname.endsWith("/prompt")) {
        prompted.resolve(await request.json())
        return json({ data: {} })
      }
    },
  })
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("Insert Model"))
  const text = () => setup.renderer.currentFocusedEditor?.plainText
  await setup.mockInput.pasteBracketedText("one\ntwo\nthree\nfour")
  await setup.waitFor(() => text() === "[Pasted ~4 lines] ")
  setup.mockInput.pressKey("F5")
  await setup.waitFor(() => text() === "[Pasted ~4 lines] dictated")
  setup.mockInput.pressEnter()
  expect((await prompted.promise).text).toBe("one\ntwo\nthree\nfour dictated")
})

function context(input: { prompt?: Partial<PromptRef>; active?: boolean }) {
  const host = {
    app: {},
    client: {},
    keymap: {},
    shortcuts: {},
    keymapState: {},
    sessionTabs: {},
    prompt: { current: input.prompt },
  } as unknown as ReturnType<typeof usePluginHost>
  const registry: Registry = { has: () => false, set() {}, remove() {}, active: () => input.active ?? true }
  return createPluginContext({ host, id: "test", options: undefined, owned: [], registry }).ui.prompt
}

test("without a mounted prompt every call reports it", () => {
  const prompt = context({})
  expect(prompt.text()).toBeUndefined()
  expect(prompt.insert("x")).toBe(false)
  expect(prompt.focus()).toBe(false)
})

test("focus reports false when the prompt refuses focus", () => {
  const prompt = context({ prompt: { focused: false, focus() {} } })
  expect(prompt.focus()).toBe(false)
})

test("an inactive plugin cannot insert or focus", () => {
  const calls: string[] = []
  const prompt = context({
    active: false,
    prompt: {
      focused: true,
      insert: (text) => calls.push(text) > 0,
      focus: () => void calls.push("focus"),
    },
  })
  expect(prompt.insert("x")).toBe(false)
  expect(prompt.focus()).toBe(false)
  expect(calls).toEqual([])
})
