import { beforeEach, expect, test } from "bun:test"
import { takeDraft } from "../src/component/prompt/draft-stash"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

beforeEach(() => {
  takeDraft(undefined)
  takeDraft(session.id)
})

const session = {
  id: "ses_reference_completion",
  title: "Reference completion",
  projectID: "proj_test",
  agent: "build",
  model: { providerID: "demo", id: "model" },
  location: { directory },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 0, updated: 0 },
}

const references = [
  {
    name: "home",
    path: "/refs/home",
    source: { type: "local", path: "/refs/home" },
  },
  {
    name: "winref",
    path: "C:\\Users\\dev\\docs",
    source: { type: "local", path: "C:\\Users\\dev\\docs" },
  },
  {
    name: "remote",
    path: "/cache/github.com/owner/repo",
    source: { type: "git", repository: "https://github.com/owner/repo" },
  },
  {
    name: "secret",
    path: "/refs/secret",
    hidden: true,
    source: { type: "local", path: "/refs/secret" },
  },
]

const defaultLocation = { directory, project: { id: "proj_test", directory, canonical: directory } }

type FindCall = { directory: string | null; query: string | null }

async function mount(options?: {
  failDirectory?: string
  deferHome?: Promise<void>
  onHomeStart?: () => void
  referencesDelay?: Promise<void>
}) {
  const findCalls: FindCall[] = []
  const submitted = Promise.withResolvers<Record<string, unknown>>()
  let referencesLoaded = false

  const setup = await createAppFixture({
    width: 100,
    height: 30,
    config: { animations: false, tabs: { mode: "off" } },
    args: { sessionID: session.id },
    fetch: async (url, request) => {
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname === `/api/session/${session.id}/message`) return json({ data: [], cursor: {} })
      if (url.pathname === `/api/session/${session.id}/inbox`) return json({ data: [] })
      if (url.pathname === "/api/agent")
        return json({ location: defaultLocation, data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }] })
      if (url.pathname === "/api/provider") return json({ location: defaultLocation, data: [{ id: "demo", name: "Demo" }] })
      if (url.pathname === "/api/model")
        return json({
          location: defaultLocation,
          data: [{ id: "model", providerID: "demo", name: "Demo Model", variants: [] }],
        })
      if (url.pathname === "/api/reference") {
        if (options?.referencesDelay) await options.referencesDelay
        referencesLoaded = true
        return json({ location: defaultLocation, data: references })
      }
      if (url.pathname === `/api/session/${session.id}/prompt` && request.method === "POST") {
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
      if (url.pathname === "/api/fs/find") {
        const dir = url.searchParams.get("location[directory]")
        const query = url.searchParams.get("query")
        findCalls.push({ directory: dir, query })
        if (options?.failDirectory && dir === options.failDirectory) {
          return json({ message: "Location not found" }, { status: 404 })
        }
        if (dir === "/refs/home") {
          options?.onHomeStart?.()
          if (options?.deferHome) await options.deferHome
          const entries = [
            { path: "README.md", type: "file" },
            { path: "guides/", type: "directory" },
            { path: "guides/intro.md", type: "file" },
            { path: "notes/", type: "directory" },
            { path: "../outside.txt", type: "file" },
          ].filter((item) => !query || item.path.toLowerCase().includes(query.toLowerCase()))
          return json({
            location: { directory: "/refs/home", project: { id: "proj_home", directory: "/refs/home", canonical: "/refs/home" } },
            data: entries,
          })
        }
        if (dir === "C:\\Users\\dev\\docs") {
          const entries = [{ path: "src\\app.ts", type: "file" }].filter(
            (item) => !query || item.path.toLowerCase().includes(query.toLowerCase()),
          )
          return json({
            location: {
              directory: "C:\\Users\\dev\\docs",
              project: { id: "proj_win", directory: "C:\\Users\\dev\\docs", canonical: "C:\\Users\\dev\\docs" },
            },
            data: entries,
          })
        }
        if (dir === "/cache/github.com/owner/repo") {
          return json({
            location: {
              directory: "/cache/github.com/owner/repo",
              project: {
                id: "proj_git",
                directory: "/cache/github.com/owner/repo",
                canonical: "/cache/github.com/owner/repo",
              },
            },
            data: [{ path: "src/index.ts", type: "file" }],
          })
        }
        return json({
          location: defaultLocation,
          data: [{ path: "src/homepage.tsx", type: "file" }],
        })
      }
    },
  })

  await setup.ready
  await setup.waitForFrame(
    (frame) =>
      frame.includes("commands") &&
      frame.includes("Demo Model") &&
      setup.renderer.currentFocusedEditor != null &&
      (options?.referencesDelay != null || referencesLoaded),
  )
  return Object.assign(setup, { findCalls, submitted: submitted.promise })
}

