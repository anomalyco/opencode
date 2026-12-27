/** @jsxImportSource @opentui/solid */
import type { FormAnswer, PermissionReply, PermissionRequest, SessionInfo, SessionMessageInfo } from "@opencode/client"
import { testRender } from "@opentui/solid"
import { expect, test } from "bun:test"
import { ConfigProvider } from "../../../src/config"
import { ClientProvider } from "../../../src/context/client"
import { DataProvider } from "../../../src/context/data"
import { Keymap } from "../../../src/context/keymap"
import { LocationProvider } from "../../../src/context/location"
import { ThemeProvider } from "../../../src/context/theme"
import { PermissionCard } from "../../../src/routes/session/permission"
import { DialogProvider } from "../../../src/ui/dialog"
import { ToastProvider } from "../../../src/ui/toast"
import { createAppFixture } from "../../fixture/app"
import { emptyThemeSource, tmpdir } from "../../fixture/fixture"
import { waitForHighlightedFrame } from "../../fixture/frame"
import { createApi, createEventStream, createFetch, directory, json } from "../../fixture/tui-client"
import { TestTuiContexts } from "../../fixture/tui-environment"
import { createTuiResolvedConfig } from "../../fixture/tui-runtime"

type Reply = { decision: PermissionReply; message?: string; answer?: FormAnswer }

const issue = {
  id: "per_issue",
  sessionID: "ses_test",
  action: "tracker_create_issue",
  resources: ["*"],
  save: ["*"],
  metadata: { input: { title: "Broken login", priority: "high", labels: ["bug", "web"], reporter: { name: "Kit" } } },
  experimental: {
    edit: {
      fields: [
        { key: "title", type: "string", title: "Title", required: true, default: "Broken login" },
        {
          key: "priority",
          type: "string",
          title: "Priority",
          options: [
            { value: "low", label: "low" },
            { value: "high", label: "high" },
          ],
          custom: false,
          default: "high",
        },
        {
          key: "labels",
          type: "multiselect",
          title: "Labels",
          options: [
            { value: "bug", label: "bug" },
            { value: "web", label: "web" },
          ],
          custom: false,
          default: ["bug", "web"],
        },
      ],
    },
  },
} satisfies PermissionRequest

function editable(fields: NonNullable<NonNullable<PermissionRequest["experimental"]>["edit"]>["fields"]) {
  return { ...issue, experimental: { edit: { fields } } } satisfies PermissionRequest
}

async function mountCard(
  request: PermissionRequest,
  options: { width?: number; height?: number; onReply?: (input: Reply) => Promise<void> } = {},
) {
  const tmp = await tmpdir()
  const replies: Reply[] = []
  const app = await testRender(
    () => (
      <TestTuiContexts directory={tmp.path} paths={{ home: tmp.path, state: tmp.path, worktree: tmp.path }}>
        <ConfigProvider config={createTuiResolvedConfig({ animations: false })}>
          <Keymap.Provider>
            <ClientProvider api={createApi(createFetch(undefined, createEventStream()).fetch)}>
              <DataProvider directory={tmp.path}>
                <LocationProvider>
                  <ThemeProvider mode="dark" source={emptyThemeSource}>
                    <ToastProvider>
                      <DialogProvider>
                        <PermissionCard
                          request={request}
                          onReply={async (input) => {
                            replies.push(input)
                            await options.onReply?.(input)
                          }}
                        />
                      </DialogProvider>
                    </ToastProvider>
                  </ThemeProvider>
                </LocationProvider>
              </DataProvider>
            </ClientProvider>
          </Keymap.Provider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: options.width ?? 100, height: options.height ?? 30, kittyKeyboard: true, targetFps: 240, maxFps: 1000 },
  )
  app.renderer.start()
  await app.waitForFrame((frame) => frame.includes("Permission required"))
  return {
    app,
    replies,
    editor: (text: string) => app.waitFor(() => app.renderer.currentFocusedEditor?.plainText === text),
    async [Symbol.asyncDispose]() {
      app.renderer.destroy()
      await tmp[Symbol.asyncDispose]()
    },
  }
}

