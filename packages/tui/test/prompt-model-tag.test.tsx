import { beforeEach, expect, test } from "bun:test"
import { takeDraft } from "../src/component/prompt/draft-stash"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

const session = {
  id: "ses_model_tag",
  title: "Model tag",
  projectID: "proj_test",
  agent: "build",
  model: { providerID: "demo", id: "model" },
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}

beforeEach(() => {
  takeDraft(undefined)
  takeDraft(session.id)
})

const location = { directory, project: { id: "proj_test", directory, canonical: directory } }

async function mount(mentions?: "files" | "models") {
  const searches: string[] = []
  const submitted = Promise.withResolvers<Record<string, unknown>>()
  const command = Promise.withResolvers<Record<string, unknown>>()
  const setup = await createAppFixture({
    width: 100,
    height: 30,
    config: { animations: false, tabs: { mode: "off" }, prompt: { mentions } },
    args: { sessionID: session.id },
    fetch: async (url, request) => {
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/message`) return json({ data: [], cursor: {} })
      if (url.pathname === `/api/session/${session.id}/inbox`) return json({ data: [] })
      if (url.pathname === "/api/agent")
        return json({
          location,
          data: [
            { id: "build", mode: "primary", hidden: false, permissions: [] },
            { id: "oracle", mode: "subagent", hidden: false, permissions: [] },
          ],
        })
      if (url.pathname === "/api/provider") return json({ location, data: [{ id: "demo", name: "Demo" }] })
      if (url.pathname === "/api/command") return json({ location, data: [{ name: "review", template: "" }] })
      if (url.pathname === "/api/model")
        return json({
          location,
          data: [
            { id: "model", providerID: "demo", name: "Demo Model", variants: [] },
            { id: "astra-6", providerID: "demo", name: "Astra 6", variants: [{ id: "high" }] },
            { id: "claude-fable-5-1", providerID: "demo", name: "Fable 5.1", variants: [{ id: "xhigh" }] },
          ],
        })
      if (url.pathname === "/api/fs/find") {
        searches.push(url.searchParams.get("query") ?? "")
        return json({ location, data: [{ path: "src/fable.tsx", type: "file" }] })
      }
      if (request.method !== "POST") return
      if (url.pathname === `/api/session/${session.id}/command`) {
        command.resolve((await request.json()) as Record<string, unknown>)
        return json({ data: {} })
      }
      if (url.pathname === `/api/session/${session.id}/prompt`) {
        const body = (await request.json()) as Record<string, unknown>
        submitted.resolve(body)
        return json({
          data: {
            id: body.id,
            sessionID: session.id,
            type: "user",
            time: { created: 100 },
            payload: { text: body.text },
          },
        })
      }
    },
  })
  await setup.ready
  await setup.waitForFrame(
    (frame) =>
      frame.includes("commands") && frame.includes("Demo Model") && setup.renderer.currentFocusedEditor !== null,
  )
  return Object.assign(setup, { searches, submitted: submitted.promise, command: command.promise })
}

test("@ offers models instead of files and sends each picked model to the subagent", async () => {
  await using setup = await mount("models")
  const editor = setup.renderer.currentFocusedEditor!

  await setup.mockInput.typeText("Split work between @astra")
  await setup.waitForFrame((frame) => frame.includes("@astra6-high") && frame.includes("demo/astra-6#high"))
  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "Split work between @astra6 ")

  await setup.mockInput.typeText("and @fable5.1-x")
  await setup.waitForFrame((frame) => frame.includes("demo/claude-fable-5-1#xhigh"))
  expect(setup.captureCharFrame()).not.toContain("src/fable.tsx")
  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "Split work between @astra6 and @fable5.1-xhigh ")

  setup.mockInput.pressEnter()
  expect((await setup.submitted).text).toBe(
    "Split work between [subagent model: demo/astra-6] and [subagent model: demo/claude-fable-5-1#xhigh] ",
  )
  expect(setup.searches).toEqual([])
})

test("a bare @ lists the current model and agents, and typing finds the other models", async () => {
  await using setup = await mount("models")

  await setup.mockInput.typeText("@")
  await setup.waitForFrame((frame) => frame.includes("@demo-model") && frame.includes("@oracle"))
  expect(setup.captureCharFrame()).not.toContain("@fable5.1")

  await setup.mockInput.typeText("fab")
  await setup.waitForFrame((frame) => frame.includes("@fable5.1-xhigh"))
})

test("a tag typed in full works in a command's arguments", async () => {
  await using setup = await mount("models")

  await setup.mockInput.typeText("/review with @fable5.1-xhigh now")
  setup.mockInput.pressEnter()
  expect((await setup.command).text).toBe("with [subagent model: demo/claude-fable-5-1#xhigh] now")
})

test("an agent tag after a model tag keeps its place in the sent text", async () => {
  await using setup = await mount("models")
  const editor = setup.renderer.currentFocusedEditor!

  await setup.mockInput.typeText("@fable5.1-xhigh then @orac")
  await setup.waitForFrame((frame) => frame.includes("@oracle"))
  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "@fable5.1-xhigh then @oracle ")
  setup.mockInput.pressEnter()

  const body = await setup.submitted
  const mention = (body.agents as Array<{ mention: { start: number; end: number; text: string } }>)[0]!.mention
  expect(body.text).toBe("[subagent model: demo/claude-fable-5-1#xhigh] then @oracle ")
  expect(String(body.text).slice(mention.start, mention.end)).toBe("@oracle")
})

test("picking a tag in the middle of a sentence closes the list", async () => {
  await using setup = await mount("models")
  const editor = setup.renderer.currentFocusedEditor!

  await setup.mockInput.typeText("ask  please")
  Array.from({ length: 7 }).forEach(() => setup.mockInput.pressArrow("left"))
  await setup.mockInput.typeText("@fable5.1-x")
  await setup.waitForFrame((frame) => frame.includes("demo/claude-fable-5-1#xhigh"))
  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "ask @fable5.1-xhigh please")
  await setup.waitForFrame((frame) => !frame.includes("demo/claude-fable-5-1#xhigh"))
  setup.mockInput.pressEnter()
  expect((await setup.submitted).text).toBe("ask [subagent model: demo/claude-fable-5-1#xhigh] please")
})

test("a message ending in @text that names no model still sends", async () => {
  await using setup = await mount("models")

  await setup.mockInput.typeText("bump @types/node")
  await setup.renderOnce()
  setup.mockInput.pressEnter()
  expect((await setup.submitted).text).toBe("bump @types/node")
})

test("@ offers files and leaves model names alone by default", async () => {
  await using setup = await mount()

  await setup.mockInput.typeText("@fable")
  await setup.waitForFrame((frame) => frame.includes("src/fable.tsx"))
  expect(setup.captureCharFrame()).not.toContain("@fable5.1")

  await setup.mockInput.typeText("5.1-xhigh go")
  setup.mockInput.pressEnter()
  expect((await setup.submitted).text).toBe("@fable5.1-xhigh go")
})
