/** @jsxImportSource @opentui/solid */
import type { FormAnswer, PermissionReply, PermissionRequest, SessionInfo, SessionMessageInfo } from "@opencode/client"
import type { Plugin } from "@opencode/plugin/tui"
import { testRender, type JSX } from "@opentui/solid"
import { expect, test } from "bun:test"
import { ConfigProvider } from "../../../src/config"
import { ClientProvider } from "../../../src/context/client"
import { DataProvider } from "../../../src/context/data"
import { Keymap } from "../../../src/context/keymap"
import { LocationProvider } from "../../../src/context/location"
import { ThemeProvider, useTheme } from "../../../src/context/theme"
import { permissionEditStory } from "../../../src/feature-plugins/system/storybook/permission-edit"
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
  options: {
    width?: number
    height?: number
    subagent?: boolean
    keepDraft?: () => boolean
    onReply?: (input: Reply) => Promise<void>
  } = {},
) {
  const replies: Reply[] = []
  const mounted = await mount(
    () => (
      <PermissionCard
        request={request}
        subagent={options.subagent}
        keepDraft={options.keepDraft}
        onReply={async (input) => {
          replies.push(input)
          await options.onReply?.(input)
        }}
      />
    ),
    options,
  )
  await mounted.app.waitForFrame((frame) => frame.includes("Permission required"))
  return {
    ...mounted,
    replies,
    editor: (text: string) => mounted.app.waitFor(() => mounted.app.renderer.currentFocusedEditor?.plainText === text),
  }
}

async function mount(View: () => JSX.Element, options: { width?: number; height?: number }) {
  const tmp = await tmpdir()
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
                        <View />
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
  return {
    app,
    async [Symbol.asyncDispose]() {
      app.renderer.destroy()
      await tmp[Symbol.asyncDispose]()
    },
  }
}

test.each([80, 140])("the story's cards fit, and its proposals show their block, at %d columns", async (width) => {
  await using story = await mount(
    () =>
      permissionEditStory.render({
        theme: useTheme(),
        keymap: { layer: Keymap.createLayer },
        ui: { router: { navigate() {} } },
      } as unknown as Plugin.Context),
    { width, height: 44 },
  )
  const { app } = story
  await app.waitForFrame((frame) => frame.includes("approval cards · proposal"))
  const proposal = app.captureCharFrame()
  expect(proposal).toContain("Approving runs this block. It may call:")
  expect(proposal).toContain("- shell: gh pr create * · allowed by this approval")
  expect(proposal).toContain("- shell: git push * · denied (by your config)")
  expect(proposal).toContain("- github.add_label · already allowed")
  expect(proposal).toContain("- shell · will still ask (dynamic command)")
  // The text for clients without cards repeats the field below it.
  expect(proposal.split("Head: propose-dataview")).toHaveLength(2)
  expect(proposal).toContain("c block")
  expect(proposal).toContain("esc reject")
  app.mockInput.pressKey("c")
  await waitForHighlightedFrame(app, (frame) => frame.includes("18 }"))
  expect(app.captureCharFrame()).toContain("12 async ({ data }) => {")
  app.mockInput.pressEscape()
  await app.waitForFrame((frame) => !frame.includes("Proposed block"))

  app.mockInput.pressKey("2")
  await app.waitForFrame((frame) => frame.includes("approval cards · proposal table"))
  const table = app.captureCharFrame()
  expect(table).toContain("No activity in the last 90 days.")
  expect(table.replace(/[┃\s]+/g, " ")).toContain(
    "- tracker.close_issue · will still ask (needs approval per call by policy)",
  )
  expect(table).toContain("Crash when the config is empty")
  app.mockInput.pressKey("c")
  await waitForHighlightedFrame(app, (frame) => frame.includes("10 }"))
  expect(app.captureCharFrame()).toContain("8  async ({ data }) => {")
  app.mockInput.pressEscape()
  await app.waitForFrame((frame) => !frame.includes("Proposed block"))

  for (const [index, text] of ["Call tool tracker_create_issue", "git push --force", "permission.ts"].entries()) {
    app.mockInput.pressKey(String(index + 3))
    await app.waitForFrame((frame) => frame.includes(text) && frame.includes("Allow once"))
  }
})

