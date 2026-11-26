import { afterEach, expect, test } from "bun:test"
import { createAppFixture } from "./fixture/app"
import { directory, json, worktree, type FetchHandler } from "./fixture/tui-client"
import type { TuiInput } from "../src/app"
import { takeDraft } from "../src/component/prompt/draft-stash"

const location = { directory, project: { id: "proj_test", directory: worktree, canonical: worktree } }

afterEach(() => {
  takeDraft(undefined)
})

function session(id: string, title = "Latest work") {
  return {
    id,
    title,
    projectID: "proj_test",
    location: { directory },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 0, updated: 0 },
  }
}

async function openContinue(args: TuiInput["args"], fetch?: FetchHandler) {
  takeDraft(undefined)
  const invalid: string[] = []
  const reports: string[][] = []
  let created = 0
  const setup = await createAppFixture({
    width: 100,
    height: 30,
    args,
    onProgramResume(resume) {
      reports.push([...resume.argv])
      return true
    },
    config: { animations: false, tabs: { mode: "off" } },
    fetch: async (url, request) => {
      const id = url.pathname.match(/^\/api(?:\/experimental)?\/session\/([^/]+)/)?.[1]
      if (id && id !== "active" && !id.startsWith("ses")) {
        invalid.push(`${request.method} ${url.pathname}`)
        return json({ message: `Expected a string starting with "ses", got "${id}"` }, { status: 400 })
      }
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider") return json({ location, data: [{ id: "demo", name: "Demo" }] })
      if (url.pathname === "/api/model")
        return json({ location, data: [{ id: "model", providerID: "demo", name: "Demo Model", variants: [] }] })
      if (url.pathname === "/api/session" && request.method === "POST") {
        created++
        return json({ data: session("ses_unexpected") })
      }
      return fetch?.(url, request)
    },
  })
  return { setup, invalid, reports, created: () => created }
}

test.each([false, true])(
  "--continue waits for resolution before mounting and submits once without dummy requests (fork: %s)",
  async (fork) => {
    const latest = session("ses_latest", "Latest work")
    const forked = session("ses_forked", "Forked work")
    const target = fork ? forked : latest
    const listRequested = Promise.withResolvers<void>()
    const releaseList = Promise.withResolvers<void>()
    const forkRequested = Promise.withResolvers<void>()
    const releaseFork = Promise.withResolvers<void>()
    const submitted = Promise.withResolvers<{ sessionID: string; text: string }>()
    let prompts = 0

    const run = await openContinue({ continue: true, fork, prompt: "CONTINUE_PROMPT" }, async (url, request) => {
      if (url.pathname === "/api/session" && request.method === "GET" && url.searchParams.get("limit") === "1") {
        listRequested.resolve()
        await releaseList.promise
        return json({ data: [latest], cursor: {} })
      }
      if (url.pathname === "/api/session/ses_latest/fork" && request.method === "POST") {
        forkRequested.resolve()
        await releaseFork.promise
        return json({ data: forked })
      }
      if (url.pathname === `/api/session/${target.id}`) return json({ data: target })
      if (/^\/api\/session\/ses_[^/]+\/(message|inbox)$/.test(url.pathname)) return json({ data: [], cursor: {} })
      if (/^\/api\/session\/ses_[^/]+\/agent$/.test(url.pathname)) return new Response(null, { status: 204 })
      if (/^\/api\/session\/[^/]+\/prompt$/.test(url.pathname) && request.method === "POST") {
        prompts++
        const body: { text: string } = await request.json()
        submitted.resolve({ sessionID: url.pathname.split("/")[3] ?? "", text: body.text })
        return json({ data: {} })
      }
      return undefined
    })

    await using setup = run.setup
    try {
      await setup.ready
      await listRequested.promise
      await setup.renderOnce()
      expect(setup.captureCharFrame()).not.toContain("Demo Model")
      expect(run.reports).toEqual([])
      expect(run.invalid).toEqual([])
      expect(run.created()).toBe(0)

      releaseList.resolve()
      if (fork) {
        await forkRequested.promise
        await setup.renderOnce()
        expect(setup.captureCharFrame()).not.toContain("Demo Model")
        expect(run.reports).toEqual([])
        expect(run.created()).toBe(0)
        releaseFork.resolve()
      }

      expect(await submitted.promise).toEqual({ sessionID: target.id, text: "CONTINUE_PROMPT" })
      expect(run.reports).toEqual([["opencode", "--session", target.id]])
      await setup.renderOnce()
      expect(prompts).toBe(1)
      expect(run.created()).toBe(0)
      expect(run.invalid).toEqual([])
      expect(setup.captureCharFrame()).not.toContain("Unexpected server error")
    } finally {
      releaseList.resolve()
      releaseFork.resolve()
    }
  },
)

test("--continue with empty history keeps the startup prompt on home without creating a session", async () => {
  const run = await openContinue({ continue: true, prompt: "EMPTY_PROMPT" })
  await using setup = run.setup

  await setup.ready
  const frame = await setup.waitForFrame((text) => text.includes("Demo Model") && text.includes("EMPTY_PROMPT"))
  expect(frame).not.toContain("Unexpected server error")
  expect(frame).not.toContain("Session not found")
  expect(run.reports).toEqual([["opencode"]])
  expect(run.invalid).toEqual([])
  expect(run.created()).toBe(0)
})

test.each(["list", "fork"] as const)(
  "--continue falls back to home with the prompt preserved when %s fails",
  async (failure) => {
    const run = await openContinue(
      { continue: true, fork: failure === "fork", prompt: "RECOVER_PROMPT" },
      (url, req) => {
        if (url.pathname === "/api/session" && req.method === "GET" && url.searchParams.get("limit") === "1") {
          return failure === "list"
            ? json({ message: "list failed" }, { status: 500 })
            : json({ data: [session("ses_latest")], cursor: {} })
        }
        if (url.pathname === "/api/session/ses_latest/fork" && req.method === "POST")
          return json({ message: "fork failed" }, { status: 500 })
        return undefined
      },
    )
    await using setup = run.setup

    await setup.ready
    const frame = await setup.waitForFrame(
      (text) => text.includes("Demo Model") && text.includes("RECOVER_PROMPT") && text.includes("500"),
    )
    expect(frame).toContain("RECOVER_PROMPT")
    expect(run.reports).toEqual([["opencode"]])
    expect(run.invalid).toEqual([])
    expect(run.created()).toBe(0)
  },
)
