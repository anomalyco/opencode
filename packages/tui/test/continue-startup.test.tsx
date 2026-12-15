import { afterEach, expect, test } from "bun:test"
import { createAppFixture } from "./fixture/app"
import { json } from "./fixture/tui-client"
import type { TuiInput } from "../src/app"
import { takeDraft } from "../src/component/prompt/draft-stash"

type SessionRecord = {
  id: string
  title?: string
  location?: { directory: string }
}

const location = {
  directory: "/tmp/opencode/packages/tui",
  project: { id: "project", directory: "/tmp/opencode", canonical: "/tmp/opencode" },
}

const STATIC_SESSION_SEGMENTS = new Set(["active", "status"])

afterEach(() => {
  // Keep home drafts from leaking across tests or into subsequent files.
  takeDraft(undefined)
})

function sessionInfo(record: SessionRecord) {
  return {
    ...record,
    location: record.location ?? { directory: location.directory },
    projectID: "project",
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 0, updated: 0 },
  }
}

function invalidSessionId(pathname: string) {
  const match = pathname.match(/^\/api(?:\/experimental)?\/session\/([^/]+)/)
  const sessionID = match?.[1]
  if (!sessionID || STATIC_SESSION_SEGMENTS.has(sessionID) || sessionID.startsWith("ses")) return undefined
  return sessionID
}

async function awaitSignal<T>(promise: Promise<T>, message: string, ms = 5_000): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined
  try {
    return await Promise.race([
      promise,
      new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new Error(message)), ms)
      }),
    ])
  } finally {
    if (timer) clearTimeout(timer)
  }
}

