import { expect, test } from "bun:test"
import { createAppFixture } from "./fixture/app"
import { json } from "./fixture/tui-client"
import type { TuiInput } from "../src/app"
import { takeDraft } from "../src/component/prompt/draft-stash"

type SessionInput = { id?: string; location?: { directory: string } }

const location = {
  directory: "/tmp/opencode/packages/tui",
  project: { id: "project", directory: "/tmp/opencode", canonical: "/tmp/opencode" },
}

function sessionInfo(record: SessionInput) {
  return {
    ...record,
    location: record.location ?? { directory: location.directory },
    projectID: "project",
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 0, updated: 0 },
  }
}

async function launch(args: TuiInput["args"], environment?: TuiInput["environment"], calls: string[] = []) {
  // Other app tests can leave a home draft in the process-wide stash, which a later home view would restore.
  takeDraft(undefined)
  const sessions: SessionInput[] = [{ id: "ses_resume" }]
  const prompts: { sessionID: string; text: string }[] = []
  const setup = await createAppFixture({
    args,
    environment,
    config: { animations: false, keybinds: { "session.new": "f6" } },
    fetch: async (url, request) => {
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider") return json({ location, data: [{ id: "demo", name: "Demo" }] })
      if (url.pathname === "/api/model")
        return json({ location, data: [{ id: "model", providerID: "demo", name: "Demo Model", variants: [] }] })
      if (url.pathname === "/api/command")
        return json({ location, data: [{ name: "review", description: "Review the input" }] })
      if (url.pathname === "/api/session" && request.method === "GET")
        return json({ data: sessions.map(sessionInfo), cursor: {} })
      if (url.pathname === "/api/session" && request.method === "POST") {
        const record: SessionInput = await request.json()
        sessions.push(record)
        return json({ data: sessionInfo(record) })
      }
      if (/^\/api\/session\/[^/]+\/environment$/.test(url.pathname)) {
        const body: { variables: Record<string, string> } = await request.json()
        calls.push(body.variables.PROBE)
        if (body.variables.PROBE === "denied") return json({ message: "Environment rejected" }, { status: 400 })
        return new Response(null, { status: 204 })
      }
      if (url.pathname === "/api/session/ses_resume/command") {
        const body: { name: string } = await request.json()
        calls.push(body.name)
        return new Response(null, { status: 204 })
      }
      if (url.pathname === "/api/session/ses_resume/shell") {
        const body: { command: string } = await request.json()
        calls.push(body.command)
        return json({ data: {} })
      }
      if (/^\/api\/session\/[^/]+\/prompt$/.test(url.pathname)) {
        const body: { text: string } = await request.json()
        calls.push(body.text)
        prompts.push({ sessionID: url.pathname.split("/")[3] ?? "", text: body.text })
        return json({ data: {} })
      }
      if (/^\/api\/session\/[^/]+\/(message|inbox|permission)$/.test(url.pathname))
        return json({ data: [], cursor: {} })
      if (/^\/api\/session\/[^/]+\/(agent|model)$/.test(url.pathname)) return new Response(null, { status: 204 })
      if (/^\/api\/session\/[^/]+$/.test(url.pathname)) {
        const record = sessions.find((item) => item.id === url.pathname.split("/")[3])
        if (!record) return json({ message: "not found" }, { status: 404 })
        return json({ data: sessionInfo(record) })
      }
      return undefined
    },
  })
  return { setup, prompts, calls }
}

test("terminals sharing a session only set the environment when they submit", async () => {
  const calls: string[] = []
  const args = { sessionID: "ses_resume" }
  await using a = (await launch(args, { PROBE: "A" }, calls)).setup
  await a.waitForFrame((frame) => frame.includes("Demo Model"))
  await using b = (await launch(args, { PROBE: "B" }, calls)).setup
  await b.waitForFrame((frame) => frame.includes("Demo Model"))
  a.events.emit({
    id: "evt_renamed",
    created: 1,
    type: "session.renamed",
    durable: { aggregateID: "ses_resume", seq: 1, version: 1 },
    data: { sessionID: "ses_resume", title: "Renamed session" },
  })
  await a.waitForFrame((frame) => frame.includes("Renamed session"))
  expect(calls).toEqual([])

  for (const [setup, text] of [
    [b, "FIRST"],
    [a, "SECOND"],
    [b, "THIRD"],
  ] as const) {
    await setup.mockInput.typeText(text)
    await setup.waitForFrame((frame) => frame.includes(text))
    setup.mockInput.pressEnter()
    await setup.waitForFrame(() => calls.includes(text))
  }
  expect(calls).toEqual(["B", "FIRST", "A", "SECOND", "B", "THIRD"])
})

