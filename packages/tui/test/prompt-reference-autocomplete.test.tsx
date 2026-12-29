import { beforeEach, expect, test } from "bun:test"
import { takeDraft } from "../src/component/prompt/draft-stash"
import { createAppFixture } from "./fixture/app"
import { directory, json } from "./fixture/tui-client"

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

beforeEach(() => {
  takeDraft(undefined)
  takeDraft(session.id)
})

const references = [
  { name: "home", path: "/refs/home", source: { type: "local", path: "/refs/home" } },
  { name: "winref", path: "C:\\Users\\dev\\docs", source: { type: "local", path: "C:\\Users\\dev\\docs" } },
  {
    name: "remote",
    path: "/cache/github.com/owner/repo",
    source: { type: "git", repository: "https://github.com/owner/repo" },
  },
  { name: "secret", path: "/refs/secret", hidden: true, source: { type: "local", path: "/refs/secret" } },
]

const defaultLocation = { directory, project: { id: "proj_test", directory, canonical: directory } }

type ApiCall = { path: string; directory: string | null; query: string | null; listPath: string | null }

async function mount(options?: {
  failHome?: boolean
  deferHome?: Promise<void>
  onHomeStart?: () => void
  deferGuides?: Promise<void>
  onGuidesStart?: () => void
  referencesDelay?: Promise<void>
}) {
  const calls: ApiCall[] = []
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
        return json({
          location: defaultLocation,
          data: [{ id: "build", mode: "primary", hidden: false, permissions: [] }],
        })
      if (url.pathname === "/api/provider")
        return json({ location: defaultLocation, data: [{ id: "demo", name: "Demo" }] })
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
      if (url.pathname === "/api/fs/list") {
        const dir = url.searchParams.get("location[directory]")
        const listPath = url.searchParams.get("path")
        calls.push({ path: url.pathname, directory: dir, query: null, listPath })
        if (listPath === "/refs/home") {
          if (options?.failHome)
            return json({ _tag: "FileNotFoundError", path: listPath, message: "Not found" }, { status: 404 })
          options?.onHomeStart?.()
          if (options?.deferHome) await options.deferHome
          return json({
            location: defaultLocation,
            data: [
              { path: "../../../../refs/home/guides/", type: "directory" },
              { path: "../../../../refs/home/notes/", type: "directory" },
              { path: "../../../../refs/home/README.md", type: "file" },
              { path: "../../../../refs/outside.txt", type: "file" },
            ],
          })
        }
        if (listPath === "/refs/home/guides") {
          options?.onGuidesStart?.()
          if (options?.deferGuides) await options.deferGuides
          return json({
            location: defaultLocation,
            data: [{ path: "../../../../refs/home/guides/intro.md", type: "file" }],
          })
        }
        if (listPath === "C:\\Users\\dev\\docs") {
          return json({
            location: {
              directory: "C:\\proj",
              project: { id: "proj_win", directory: "C:\\proj", canonical: "C:\\proj" },
            },
            data: [{ path: "..\\Users\\dev\\docs\\src\\", type: "directory" }],
          })
        }
        if (listPath === "C:\\Users\\dev\\docs\\src") {
          return json({
            location: {
              directory: "C:\\proj",
              project: { id: "proj_win", directory: "C:\\proj", canonical: "C:\\proj" },
            },
            data: [{ path: "..\\Users\\dev\\docs\\src\\app.ts", type: "file" }],
          })
        }
        if (listPath === "/cache/github.com/owner/repo") {
          return json({
            location: defaultLocation,
            data: [{ path: "../../../../cache/github.com/owner/repo/index.ts", type: "file" }],
          })
        }
        return json(
          { _tag: "FileNotFoundError", path: listPath ?? "", message: "Directory not found" },
          { status: 404 },
        )
      }
      if (url.pathname === "/api/fs/find") {
        calls.push({
          path: url.pathname,
          directory: url.searchParams.get("location[directory]"),
          query: url.searchParams.get("query"),
          listPath: null,
        })
        return json({ location: defaultLocation, data: [{ path: "src/homepage.tsx", type: "file" }] })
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
  return Object.assign(setup, { calls, submitted: submitted.promise })
}

test("bare alias stays selectable and directory-by-directory Tab/listing stays in the active location", async () => {
  await using setup = await mount()
  const editor = setup.renderer.currentFocusedEditor!

  await setup.mockInput.typeText("@home")
  await setup.waitForFrame((frame) => frame.includes("@home") && frame.includes("reference"))
  expect(setup.calls.some((call) => call.listPath === "/refs/home")).toBe(false)

  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "@home ")

  // Tab expands @home -> @home/ and lists via /api/fs/list in the active location (never activating /refs/home).
  await setup.mockInput.typeText("@home")
  await setup.waitForFrame((frame) => frame.includes("@home") && frame.includes("reference"))
  setup.mockInput.pressKey("TAB")
  await setup.waitFor(() => editor.plainText === "@home @home/")
  await setup.waitForFrame((frame) => frame.includes("home/guides/") && frame.includes("home/README.md"))
  expect(setup.captureCharFrame()).not.toContain("outside.txt")
  expect(
    setup.calls.some(
      (call) => call.path === "/api/fs/list" && call.directory === directory && call.listPath === "/refs/home",
    ),
  ).toBe(true)
  expect(setup.calls.some((call) => call.directory === "/refs/home")).toBe(false)

  // Tab on home/guides/ descends into guides/ without doubling '/'.
  setup.mockInput.pressKey("TAB")
  await setup.waitFor(() => editor.plainText === "@home @home/guides/")
  await setup.waitForFrame((frame) => frame.includes("home/guides/intro.md"))

  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "@home @home/guides/intro.md ")

  setup.mockInput.pressEnter()
  const payload = await setup.submitted
  expect(payload.files).toEqual([
    { uri: "file:///refs/home", name: "home", mention: { start: 0, end: 5, text: "@home" } },
    {
      uri: "file:///refs/home/guides/intro.md",
      name: "home/guides/intro.md",
      mention: { start: 6, end: 27, text: "@home/guides/intro.md" },
    },
  ])
})