async function launch(options: {
  args: TuiInput["args"]
  sessions?: SessionRecord[]
  holdList?: Promise<void>
  holdFork?: Promise<void>
  failList?: boolean
  failFork?: boolean
  forkResult?: SessionRecord
  width?: number
  tabs?: "on" | "off"
}) {
  // Other app tests can leave a home draft in the process-wide stash, which a later home view would restore.
  takeDraft(undefined)
  const sessions = [...(options.sessions ?? [])]
  const invalidRequests: string[] = []
  const sessionRequests: string[] = []
  const created: SessionRecord[] = []
  const forks: string[] = []
  const prompts: { sessionID: string; text: string }[] = []
  let continueLookups = 0
  const listRequested = Promise.withResolvers<void>()
  const forkRequested = Promise.withResolvers<void>()
  const promptSubmitted = Promise.withResolvers<void>()

  const setup = await createAppFixture({
    width: options.width ?? 100,
    height: 30,
    args: options.args,
    config: { animations: false, tabs: { mode: options.tabs ?? "off" } },
    fetch: async (url, request) => {
      const invalid = invalidSessionId(url.pathname)
      if (invalid) {
        invalidRequests.push(`${request.method} ${url.pathname}`)
        return json({ message: `Expected a string starting with "ses", got "${invalid}"` }, { status: 400 })
      }
      if (url.pathname === "/api/fs/list") return json({ location, data: [] })
      if (url.pathname === "/api/location") return json(location)
      if (url.pathname === "/api/agent")
        return json({ location, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider") return json({ location, data: [{ id: "demo", name: "Demo" }] })
      if (url.pathname === "/api/model")
        return json({ location, data: [{ id: "model", providerID: "demo", name: "Demo Model", variants: [] }] })
      if (url.pathname === "/api/session" && request.method === "GET") {
        const isContinueLookup = url.searchParams.get("limit") === "1"
        if (isContinueLookup) {
          continueLookups++
          listRequested.resolve()
          if (options.holdList) await options.holdList
          if (options.failList) return json({ message: "Session list unavailable" }, { status: 500 })
        }
        return json({ data: sessions.map(sessionInfo), cursor: {} })
      }
      if (url.pathname === "/api/session" && request.method === "POST") {
        const record: SessionRecord = await request.json()
        created.push(record)
        sessions.push(record)
        return json({ data: sessionInfo(record) })
      }
      if (/^\/api\/session\/[^/]+\/fork$/.test(url.pathname) && request.method === "POST") {
        const sourceID = url.pathname.split("/")[3] ?? ""
        forks.push(sourceID)
        forkRequested.resolve()
        if (options.holdFork) await options.holdFork
        if (options.failFork) return json({ message: "Session fork failed" }, { status: 500 })
        const forked = options.forkResult ?? { id: "ses_forked", title: "Forked session" }
        sessions.push(forked)
        return json({ data: sessionInfo(forked) })
      }
      if (/^\/api\/session\/[^/]+\/prompt$/.test(url.pathname) && request.method === "POST") {
        const body: { text: string } = await request.json()
        prompts.push({ sessionID: url.pathname.split("/")[3] ?? "", text: body.text })
        promptSubmitted.resolve()
        return json({ data: {} })
      }
      if (/^\/api\/session\/[^/]+\/(message|inbox|permission|form)$/.test(url.pathname))
        return json({ data: [], cursor: {} })
      if (/^\/api\/session\/[^/]+\/(agent|model)$/.test(url.pathname)) return new Response(null, { status: 204 })
      if (/^\/api\/session\/[^/]+$/.test(url.pathname)) {
        const sessionID = url.pathname.split("/")[3] ?? ""
        if (STATIC_SESSION_SEGMENTS.has(sessionID)) return undefined
        sessionRequests.push(sessionID)
        const record = sessions.find((item) => item.id === sessionID)
        if (!record) return json({ message: "not found" }, { status: 404 })
        return json({ data: sessionInfo(record) })
      }
      return undefined
    },
  })

  return {
    setup,
    invalidRequests,
    sessionRequests,
    created,
    forks,
    prompts,
    continueLookups: () => continueLookups,
    listRequested: listRequested.promise,
    forkRequested: forkRequested.promise,
    promptSubmitted: promptSubmitted.promise,
  }
}

test("--continue keeps session and home unmounted until resolved and never sends dummy requests", async () => {
  const releaseList = Promise.withResolvers<void>()
  const run = await launch({
    args: { continue: true },
    sessions: [{ id: "ses_latest", title: "Latest work" }],
    holdList: releaseList.promise,
    width: 130,
    tabs: "on",
  })
  try {
    await using setup = run.setup
    await setup.ready
    await awaitSignal(run.listRequested, "--continue did not request session list")
    await setup.renderOnce()

    const pendingFrame = setup.captureCharFrame()
    expect(pendingFrame).not.toContain("Demo Model")
    expect(pendingFrame).not.toContain("Ask anything")
    expect(run.invalidRequests).toEqual([])
    expect(run.sessionRequests).toEqual([])
    expect(run.created).toEqual([])

    releaseList.resolve()
    const frame = await setup.waitForFrame((text) => text.includes("Latest work") && text.includes("Demo Model"))
    expect(frame).not.toContain("Unexpected server error")
    expect(frame).not.toContain("Expected a string")
    expect(frame).not.toContain("Session not found")
    expect(frame).not.toContain("dummy")
    expect(run.invalidRequests).toEqual([])
    expect(run.sessionRequests).toContain("ses_latest")
    expect(run.created).toEqual([])
  } finally {
    releaseList.resolve()
  }
})

test("--continue with prompt submits once to the continued session without creating a new session", async () => {
  const releaseList = Promise.withResolvers<void>()
  const run = await launch({
    args: { continue: true, prompt: "CONTINUE_PROMPT" },
    sessions: [{ id: "ses_latest", title: "Latest work" }],
    holdList: releaseList.promise,
  })
  try {
    await using setup = run.setup
    await setup.ready
    await awaitSignal(run.listRequested, "--continue did not request session list")
    await setup.renderOnce()

    // While list is held open, neither Home nor Session should mount or create a session.
    const pendingFrame = setup.captureCharFrame()
    expect(pendingFrame).not.toContain("Demo Model")
    expect(pendingFrame).not.toContain("CONTINUE_PROMPT")
    expect(run.created).toEqual([])
    expect(run.prompts).toEqual([])
    expect(run.invalidRequests).toEqual([])

    releaseList.resolve()
    await awaitSignal(run.promptSubmitted, "continued startup prompt was not submitted")
    await setup.renderOnce()

    expect(run.prompts).toEqual([{ sessionID: "ses_latest", text: "CONTINUE_PROMPT" }])
    expect(run.created).toEqual([])
    expect(run.invalidRequests).toEqual([])
    expect(setup.captureCharFrame()).not.toContain("Unexpected server error")
  } finally {
    releaseList.resolve()
  }
})

test("--continue with fork and prompt submits once to the forked session without creating a new session", async () => {
  const releaseList = Promise.withResolvers<void>()
  const releaseFork = Promise.withResolvers<void>()
  const run = await launch({
    args: { continue: true, fork: true, prompt: "FORK_PROMPT" },
    sessions: [{ id: "ses_latest", title: "Latest work" }],
    holdList: releaseList.promise,
    holdFork: releaseFork.promise,
    forkResult: { id: "ses_forked", title: "Forked work" },
  })
  try {
    await using setup = run.setup
    await setup.ready
    await awaitSignal(run.listRequested, "--continue did not request session list")
    releaseList.resolve()
    await awaitSignal(run.forkRequested, "--continue --fork did not request session fork")
    await setup.renderOnce()

    // While fork is still pending, neither the source session nor Home should mount or create a session.
    const pendingFrame = setup.captureCharFrame()
    expect(pendingFrame).not.toContain("Demo Model")
    expect(run.sessionRequests).toEqual([])
    expect(run.created).toEqual([])
    expect(run.prompts).toEqual([])
    expect(run.invalidRequests).toEqual([])

    releaseFork.resolve()
    await awaitSignal(run.promptSubmitted, "forked startup prompt was not submitted")
    await setup.renderOnce()

    expect(run.forks).toEqual(["ses_latest"])
    expect(run.prompts).toEqual([{ sessionID: "ses_forked", text: "FORK_PROMPT" }])
    expect(run.created).toEqual([])
    expect(run.invalidRequests).toEqual([])
    expect(setup.captureCharFrame()).not.toContain("Unexpected server error")
  } finally {
    releaseList.resolve()
    releaseFork.resolve()
  }
})

test("--continue with empty history opens home without dummy requests or startup errors", async () => {
  const run = await launch({
    args: { continue: true },
    sessions: [],
  })
  await using setup = run.setup

  await setup.ready
  await awaitSignal(run.listRequested, "--continue did not request session list")
  const frame = await setup.waitForFrame((text) => text.includes("Demo Model") && text.includes("commands"))

  expect(frame).not.toContain("Unexpected server error")
  expect(frame).not.toContain("Expected a string")
  expect(frame).not.toContain("Session not found")
  expect(run.invalidRequests).toEqual([])
  expect(run.sessionRequests).toEqual([])
  expect(run.created).toEqual([])
})

test.each([false, true])(
  "--continue with empty history preserves startup prompt on home without creating a session (fork: %s)",
  async (fork) => {
    const run = await launch({
      args: { continue: true, fork, prompt: "EMPTY_HISTORY_PROMPT" },
      sessions: [],
    })
    await using setup = run.setup

    await setup.ready
    await awaitSignal(run.listRequested, "--continue did not request session list")
    const frame = await setup.waitForFrame(
      (text) => text.includes("Demo Model") && text.includes("EMPTY_HISTORY_PROMPT"),
    )

    expect(frame).not.toContain("Unexpected server error")
    expect(frame).not.toContain("Expected a string")
    expect(frame).not.toContain("Session not found")
    expect(run.invalidRequests).toEqual([])
    expect(run.forks).toEqual([])
    expect(run.created).toEqual([])
    expect(run.prompts).toEqual([])

    // The preserved draft remains submittable by the user.
    setup.mockInput.pressEnter()
    await awaitSignal(run.promptSubmitted, "preserved home prompt did not submit on Enter")
    expect(run.created).toHaveLength(1)
    expect(run.prompts).toHaveLength(1)
    expect(run.prompts[0]?.text).toBe("EMPTY_HISTORY_PROMPT")
  },
)

test.each(["list", "fork"] as const)(
  "--continue falls back to home with the prompt preserved when %s fails",
  async (failure) => {
    const run = await launch({
      args: { continue: true, fork: failure === "fork", prompt: "RECOVER_PROMPT" },
      sessions: failure === "fork" ? [{ id: "ses_latest", title: "Latest work" }] : [],
      failList: failure === "list",
      failFork: failure === "fork",
    })
    await using setup = run.setup

    await setup.ready
    await awaitSignal(run.listRequested, "--continue did not request session list")
    if (failure === "fork") await awaitSignal(run.forkRequested, "--continue --fork did not request session fork")
    const frame = await setup.waitForFrame(
      (text) => text.includes("Demo Model") && text.includes("RECOVER_PROMPT") && text.includes("500"),
    )

    expect(frame).toContain("RECOVER_PROMPT")
    expect(run.invalidRequests).toEqual([])
    expect(run.created).toEqual([])
    expect(run.prompts).toEqual([])
  },
)

test("explicit newSessionID takes precedence over --continue when history exists", async () => {
  const run = await launch({
    args: { continue: true, newSessionID: "ses_requested", prompt: "NEW_SESSION_PROMPT" },
    sessions: [{ id: "ses_latest", title: "Latest work" }],
  })
  await using setup = run.setup

  await setup.ready
  await awaitSignal(run.promptSubmitted, "explicit newSessionID startup prompt was not submitted")
  await setup.renderOnce()

  expect(run.continueLookups()).toBe(0)
  expect(run.created.map((item) => item.id)).toEqual(["ses_requested"])
  expect(run.prompts).toEqual([{ sessionID: "ses_requested", text: "NEW_SESSION_PROMPT" }])
  expect(run.invalidRequests).toEqual([])
})

test("explicit sessionID takes precedence over --continue when history exists", async () => {
  const run = await launch({
    args: { continue: true, sessionID: "ses_explicit", prompt: "EXPLICIT_PROMPT" },
    sessions: [
      { id: "ses_latest", title: "Latest work" },
      { id: "ses_explicit", title: "Explicit work" },
    ],
  })
  await using setup = run.setup

  await setup.ready
  await awaitSignal(run.promptSubmitted, "explicit session startup prompt was not submitted")
  await setup.renderOnce()

  expect(run.continueLookups()).toBe(0)
  expect(run.created).toEqual([])
  expect(run.prompts).toEqual([{ sessionID: "ses_explicit", text: "EXPLICIT_PROMPT" }])
  expect(run.invalidRequests).toEqual([])
})

test("--session with --fork and prompt falls back to home with the prompt preserved when fork fails", async () => {
  const run = await launch({
    args: { sessionID: "ses_explicit", fork: true, prompt: "SESSION_FORK_RECOVER" },
    sessions: [{ id: "ses_explicit", title: "Explicit work" }],
    failFork: true,
  })
  await using setup = run.setup

  await setup.ready
  await awaitSignal(run.forkRequested, "--session --fork did not request session fork")
  const frame = await setup.waitForFrame(
    (text) => text.includes("Demo Model") && text.includes("SESSION_FORK_RECOVER") && text.includes("500"),
  )

  expect(frame).toContain("SESSION_FORK_RECOVER")
  expect(run.forks).toEqual(["ses_explicit"])
  expect(run.created).toEqual([])
  expect(run.prompts).toEqual([])
  expect(run.invalidRequests).toEqual([])
})