test("bare alias stays selectable and Tab expands into nested reference files", async () => {
  await using setup = await mount()
  const editor = setup.renderer.currentFocusedEditor!

  await setup.mockInput.typeText("@home")
  await setup.waitForFrame((frame) => frame.includes("@home") && frame.includes("reference"))
  expect(setup.findCalls.some((call) => call.directory === "/refs/home")).toBe(false)

  // Enter preserves the bare alias as a directory reference.
  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "@home ")

  // Tab on the bare alias expands to @home/ and routes file search into /refs/home.
  await setup.mockInput.typeText("@home")
  await setup.waitForFrame((frame) => frame.includes("@home") && frame.includes("reference"))
  setup.mockInput.pressKey("TAB")
  await setup.waitFor(() => editor.plainText === "@home @home/")
  await setup.waitForFrame((frame) => frame.includes("home/README.md") && frame.includes("home/guides/"))
  // Escaping entries from the server are filtered out.
  expect(setup.captureCharFrame()).not.toContain("outside.txt")
  expect(setup.findCalls.some((call) => call.directory === "/refs/home" && call.query === "")).toBe(true)

  // Selecting a nested file retains the alias in display and editor text.
  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "@home @home/README.md ")

  // Submit and verify the exact URIs sent to the server.
  setup.mockInput.pressEnter()
  const payload = await setup.submitted
  expect(payload.files).toEqual([
    {
      uri: "file:///refs/home",
      name: "home",
      mention: { start: 0, end: 5, text: "@home" },
    },
    {
      uri: "file:///refs/home/README.md",
      name: "home/README.md",
      mention: { start: 6, end: 21, text: "@home/README.md" },
    },
  ])
})

test("nested reference paths preserve line ranges for files and omit them for directories", async () => {
  await using setup = await mount()
  const editor = setup.renderer.currentFocusedEditor!

  await setup.mockInput.typeText("@home/intro#10-20")
  await setup.waitForFrame((frame) => frame.includes("home/guides/intro.md#10-20"))
  expect(setup.findCalls.some((call) => call.directory === "/refs/home" && call.query === "intro")).toBe(true)

  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "@home/guides/intro.md#10-20 ")

  // Directory entry under a range suffix must not carry the line range, and Tab does not double '/'.
  await setup.mockInput.typeText("@home/notes#5")
  await setup.waitForFrame((frame) => frame.includes("home/notes/"))
  expect(setup.captureCharFrame()).not.toContain("home/notes/#5")

  setup.mockInput.pressKey("TAB")
  await setup.waitFor(() => editor.plainText === "@home/guides/intro.md#10-20 @home/notes/")

  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "@home/guides/intro.md#10-20 @home/notes/ ")

  setup.mockInput.pressEnter()
  const payload = await setup.submitted
  expect(payload.files).toEqual([
    {
      uri: "file:///refs/home/guides/intro.md?start=10&end=20",
      name: "home/guides/intro.md#10-20",
      mention: { start: 0, end: 27, text: "@home/guides/intro.md#10-20" },
    },
    {
      uri: "file:///refs/home/notes/",
      name: "home/notes/",
      mention: { start: 28, end: 40, text: "@home/notes/" },
    },
  ])
})

test("remote Windows and git references produce server-flavor URIs and retain aliases", async () => {
  await using setup = await mount()
  const editor = setup.renderer.currentFocusedEditor!

  await setup.mockInput.typeText("@winref/app")
  await setup.waitForFrame((frame) => frame.includes("winref/src/app.ts"))
  expect(setup.findCalls.some((call) => call.directory === "C:\\Users\\dev\\docs" && call.query === "app")).toBe(true)
  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "@winref/src/app.ts ")

  await setup.mockInput.typeText("@remote/")
  await setup.waitForFrame((frame) => frame.includes("remote/src/index.ts"))
  expect(setup.findCalls.some((call) => call.directory === "/cache/github.com/owner/repo" && call.query === "")).toBe(
    true,
  )
  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "@winref/src/app.ts @remote/src/index.ts ")

  setup.mockInput.pressEnter()
  const payload = await setup.submitted
  expect(payload.files).toEqual([
    {
      uri: "file:///C:/Users/dev/docs/src/app.ts",
      name: "winref/src/app.ts",
      mention: { start: 0, end: 18, text: "@winref/src/app.ts" },
    },
    {
      uri: "file:///cache/github.com/owner/repo/src/index.ts",
      name: "remote/src/index.ts",
      mention: { start: 19, end: 39, text: "@remote/src/index.ts" },
    },
  ])
})