test("line ranges apply synchronously without refetching and are omitted on directories", async () => {
  await using setup = await mount()
  const editor = setup.renderer.currentFocusedEditor!

  await setup.mockInput.typeText("@home/guides/in")
  await setup.waitForFrame((frame) => frame.includes("home/guides/intro.md"))
  const beforeRange = setup.calls.length

  // Intermediate '#' keeps results without refetching; digits update range synchronously.
  await setup.mockInput.typeText("#")
  await setup.renderOnce()
  expect(setup.captureCharFrame()).toContain("home/guides/intro.md")
  expect(setup.calls.length).toBe(beforeRange)

  await setup.mockInput.typeText("10-20")
  await setup.waitForFrame((frame) => frame.includes("home/guides/intro.md#10-20"))
  expect(setup.calls.length).toBe(beforeRange)
  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "@home/guides/intro.md#10-20 ")

  // Directory entry under a range suffix omits #5; #9- submits exact open-ended range param.
  await setup.mockInput.typeText("@home/notes#5")
  await setup.waitForFrame((frame) => frame.includes("home/notes/"))
  expect(setup.captureCharFrame()).not.toContain("home/notes/#5")
  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "@home/guides/intro.md#10-20 @home/notes/ ")

  await setup.mockInput.typeText("@home/README#9-")
  await setup.waitForFrame((frame) => frame.includes("home/README.md#9-"))
  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "@home/guides/intro.md#10-20 @home/notes/ @home/README.md#9- ")

  setup.mockInput.pressEnter()
  const payload = await setup.submitted
  expect(payload.files).toEqual([
    {
      uri: "file:///refs/home/guides/intro.md?start=10&end=20",
      name: "home/guides/intro.md#10-20",
      mention: { start: 0, end: 27, text: "@home/guides/intro.md#10-20" },
    },
    { uri: "file:///refs/home/notes/", name: "home/notes/", mention: { start: 28, end: 40, text: "@home/notes/" } },
    {
      uri: "file:///refs/home/README.md?start=9",
      name: "home/README.md#9-",
      mention: { start: 41, end: 59, text: "@home/README.md#9-" },
    },
  ])
})