test.each([80, 140])("shows a tool's arguments as editable fields at %d columns", async (width) => {
  await using card = await mountCard(issue, { width })
  const frame = card.app.captureCharFrame()
  expect(frame).toContain("Call tool tracker_create_issue")
  expect(frame).toContain("Title: Broken login")
  expect(frame).toContain("Labels: bug, web")
  // An argument without a field is still shown, and only once.
  expect(frame).toContain('reporter: {"name":"Kit"}')
  expect(frame).not.toContain("title: Broken login")
  expect(frame).toContain("Allow once   Always allow   Reject")
  expect(frame).toContain("enter allow once")
})

test("shows every argument without a field the terminal has room for, and says how many it leaves out", async () => {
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

test("an untouched card allows once also where its values would not be a valid answer", async () => {
  await using card = await mountCard(editable([{ key: "title", type: "string", title: "Title", required: true }]))
  expect(card.app.captureCharFrame()).toContain("Title: (Answer required)")
  card.app.mockInput.pressEnter()
  await card.app.waitFor(() => card.replies.length > 0)
  expect(card.replies).toEqual([{ decision: "once" }])
})

test("edits values in place and allows them once", async () => {
  await using card = await mountCard(issue)
  card.app.mockInput.pressKey("\t")
  await card.app.waitForFrame((frame) => frame.includes("› Title"))
  card.app.mockInput.pressEnter()
  await card.editor("Broken login")
  await card.app.mockInput.typeText(" page")
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("Title: Broken login → Broken login page"))
  card.app.mockInput.pressArrow("down")
  await card.app.waitForFrame((frame) => frame.includes("› Priority"))
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("2. high ✓"))
  card.app.mockInput.pressKey("1")
  await card.app.waitForFrame((frame) => frame.includes("Priority: high → low") && frame.includes("2 edited · r reset"))
  // A saved rule cannot carry edits.
  expect(card.app.captureCharFrame()).not.toContain("Always allow")
  expect(card.replies).toEqual([])

  card.app.mockInput.pressKey("\t")
  await card.app.waitForFrame((frame) => frame.includes("enter allow once"))
  card.app.mockInput.pressEnter()
  await card.app.waitFor(() => card.replies.length > 0)
  expect(card.replies).toEqual([
    { decision: "once", answer: { title: "Broken login page", priority: "low", labels: ["bug", "web"] } },
  ])
})

test("space and enter toggle a boolean without an editor", async () => {
  await using card = await mountCard(editable([{ key: "force", type: "boolean", title: "Force", default: true }]))
  card.app.mockInput.pressArrow("up")
  await card.app.waitForFrame((frame) => frame.includes("› Force: Yes"))
  card.app.mockInput.pressKey(" ")
  await card.app.waitForFrame((frame) => frame.includes("Force: Yes → No"))
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("Force: Yes") && !frame.includes("edited"))
  expect(card.replies).toEqual([])
})

test("read-only values are shown, skipped and left out of the answer", async () => {
  await using card = await mountCard(
    editable([
      { key: "project", type: "string", title: "Project", readOnly: true, default: "web" },
      { key: "force", type: "boolean", title: "Force", default: true },
    ]),
  )
  expect(card.app.captureCharFrame()).toContain("Project: web")
  card.app.mockInput.pressKey("\t")
  await card.app.waitForFrame((frame) => frame.includes("› Force"))
  card.app.mockInput.pressArrow("up")
  card.app.mockInput.pressKey(" ")
  await card.app.waitForFrame((frame) => frame.includes("› Force: Yes → No"))
  card.app.mockInput.pressArrow("down")
  card.app.mockInput.pressEnter()
  await card.app.waitFor(() => card.replies.length > 0)
  expect(card.replies).toEqual([{ decision: "once", answer: { force: false } }])
})

test("r restores the proposed values, and allowing them once sends no answer", async () => {
  await using card = await mountCard(issue)
  card.app.mockInput.pressKey("\t")
  card.app.mockInput.pressEnter()
  await card.editor("Broken login")
  // A text field keeps its own r.
  await card.app.mockInput.typeText("r")
  await card.editor("Broken loginr")
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("1 edited"))
  card.app.mockInput.pressArrow("down")
  card.app.mockInput.pressArrow("down")
  await card.app.waitForFrame((frame) => frame.includes("› Labels"))
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("1. [✓] bug"))
  card.app.mockInput.pressKey(" ")
  await card.app.waitForFrame((frame) => frame.includes("1. [ ] bug"))
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("Labels: bug, web → web") && frame.includes("r reset"))

  card.app.mockInput.pressKey("r")
  await card.app.waitForFrame((frame) => !frame.includes("edited"))
  const frame = card.app.captureCharFrame()
  expect(frame).not.toContain("→")
  expect(frame).toContain("Always allow")
  card.app.mockInput.pressKey("\t")
  card.app.mockInput.pressEnter()
  await card.app.waitFor(() => card.replies.length > 0)
  expect(card.replies).toEqual([{ decision: "once" }])
})