test("respects hidden references, alias boundaries, and error isolation", async () => {
  await using setup = await mount({ failDirectory: "/refs/home" })

  // Hidden reference is never routed to its target directory.
  await setup.mockInput.typeText("@secret/")
  await setup.waitFor(() => setup.findCalls.some((call) => call.query === "secret/"))
  expect(setup.findCalls.some((call) => call.directory === "/refs/secret")).toBe(false)

  // Clear and verify workspace prefix collision does not route to /refs/home.
  setup.mockInput.pressEscape()
  Array.from({ length: 8 }).forEach(() => setup.mockInput.pressBackspace())
  await setup.mockInput.typeText("@homepage")
  await setup.waitForFrame((frame) => frame.includes("src/homepage.tsx"))
  expect(setup.findCalls.some((call) => call.directory === "/refs/home")).toBe(false)

  // Switching to a failing reference must not leak previous workspace files.
  Array.from({ length: 4 }).forEach(() => setup.mockInput.pressBackspace())
  await setup.mockInput.typeText("/")
  await setup.waitForFrame((frame) => frame.includes("Could not search files"))
  expect(setup.captureCharFrame()).not.toContain("src/homepage.tsx")
})

test("typing a line range after results settle applies synchronously without refetching and handles #N and #N-", async () => {
  await using setup = await mount()
  const editor = setup.renderer.currentFocusedEditor!

  await setup.mockInput.typeText("@home/intro")
  await setup.waitForFrame((frame) => frame.includes("home/guides/intro.md"))
  const callsBeforeRange = setup.findCalls.length

  // Typing '#' alone before the first digit keeps settled results and makes zero extra /api/fs/find calls.
  await setup.mockInput.typeText("#")
  await setup.renderOnce()
  expect(setup.captureCharFrame()).toContain("home/guides/intro.md")
  expect(setup.findCalls.length).toBe(callsBeforeRange)

  // Adding 10-20 updates the selected option synchronously without another /api/fs/find call.
  await setup.mockInput.typeText("10-20")
  await setup.waitForFrame((frame) => frame.includes("home/guides/intro.md#10-20"))
  expect(setup.findCalls.length).toBe(callsBeforeRange)
  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "@home/guides/intro.md#10-20 ")

  await setup.mockInput.typeText("@home/intro#7")
  await setup.waitForFrame((frame) => frame.includes("home/guides/intro.md#7"))
  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "@home/guides/intro.md#10-20 @home/guides/intro.md#7 ")

  await setup.mockInput.typeText("@home/intro#9-")
  await setup.waitForFrame((frame) => frame.includes("home/guides/intro.md#9-"))
  setup.mockInput.pressEnter()
  await setup.waitFor(
    () => editor.plainText === "@home/guides/intro.md#10-20 @home/guides/intro.md#7 @home/guides/intro.md#9- ",
  )

  setup.mockInput.pressEnter()
  const payload = await setup.submitted
  expect(payload.files).toEqual([
    {
      uri: "file:///refs/home/guides/intro.md?start=10&end=20",
      name: "home/guides/intro.md#10-20",
      mention: { start: 0, end: 27, text: "@home/guides/intro.md#10-20" },
    },
    {
      uri: "file:///refs/home/guides/intro.md?start=7&end=7",
      name: "home/guides/intro.md#7",
      mention: { start: 28, end: 51, text: "@home/guides/intro.md#7" },
    },
    {
      uri: "file:///refs/home/guides/intro.md?start=9",
      name: "home/guides/intro.md#9-",
      mention: { start: 52, end: 76, text: "@home/guides/intro.md#9-" },
    },
  ])
})

test("slow reference search does not show stale workspace files while loading and refreshes when references arrive", async () => {
  const gate = Promise.withResolvers<void>()
  const started = Promise.withResolvers<void>()
  await using setup = await mount({
    deferHome: gate.promise,
    onHomeStart: () => started.resolve(),
  })

  await setup.mockInput.typeText("@hom")
  await setup.waitForFrame((frame) => frame.includes("src/homepage.tsx"))

  await setup.mockInput.typeText("e/")
  await started.promise
  await setup.waitForFrame((frame) => frame.includes("Searching…"))
  expect(setup.captureCharFrame()).not.toContain("src/homepage.tsx")

  gate.resolve()
  await setup.waitForFrame((frame) => frame.includes("home/README.md"))
})

test("routes an already-typed @alias/ query once references finish loading", async () => {
  const delay = Promise.withResolvers<void>()
  await using setup = await mount({ referencesDelay: delay.promise })

  await setup.mockInput.typeText("@home/")
  await setup.waitFor(() => setup.findCalls.some((call) => call.query === "home/"))

  delay.resolve()
  await setup.waitForFrame((frame) => frame.includes("home/README.md"))
  expect(setup.findCalls.some((call) => call.directory === "/refs/home" && call.query === "")).toBe(true)
})
