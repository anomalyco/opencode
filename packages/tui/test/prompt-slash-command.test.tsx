import { expect, test } from "bun:test"
import { takeDraft } from "../src/component/prompt/draft-stash"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

const location = { directory, project: { id: "project", directory, canonical: directory } }

async function launch(prefix: string) {
  // The draft stash is process-wide, so reruns use a fresh session for an empty composer.
  const sessionID = `${prefix}_${crypto.randomUUID()}`
  const prompts: string[] = []
  const posts: string[] = []
  const setup = await createAppFixture({
    args: { sessionID },
    config: { animations: false, tabs: { mode: "on" }, keybinds: { "prompt.submit": "ctrl+y" } },
    fetch: async (url, request) => {
      if (url.pathname === `/api/session/${sessionID}`)
        return json({
          data: {
            id: sessionID,
            projectID: "project",
            title: "Slash fixture",
            agent: "build",
            model: { providerID: "demo", id: "model" },
            location: { directory },
            cost: 0,
            tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
            time: { created: 0, updated: 0 },
          },
        })
      if (url.pathname === `/api/session/${sessionID}/message`) return json({ data: [], cursor: {} })
      if (url.pathname === `/api/session/${sessionID}/inbox` || url.pathname === `/api/session/${sessionID}/permission`)
        return json({ data: [] })
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider") return json({ location, data: [{ id: "demo", name: "Demo" }] })
      if (url.pathname === "/api/model")
        return json({
          location,
          data: [
            {
              id: "model",
              modelID: "model",
              providerID: "demo",
              name: "Demo Model",
              status: "active",
              enabled: true,
              capabilities: { input: ["text"], output: ["text"], tools: true },
              cost: [],
              limit: { context: 10000, output: 1000 },
              time: { released: 0 },
              variants: [],
            },
          ],
        })
      if (url.pathname === `/api/session/${sessionID}/prompt` && request.method === "POST") {
        prompts.push(((await request.json()) as { text: string }).text)
        return json({ data: {} })
      }
      if (request.method === "POST" && url.pathname.startsWith(`/api/session/${sessionID}/`)) {
        posts.push(url.pathname)
        return new Response(null, { status: 204 })
      }
      return undefined
    },
  })
  await setup.ready
  await setup.waitForFrame((frame) => frame.includes("Demo Model"))
  return { setup, prompts, posts }
}

test("an exact built-in slash command without arguments runs when the autocomplete is closed", async () => {
  takeDraft(undefined)
  const run = await launch("ses_slash_new")
  await using setup = run.setup
  await setup.mockInput.typeText("/new")
  // The autocomplete row reads `/new  New session`; Escape closes it and leaves `/new` in the prompt.
  await setup.waitForFrame((frame) => /\/new\s+New session/.test(frame))
  setup.mockInput.pressEscape()
  await setup.waitForFrame((frame) => frame.includes("/new") && !/\/new\s+New session/.test(frame))
  setup.mockInput.pressEnter()
  // The new-session view keeps the active session tab.
  const frame = await setup.waitForFrame((frame) => frame.includes("New session") && frame.includes("Slash fixture"))
  expect(frame).toContain("Slash fixture")
  expect(run.prompts).toEqual([])
})

test("a built-in slash command with text after it stays a prompt", async () => {
  const run = await launch("ses_slash_text")
  await using setup = run.setup
  await setup.mockInput.typeText("/new extra text")
  setup.mockInput.pressEnter()
  await setup.waitForFrame((frame) => frame.includes("/new extra text"))
  await setup.waitFor(() => run.prompts.length > 0)
  expect(run.prompts).toEqual(["/new extra text"])
})

test("an exact built-in slash alias with trailing whitespace opens its dialog", async () => {
  const run = await launch("ses_slash_alias")
  await using setup = run.setup
  await setup.mockInput.typeText("/resume ")
  setup.mockInput.pressEnter()
  await setup.waitForFrame((frame) => frame.includes("Sessions"))
  expect(run.posts).toEqual([])
})

test("prompt.submit keeps the dialog a built-in slash command opens", async () => {
  const run = await launch("ses_slash_models")
  await using setup = run.setup
  await setup.mockInput.typeText("/models")
  await setup.waitForFrame((frame) => /\/models\s+Switch model/.test(frame))
  setup.mockInput.pressEscape()
  await setup.waitForFrame((frame) => frame.includes("/models") && !/\/models\s+Switch model/.test(frame))
  setup.mockInput.pressKey("y", { ctrl: true })
  const frame = await setup.waitForFrame((frame) => frame.includes("Select model"))
  expect(frame).toContain("Select model")
  await setup.renderOnce()
  expect(setup.captureCharFrame()).toContain("Select model")
  expect(run.posts).toEqual([])
})