test("commands and blank submits also sync the sending terminal's environment", async () => {
  const run = await launch({ sessionID: "ses_resume" }, { PROBE: "sender" })
  await using setup = run.setup
  await setup.waitForFrame((frame) => frame.includes("Demo Model"))
  setup.mockInput.pressEnter()
  await setup.waitForFrame(() => run.calls.length > 0)
  expect(run.calls).toEqual(["sender"])
  await setup.mockInput.typeText("/review selected input")
  setup.mockInput.pressEscape()
  setup.mockInput.pressEnter()
  await setup.waitForFrame(() => run.calls.includes("review"))
  await setup.mockInput.typeText("!")
  await setup.mockInput.typeText("echo probe")
  setup.mockInput.pressEnter()
  await setup.waitForFrame(() => run.calls.includes("echo probe"))
  expect(run.calls).toEqual(["sender", "sender", "review", "sender", "echo probe"])
})

test("a rejected environment update blocks prompt admission", async () => {
  const run = await launch({ sessionID: "ses_resume" }, { PROBE: "denied" })
  await using setup = run.setup
  await setup.waitForFrame((frame) => frame.includes("Demo Model"))
  expect(run.calls).toEqual([])
  await setup.mockInput.typeText("BLOCKED")
  setup.mockInput.pressEnter()
  await setup.waitForFrame((frame) => frame.includes("Environment rejected"))
  expect(run.calls).toEqual(["denied"])
  expect(run.prompts).toHaveLength(0)
})

test("a startup prompt sent to --session is not resubmitted by a later home view", async () => {
  const run = await launch({ sessionID: "ses_resume", prompt: "STARTUP_ONCE" })
  await using setup = run.setup

  await setup.ready
  await setup.waitForFrame(() => run.prompts.length === 1, { maxPasses: 120 })
  expect(run.prompts[0]).toEqual({ sessionID: "ses_resume", text: "STARTUP_ONCE" })
  expect(run.calls).toEqual(["STARTUP_ONCE"])

  setup.mockInput.pressKey("F6")
  await setup.waitForFrame((frame) => frame.includes("Demo Model") && !frame.includes("STARTUP_ONCE"))
  await setup.mockInput.typeText("NEXT_PROMPT")
  await setup.waitForFrame((frame) => frame.includes("NEXT_PROMPT"))
  setup.mockInput.pressEnter()
  await setup.waitForFrame(() => run.prompts.length === 2)
  expect(run.prompts[1]?.text).toBe("NEXT_PROMPT")
  expect(run.prompts[1]?.sessionID).not.toBe("ses_resume")
})

test("a home startup prompt is submitted once and not refilled by a later home view", async () => {
  const run = await launch({ prompt: "HOME_ONCE" }, { PROBE: "home" })
  await using setup = run.setup

  await setup.ready
  await setup.waitForFrame(() => run.prompts.length === 1, { maxPasses: 120 })
  expect(run.prompts[0]?.text).toBe("HOME_ONCE")
  expect(run.calls).toEqual(["home", "HOME_ONCE"])

  setup.mockInput.pressKey("F6")
  await setup.waitForFrame((frame) => frame.includes("Demo Model") && !frame.includes("HOME_ONCE"))
  await setup.mockInput.typeText("NEXT_PROMPT")
  await setup.waitForFrame((frame) => frame.includes("NEXT_PROMPT"))
  setup.mockInput.pressEnter()
  await setup.waitForFrame(() => run.prompts.length === 2)
  expect(run.prompts.map((item) => item.text)).toEqual(["HOME_ONCE", "NEXT_PROMPT"])
})

test("explicit newSessionID takes precedence over --continue for a startup prompt", async () => {
  const run = await launch({ continue: true, newSessionID: "ses_requested", prompt: "EXPLICIT_NEW" })
  await using setup = run.setup

  await setup.ready
  await setup.waitForFrame(() => run.prompts.length === 1, { maxPasses: 120 })
  expect(run.prompts).toEqual([{ sessionID: "ses_requested", text: "EXPLICIT_NEW" }])
})