test.each([80, 140])("lists a tool's arguments and offers to edit them at %d columns", async (width) => {
  await using card = await mountCard(issue, { width })
  const frame = card.app.captureCharFrame()
  expect(frame).toContain("Call tool tracker_create_issue")
  expect(frame).toContain("title: Broken login")
  expect(frame).toContain('labels: ["bug","web"]')
  expect(frame).toContain('reporter: {"name":"Kit"}')
  expect(frame).toContain("e edit  enter confirm")
})

test("shows every argument the terminal has room for, and says how many it leaves out", async () => {
  const input = Object.fromEntries(Array.from({ length: 14 }, (_, index) => [`arg${index}`, index]))
  await using card = await mountCard({ ...issue, metadata: { input } }, { height: 40 })
  const frame = card.app.captureCharFrame()
  Array.from({ length: 12 }, (_, index) => expect(frame).toContain(`arg${index}: ${index}`))
  expect(frame).toContain("… 2 more")
})

test("enter on an untouched card allows once without an answer", async () => {
  await using card = await mountCard(issue)
  card.app.mockInput.pressEnter()
  await card.app.waitFor(() => card.replies.length > 0)
  expect(card.replies).toEqual([{ decision: "once" }])
})

test("edits a value, reviews the change and allows it once", async () => {
  await using card = await mountCard(issue)
  card.app.mockInput.pressKey("e")
  await card.editor("Broken login")
  expect(card.app.captureCharFrame()).not.toContain("•")
  await card.app.mockInput.typeText(" page")
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("Title •") && frame.includes("2. high ✓"))
  card.app.mockInput.pressKey("1")
  await card.app.waitForFrame((frame) => frame.includes("Priority •") && frame.includes("[✓] web"))
  card.app.mockInput.pressArrow("right")
  await card.app.waitForFrame((frame) => frame.includes("2 edited · r reset"))
  const frame = card.app.captureCharFrame()
  expect(frame).toContain("Title: Broken login → Broken login page")
  expect(frame).toContain("Priority: high → low")
  expect(frame).toContain("Labels: bug, web")
  expect(frame).not.toContain("Labels •")
  expect(frame).toContain("enter allow once")
  expect(card.replies).toEqual([])

  card.app.mockInput.pressEnter()
  await card.app.waitFor(() => card.replies.length > 0)
  expect(card.replies).toEqual([
    { decision: "once", answer: { title: "Broken login page", priority: "low", labels: ["bug", "web"] } },
  ])
})

test("a single option field is reviewed before it runs", async () => {
  await using card = await mountCard(editable([{ key: "force", type: "boolean", title: "Force", default: true }]))
  card.app.mockInput.pressKey("e")
  await card.app.waitForFrame((frame) => frame.includes("1. Yes ✓"))
  card.app.mockInput.pressKey("2")
  await card.app.waitForFrame((frame) => frame.includes("Force: Yes → No"))
  expect(card.replies).toEqual([])
})

test("r on the review restores the proposed values", async () => {
  await using card = await mountCard(issue)
  card.app.mockInput.pressKey("e")
  await card.editor("Broken login")
  // A text field keeps its own r.
  await card.app.mockInput.typeText("r")
  await card.editor("Broken loginr")
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("2. high ✓"))
  card.app.mockInput.pressKey("1")
  await card.app.waitForFrame((frame) => frame.includes("[✓] bug"))
  card.app.mockInput.pressKey("1")
  await card.app.waitForFrame((frame) => frame.includes("[ ] bug"))
  card.app.mockInput.pressArrow("right")
  await card.app.waitForFrame((frame) => frame.includes("3 edited · r reset"))

  card.app.mockInput.pressKey("r")
  await card.app.waitForFrame((frame) => !frame.includes("r reset"))
  const frame = card.app.captureCharFrame()
  expect(frame).not.toContain("•")
  expect(frame).not.toContain("→")
  card.app.mockInput.pressArrow("right")
  await card.editor("Broken login")
  card.app.mockInput.pressKey("\t", { shift: true })
  await card.app.waitForFrame((frame) => frame.includes("enter allow once"))
  card.app.mockInput.pressEnter()
  await card.app.waitFor(() => card.replies.length > 0)
  expect(card.replies).toEqual([
    { decision: "once", answer: { title: "Broken login", priority: "high", labels: ["bug", "web"] } },
  ])
})