test("saving or undoing a value leaves the proposed one exactly as it was", async () => {
  const fields = [
    { key: "body", type: "string", title: "Body", default: "  first\r\nsecond \n" },
    { key: "suffix", type: "string", title: "Suffix", default: "" },
    { key: "force", type: "boolean", title: "Force", default: true },
  ] satisfies Parameters<typeof editable>[0]
  await using card = await mountCard(editable(fields))
  card.app.mockInput.pressKey("\t")
  card.app.mockInput.pressEnter()
  await card.editor("  first\nsecond \n")
  card.app.mockInput.pressEnter()
  card.app.mockInput.pressArrow("down")
  card.app.mockInput.pressEnter()
  await card.editor("")
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("› Suffix: (empty)"))
  expect(card.app.captureCharFrame()).not.toContain("edited")
  card.app.mockInput.pressArrow("down")
  card.app.mockInput.pressKey(" ")
  await card.app.waitForFrame((frame) => frame.includes("1 edited"))
  card.app.mockInput.pressKey("\t")
  card.app.mockInput.pressEnter()
  await card.app.waitFor(() => card.replies.length > 0)
  expect(card.replies).toEqual([
    { decision: "once", answer: { body: "  first\r\nsecond \n", suffix: "", force: false } },
  ])
})

test("clearing an optional value shows its removal", async () => {
  await using card = await mountCard(editable([{ key: "note", type: "string", title: "Note", default: "ab" }]))
  card.app.mockInput.pressKey("\t")
  card.app.mockInput.pressEnter()
  await card.editor("ab")
  card.app.mockInput.pressBackspace()
  card.app.mockInput.pressBackspace()
  await card.editor("")
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("Note: ab → (removed)"))
  card.app.mockInput.pressKey("\t")
  card.app.mockInput.pressEnter()
  await card.app.waitFor(() => card.replies.length > 0)
  expect(card.replies).toEqual([{ decision: "once", answer: {} }])
})

test("escape drops an open edit without rejecting, then rejects", async () => {
  await using card = await mountCard(issue)
  card.app.mockInput.pressKey("\t")
  card.app.mockInput.pressEnter()
  await card.editor("Broken login")
  await card.app.mockInput.typeText(" page")
  card.app.mockInput.pressEscape()
  await card.app.waitForFrame((frame) => frame.includes("› Title: Broken login") && frame.includes("esc reject"))
  card.app.mockInput.pressArrow("up")
  card.app.mockInput.pressArrow("down")
  card.app.mockInput.pressArrow("down")
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("1. [✓] bug"))
  card.app.mockInput.pressKey("1")
  await card.app.waitForFrame((frame) => frame.includes("1. [ ] bug"))
  card.app.mockInput.pressEscape()
  await card.app.waitForFrame((frame) => frame.includes("Labels: bug, web") && !frame.includes("edited"))
  expect(card.replies).toEqual([])

  card.app.mockInput.pressEscape()
  await card.app.waitFor(() => card.replies.length > 0)
  expect(card.replies).toEqual([{ decision: "reject" }])
})

test("a subagent's card keeps its edits through a cancelled rejection, and forgets them once rejected", async () => {
  let pending = true
  const options = {
    subagent: true,
    keepDraft: () => pending,
    onReply: async () => {
      pending = false
    },
  }
  {
    await using card = await mountCard(issue, options)
    card.app.mockInput.pressKey("\t")
    card.app.mockInput.pressEnter()
    await card.editor("Broken login")
    await card.app.mockInput.typeText("!")
    card.app.mockInput.pressEnter()
    await card.app.waitForFrame((frame) => frame.includes("1 edited"))
    card.app.mockInput.pressEscape()
    await card.app.waitForFrame((frame) => frame.includes("Reject permission"))
    card.app.mockInput.pressEscape()
    await card.app.waitForFrame((frame) => frame.includes("Title: Broken login → Broken login!"))
    card.app.mockInput.pressEscape()
    await card.app.waitForFrame((frame) => frame.includes("Reject permission"))
    card.app.mockInput.pressEnter()
    await card.app.waitFor(() => card.replies.length > 0)
    expect(card.replies).toEqual([{ decision: "reject", message: undefined }])
  }
  await using again = await mountCard(issue)
  expect(again.app.captureCharFrame()).toContain("Title: Broken login")
  expect(again.app.captureCharFrame()).not.toContain("edited")
})

