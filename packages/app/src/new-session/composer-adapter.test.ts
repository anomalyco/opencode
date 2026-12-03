import { expect, mock, test } from "bun:test"
import { createRoot } from "solid-js"
import type { SessionMessageUser } from "@opencode/client/promise"
import type { ComposerSubmissionHandle } from "@/composer/adapter"
import type { Session } from "@opencode/schema/session"
import type { DraftMcpControls } from "./mcp"

// The draft's first send creates the Session, then prompts into it. A create the client gives up on can still reach
// the server and make the Session: the server cannot know the client stopped waiting. When the request itself then
// fails (the request queue aborts it after its 60 s headers timeout), nothing else would ever remove it, so sending
// again leaves an empty orphan Session behind the new one.

const removed: string[] = []

const toasts: string[] = []

let create: (input: { id: Session.ID }) => { id: Session.ID; request: Promise<unknown> } = () => {
  throw new Error("no create expected")
}

const pending = {
  ready: Promise.resolve(),
  complete: async () => {},
  rollback: async () => {},
}

mock.module("@/composer/persistence", () => ({
  useComposerState: () => ({ capture: () => ({}), ready: Promise.resolve() }),
}))

mock.module("@/composer/selection", () => ({
  createComposerModelSelection: () => ({}),
  createComposerControls: () => ({}),
}))

mock.module("@/providers/models/selection", () => ({
  useLocal: () => ({ agent: { current: () => "build" }, session: { promote() {} } }),
}))

mock.module("@/runtime/server/current", () => ({
  useData: () => ({
    session: {
      create: (input: { id: Session.ID }) => create(input),
      remove: async (sessionID: string) => {
        removed.push(sessionID)
      },
    },
  }),
  useServer: () => ({ key: "local", ctx: { handoff: { forSession: () => ({}) } } }),
}))

mock.module("@/runtime/server/client", () => ({
  useServerSDK: () => ({ api: { session: {} }, scope: "scope" }),
}))

mock.module("@/shell/tabs/tabs", () => ({ useTabs: () => ({ prepareSession: () => pending }) }))

mock.module("@/workspaces/create", () => ({ createWorktree: async () => "/wt" }))

mock.module("@/shell/notifications/toast", () => ({
  showToast: (toast: { title: string }) => {
    toasts.push(toast.title)
  },
}))

mock.module("@/runtime/i18n/language", () => ({ useLanguage: () => ({ t: (key: string) => key }) }))

mock.module("./project/controller", () => ({ createComposerProjectControls: () => ({}) }))

const { createNewSessionComposerAdapter, createNewSessionStartStore } = await import("./composer-adapter")

const selection = { agent: "build", model: { providerID: "provider", modelID: "model" } }

// SAFETY: the adapter never reads the submission target here, only retarget, which the tests leave unused.
const submission: ComposerSubmissionHandle = { target: () => ({}) as never, retarget: () => {} }

const message: SessionMessageUser = { id: "msg_d1", time: { created: 0 }, text: "alpha", type: "user" }

const settle = async () => {
  for (let i = 0; i < 5; i++) await Promise.resolve()
}

// SAFETY: the create path never reads the MCP controls; the test supplies only what the adapter calls.
const mcp = {
  controls: {} as DraftMcpControls["controls"],
  directory: () => "/repo",
  capture: () => ({}),
  toggling: () => false,
  prepare: async () => true,
  remember: () => {},
} as DraftMcpControls

const mount = () =>
  createRoot((dispose) => {
    const start = createNewSessionStartStore()

    const adapter = createNewSessionComposerAdapter({
      draftID: "draft_1",
      worktree: () => "main",
      root: () => "/repo",
      branch: () => undefined,
      submitted: () => {},
      mcp,
      start,
    })

    return { dispose, start, adapter }
  })

test("a create that fails after the draft timed out still removes the Session the server may have made", async () => {
  removed.length = 0
  toasts.length = 0

  const response = Promise.withResolvers<unknown>()
  const asked: Session.ID[] = []
  create = (input) => {
    asked.push(input.id)

    return { id: input.id, request: response.promise }
  }

  const { dispose, start, adapter } = mount()

  const started = adapter.adapter.start(selection, submission, message)

  await settle()
  expect(asked).toHaveLength(1)

  // NEW_SESSION_CREATE_TIMEOUT_MS fires: the draft comes back with its prompt while the create is still in flight.
  start.dispatch({ type: "timed-out", attempt: 1, phase: "session" })
  await settle()

  // The request queue's headers timeout then rejects the create. The request already reached the server, which may
  // have created the Session after the client stopped waiting.
  response.reject(new Error("Timed out waiting for the server to respond"))
  await started
  await settle()

  expect(removed).toEqual([asked[0]!])
  dispose()
})

test("a create that fails while the attempt is live reports the failure and keeps the Session", async () => {
  removed.length = 0
  toasts.length = 0

  const response = Promise.withResolvers<unknown>()
  create = (input) => ({ id: input.id, request: response.promise })

  const { dispose, adapter } = mount()
  const started = adapter.adapter.start(selection, submission, message)

  await settle()
  response.reject(new Error("Session creation failed"))
  await started
  await settle()

  // The attempt is still live, so the error reaches the draft and the Session stays.
  expect(removed).toEqual([])
  expect(toasts).toEqual(["prompt.toast.sessionCreateFailed.title"])
  dispose()
})