test("passing through or undoing a field leaves its proposed value exactly as it was", async () => {
  const fields = [
    { key: "body", type: "string", title: "Body", default: "  first\r\nsecond \n" },
    { key: "suffix", type: "string", title: "Suffix", default: "" },
    { ...issue.experimental.edit.fields[2]!, required: false },
  ] satisfies Parameters<typeof editable>[0]
  await using card = await mountCard(editable(fields))
  card.app.mockInput.pressKey("e")
  await card.editor("  first\nsecond \n")
  card.app.mockInput.pressEnter()
  await card.editor("")
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("[✓] bug"))
  card.app.mockInput.pressKey("1")
  await card.app.waitForFrame((frame) => frame.includes("[ ] bug"))
  card.app.mockInput.pressKey("1")
  await card.app.waitForFrame((frame) => frame.includes("[✓] bug"))
  card.app.mockInput.pressArrow("right")
  await card.app.waitForFrame((frame) => frame.includes("enter allow once"))
  expect(card.app.captureCharFrame()).not.toContain("edited")
  card.app.mockInput.pressEnter()
  await card.app.waitFor(() => card.replies.length > 0)
  expect(card.replies).toEqual([
    { decision: "once", answer: { body: "  first\r\nsecond \n", suffix: "", labels: ["bug", "web"] } },
  ])
})

test("clearing an optional value shows its removal", async () => {
  await using card = await mountCard(editable([{ key: "note", type: "string", title: "Note", default: "ab" }]))
  card.app.mockInput.pressKey("e")
  await card.editor("ab")
  card.app.mockInput.pressBackspace()
  card.app.mockInput.pressBackspace()
  await card.editor("")
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("Note: ab → (removed)"))
  card.app.mockInput.pressEnter()
  await card.app.waitFor(() => card.replies.length > 0)
  expect(card.replies).toEqual([{ decision: "once", answer: {} }])
})

test("escape leaves the edit without replying and drops the changes", async () => {
  await using card = await mountCard(issue)
  card.app.mockInput.pressKey("e")
  await card.editor("Broken login")
  await card.app.mockInput.typeText(" page")
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("Title •"))
  card.app.mockInput.pressEscape()
  await card.app.waitForFrame((frame) => frame.includes("Permission required"))
  expect(card.replies).toEqual([])

  card.app.mockInput.pressKey("e")
  await card.editor("Broken login")
  expect(card.app.captureCharFrame()).not.toContain("•")
})

test("a refused answer shows its error in the edit, which can be corrected", async () => {
  await using card = await mountCard(
    editable([{ key: "title", type: "string", title: "Title", required: true, default: "Broken login" }]),
    {
      onReply: async (input) => {
        if (input.answer?.title === "Broken login!") throw new Error("Form field is too long: title")
      },
    },
  )
  card.app.mockInput.pressKey("e")
  await card.editor("Broken login")
  await card.app.mockInput.typeText("!")
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("1 edited"))
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("Form field is too long: title"))
  expect(card.app.captureCharFrame()).toContain("Title: Broken login → Broken login!")

  card.app.mockInput.pressArrow("left")
  await card.editor("Broken login!")
  card.app.mockInput.pressBackspace()
  card.app.mockInput.pressBackspace()
  await card.editor("Broken logi")
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("→ Broken logi ") && !frame.includes("too long"))
  card.app.mockInput.pressEnter()
  await card.app.waitFor(() => card.replies.length === 2)
  expect(card.replies[1]).toEqual({ decision: "once", answer: { title: "Broken logi" } })
})