test("remote Windows and git references retain aliases and emit server-flavor URIs in the active location", async () => {
  await using setup = await mount()
  const editor = setup.renderer.currentFocusedEditor!

  await setup.mockInput.typeText("@winref/src/app")
  await setup.waitForFrame((frame) => frame.includes("winref/src/app.ts"))
  expect(setup.calls.some((call) => call.directory === "C:\\Users\\dev\\docs")).toBe(false)
  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "@winref/src/app.ts ")

  await setup.mockInput.typeText("@remote/")
  await setup.waitForFrame((frame) => frame.includes("remote/index.ts"))
  expect(setup.calls.some((call) => call.directory === "/cache/github.com/owner/repo")).toBe(false)
  setup.mockInput.pressEnter()
  await setup.waitFor(() => editor.plainText === "@winref/src/app.ts @remote/index.ts ")

  setup.mockInput.pressEnter()
  const payload = await setup.submitted
  expect(payload.files).toEqual([
    {
      uri: "file:///C:/Users/dev/docs/src/app.ts",
      name: "winref/src/app.ts",
      mention: { start: 0, end: 18, text: "@winref/src/app.ts" },
    },
    {
      uri: "file:///cache/github.com/owner/repo/index.ts",
      name: "remote/index.ts",
      mention: { start: 19, end: 35, text: "@remote/index.ts" },
    },
  ])
})

test("respects hidden references, alias boundaries, and error isolation", async () => {
  await using failing = await mount({ failHome: true })

  await failing.mockInput.typeText("@secret/")
  await failing.waitFor(() => failing.calls.some((call) => call.path === "/api/fs/find" && call.query === "secret/"))
  expect(failing.calls.some((call) => call.listPath === "/refs/secret")).toBe(false)

  failing.mockInput.pressEscape()
  Array.from({ length: 8 }).forEach(() => failing.mockInput.pressBackspace())
  await failing.mockInput.typeText("@homepage")
  await failing.waitForFrame((frame) => frame.includes("src/homepage.tsx"))

  Array.from({ length: 4 }).forEach(() => failing.mockInput.pressBackspace())
  await failing.mockInput.typeText("/")
  await failing.waitForFrame((frame) => frame.includes("Could not search files"))
  expect(failing.captureCharFrame()).not.toContain("src/homepage.tsx")
})

test("slow reference listing does not leak workspace files while loading", async () => {
  const gate = Promise.withResolvers<void>()
  const started = Promise.withResolvers<void>()
  await using slow = await mount({ deferHome: gate.promise, onHomeStart: () => started.resolve() })
  await slow.mockInput.typeText("@hom")
  await slow.waitForFrame((frame) => frame.includes("src/homepage.tsx"))
  await slow.mockInput.typeText("e/")
  await started.promise
  await slow.waitForFrame((frame) => frame.includes("Searching…"))
  expect(slow.captureCharFrame()).not.toContain("src/homepage.tsx")
  gate.resolve()
  await slow.waitForFrame((frame) => frame.includes("home/README.md"))
})

test("navigating into a reference subdirectory clears parent entries while loading", async () => {
  const guidesGate = Promise.withResolvers<void>()
  const guidesStarted = Promise.withResolvers<void>()
  await using subdir = await mount({
    deferGuides: guidesGate.promise,
    onGuidesStart: () => guidesStarted.resolve(),
  })
  await subdir.mockInput.typeText("@home/")
  await subdir.waitForFrame((frame) => frame.includes("home/guides/") && frame.includes("home/README.md"))
  subdir.mockInput.pressKey("TAB")
  await guidesStarted.promise
  await subdir.waitForFrame((frame) => frame.includes("Searching…"))
  expect(subdir.captureCharFrame()).not.toContain("home/README.md")
  subdir.mockInput.pressEnter()
  expect(subdir.renderer.currentFocusedEditor?.plainText).toBe("@home/guides/")
  guidesGate.resolve()
  await subdir.waitForFrame((frame) => frame.includes("home/guides/intro.md"))
})

test("late-arriving references route an already-typed reference query", async () => {
  const delay = Promise.withResolvers<void>()
  await using late = await mount({ referencesDelay: delay.promise })
  await late.mockInput.typeText("@home/")
  await late.waitFor(() => late.calls.some((call) => call.path === "/api/fs/find" && call.query === "home/"))
  delay.resolve()
  await late.waitForFrame((frame) => frame.includes("home/README.md"))
})