test("always allow explains its rule while it is focused", async () => {
  await using card = await mountCard(issue)
  card.app.mockInput.pressArrow("right")
  await card.app.waitForFrame((frame) => frame.includes("This will always allow tracker_create_issue"))
  card.app.mockInput.pressEnter()
  await card.app.waitFor(() => card.replies.length > 0)
  expect(card.replies).toEqual([{ decision: "always" }])
})

test("a refused answer shows its error on the card, where it can be corrected", async () => {
  await using card = await mountCard(
    editable([{ key: "title", type: "string", title: "Title", required: true, default: "Broken login" }]),
    {
      onReply: async (input) => {
        if (input.answer?.title === "Broken login!") throw new Error("Form field is too long: title")
      },
    },
  )
  card.app.mockInput.pressKey("\t")
  card.app.mockInput.pressEnter()
  await card.editor("Broken login")
  await card.app.mockInput.typeText("!")
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("1 edited"))
  card.app.mockInput.pressKey("\t")
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("Form field is too long: title"))
  expect(card.app.captureCharFrame()).toContain("Title: Broken login → Broken login!")

  card.app.mockInput.pressKey("\t")
  card.app.mockInput.pressEnter()
  await card.editor("Broken login!")
  card.app.mockInput.pressBackspace()
  card.app.mockInput.pressBackspace()
  await card.editor("Broken logi")
  card.app.mockInput.pressEnter()
  await card.app.waitForFrame((frame) => frame.includes("→ Broken logi ") && !frame.includes("too long"))
  card.app.mockInput.pressKey("\t")
  card.app.mockInput.pressEnter()
  await card.app.waitFor(() => card.replies.length === 2)
  expect(card.replies[1]).toEqual({ decision: "once", answer: { title: "Broken logi" } })
})

test.each([80, 140])("a card taller than the terminal scrolls to every value at %d columns", async (width) => {
  const field = (index: number) => ({
    key: `arg${index}`,
    type: "string" as const,
    title: `Arg ${index}`,
    readOnly: index !== 29,
    default: `value ${index}`,
  })
  const rest = Array.from({ length: 29 }, (_, index) => field(index + 1))
  await using card = await mountCard(editable([field(0), ...rest]), { width, height: 24 })
  expect(card.app.captureCharFrame()).toContain("Arg 0: value 0")
  expect(card.app.captureCharFrame()).not.toContain("Arg 29")
  expect(card.app.captureCharFrame()).toContain("Allow once")
  card.app.mockInput.pressArrow("down")
  await card.app.waitForFrame((frame) => !frame.includes("Arg 0:") && frame.includes("Arg 1:"))
  card.app.mockInput.pressArrow("up")
  await card.app.waitForFrame((frame) => frame.includes("› Arg 29: value 29"))
  expect(card.app.captureCharFrame()).toContain("Allow once")
})

test("a request without editable fields keeps the plain card", async () => {
  await using card = await mountCard({ ...issue, experimental: undefined })
  expect(card.app.captureCharFrame()).toContain("title: Broken login")
  expect(card.app.captureCharFrame()).toContain("⇆ select  enter confirm")
  card.app.mockInput.pressEnter()
  await card.app.waitFor(() => card.replies.length > 0)
  expect(card.replies).toEqual([{ decision: "once" }])
})

test("a session sends the edited answer, keeps the card on a 400, and lists the arguments that ran", async () => {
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
  await setup.waitForFrame((frame) => frame.includes("enter allow once"))
  setup.mockInput.pressKey("\t")
  setup.mockInput.pressEnter()
  await setup.waitFor(() => setup.renderer.currentFocusedEditor?.plainText === "Broken login")
  await setup.mockInput.typeText("!")
  setup.mockInput.pressEnter()
  await setup.waitForFrame((frame) => frame.includes("1 edited"))
  setup.mockInput.pressKey("\t")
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