test("a request without editable fields has no edit", async () => {
  await using card = await mountCard({ ...issue, experimental: undefined })
  expect(card.app.captureCharFrame()).toContain("title: Broken login")
  expect(card.app.captureCharFrame()).not.toContain("e edit")
  card.app.mockInput.pressKey("e")
  await card.app.renderOnce()
  expect(card.app.captureCharFrame()).toContain("Permission required")
  card.app.mockInput.pressEnter()
  await card.app.waitFor(() => card.replies.length > 0)
  expect(card.replies).toEqual([{ decision: "once" }])
})

test("a session sends the edited answer, keeps the form on a 400, and lists the arguments that ran", async () => {
  const session = {
    id: "ses_test",
    title: "Edited call",
    projectID: "proj_test",
    location: { directory },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 0, updated: 0 },
  } satisfies SessionInfo
  const messages: SessionMessageInfo[] = [
    { type: "user", id: "msg_user", text: "File it", time: { created: 0 } },
    {
      type: "assistant",
      id: "msg_assistant",
      agent: "build",
      model: { providerID: "fixture", id: "fixture" },
      finish: "stop",
      time: { created: 1, completed: 3 },
      content: [
        {
          type: "tool",
          id: "call_done",
          name: "tracker_close_issue",
          time: { created: 1, completed: 2 },
          state: {
            status: "completed",
            input: { number: 41, reason: "stale", quiet: true },
            content: [{ type: "text", text: "closed" }],
            metadata: { edited: { input: { number: 42, reason: null } } },
          },
        },
        { type: "text", text: "Closed it" },
      ],
    },
  ]
  const bodies: unknown[] = []
  await using setup = await createAppFixture({
    width: 100,
    height: 40,
    config: { animations: false, tabs: { mode: "off" }, session: { verbosity: "high" } },
    args: { sessionID: session.id },
    fetch: (url, request) => {
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname.endsWith("/message")) return json({ data: messages.toReversed(), cursor: {} })
      if (url.pathname.endsWith("/inbox")) return json({ data: [] })
      if (url.pathname.endsWith("/permission")) return json({ data: [] })
      if (url.pathname === `/api/session/${session.id}/permission/${issue.id}/reply`)
        return request.json().then((body) => {
          bodies.push(body)
          return bodies.length > 1
            ? new Response(null, { status: 204 })
            : json({ _tag: "InvalidRequestError", message: "Form field is too long: title" }, { status: 400 })
        })
    },
  })
  await waitForHighlightedFrame(setup, (frame) => frame.includes("Closed it"))
  expect(setup.captureCharFrame()).toContain("tracker_close_issue [number=42, quiet=true]")

  setup.events.emit({ id: "evt_asked", created: 4, type: "permission.asked", data: issue })
  await setup.waitForFrame((frame) => frame.includes("e edit"))
  setup.mockInput.pressKey("e")
  await setup.waitFor(() => setup.renderer.currentFocusedEditor?.plainText === "Broken login")
  await setup.mockInput.typeText("!")
  setup.mockInput.pressEnter()
  await setup.waitForFrame((frame) => frame.includes("2. high ✓"))
  setup.mockInput.pressArrow("left")
  await setup.waitFor(() => setup.renderer.currentFocusedEditor?.plainText === "Broken login!")
  setup.mockInput.pressKey("\t", { shift: true })
  await setup.waitForFrame((frame) => frame.includes("1 edited"))
  setup.mockInput.pressEnter()
  await setup.waitForFrame((frame) => frame.includes("Form field is too long: title"))
  setup.mockInput.pressEnter()
  await setup.waitForFrame((frame) => !frame.includes("1 edited"))
  const body = {
    decision: "once",
    experimental: { answer: { title: "Broken login!", priority: "high", labels: ["bug", "web"] } },
  }
  expect(bodies).toEqual([body, body])
})
