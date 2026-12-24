import fs from "node:fs/promises"
import path from "node:path"
import { expect } from "bun:test"
import { AIError, StreamEvent } from "../../ai/src/effect"
import { OpenCode } from "@opencode/client"
import { Bus } from "@opencode/core/bus"
import { aiClient } from "@opencode/core/effect/app-node-platform"
import { Flag } from "@opencode/core/flag"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { Agent } from "@opencode/schema/agent"
import { Model } from "@opencode/schema/model"
import { Provider } from "@opencode/schema/provider"
import { AbsolutePath } from "@opencode/schema/schema"
import { Context, Effect, Layer } from "effect"
import { OpenAIChat } from "../../ai/src/protocols/openai-chat"
import { TestAI, TestLLM } from "../../ai/test/lib/testing"
import { languageModel } from "../../ai/test/lib/model"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { ServerFetch } from "../src/fetch"

const makeModel = (id: string) =>
  SessionRunnerModel.resolved(
    languageModel({
      id,
      provider: "test",
      api: OpenAIChat.api.with({ baseURL: "https://api.openai.com/v1", metadataKey: "openai" }),
    }),
    {
      capabilities: { tools: true, input: ["text"], output: ["text"] },
      cost: [],
      limit: { context: 200_000, output: 8_192 },
    },
  )

const primary = makeModel("primary-model")
const secondary = makeModel("secondary-model")
const missingRef = { providerID: Provider.ID.make("test"), id: Model.ID.make("missing-model") }
const rejected = (message: string) => new AIError({ reason: new AIError.InvalidRequest({ message }) })

const boot = (input: { readonly channel: "dev" | "latest"; readonly projectConfig?: object; readonly overrides?: string }) =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped("opencode-session-retry-")
    const global = path.join(tmp.path, "global")
    const project = path.join(tmp.path, "project")
    yield* Effect.promise(() => fs.mkdir(global))
    yield* Effect.promise(() => fs.mkdir(project))
    if (input.projectConfig)
      yield* Effect.promise(() => Bun.write(path.join(project, "opencode.json"), JSON.stringify(input.projectConfig)))
    const llm = yield* TestLLM.Test.pipe(Effect.provide(TestLLM.layer()))
    const { handler, context } = yield* ServerFetch.makeWithContext(
      {
        app: { channel: input.channel, version: "test" },
        database: { path: ":memory:" },
        config: { directory: global, claude: false },
        models: { fetch: false, snapshot: false },
        fs: { filewatcher: false, fff: false },
      },
      {
        overrides: [
          aiClient.replace(TestAI.layer(llm)),
          SessionRunnerModel.node.replace(
            Layer.succeed(SessionRunnerModel.Service, {
              select: (session) => Effect.fail(new SessionRunnerModel.ModelNotSelectedError({ sessionID: session.id })),
              resolve: (session) => {
                if (session.model?.id === missingRef.id)
                  return Effect.fail(
                    new SessionRunnerModel.ModelNotSelectedError({ sessionID: session.id }),
                  )
                return Effect.succeed(session.model?.id === secondary.ref.id ? secondary : primary)
              },
            }),
          ),
        ],
      },
    ).pipe(Effect.provideService(Flag.Overrides, input.overrides))
    const client = OpenCode.make({
      baseUrl: "http://opencode.local",
      fetch: Object.assign((url: string | URL | Request, init?: RequestInit) => handler(new Request(url, init)), {
        preconnect: fetch.preconnect,
      }),
    })
    const postRetry = (sessionID: string) =>
      Effect.promise(async () => {
        const res = await handler(
          new Request(`http://opencode.local/api/experimental/session/${sessionID}/retry`, { method: "POST" }),
        )
        const text = await res.text()
        return { status: res.status, body: text ? (JSON.parse(text) as Record<string, unknown>) : undefined }
      })
    return {
      project,
      llm,
      client,
      postRetry,
      sessions: Context.get(context, Session.Service),
      bus: Context.get(context, Bus.Service),
    }
  })

it.live("gates POST /api/experimental/session/:sessionID/retry on the session location's session_retry flag", () =>
  Effect.gen(function* () {
    // Off by default in releases.
    const release = yield* boot({ channel: "latest" })
    const releaseSession = yield* release.sessions.create({
      title: "release",
      agent: Agent.ID.make("build"),
      model: primary.ref,
      location: { directory: AbsolutePath.make(release.project) },
    })
    expect(yield* release.postRetry(releaseSession.id)).toMatchObject({
      status: 503,
      body: { _tag: "ServiceUnavailableError", service: "session_retry" },
    })

    // Enabled per-project on a release build reaches the endpoint (409 when nothing failed).
    const optedIn = yield* boot({ channel: "latest", projectConfig: { experimental: { session_retry: true } } })
    const optedSession = yield* optedIn.sessions.create({
      title: "opted-in",
      agent: Agent.ID.make("build"),
      model: primary.ref,
      location: { directory: AbsolutePath.make(optedIn.project) },
    })
    expect(yield* optedIn.postRetry(optedSession.id)).toMatchObject({
      status: 409,
      body: { _tag: "ConflictError" },
    })

    // Disabled per-project on a dev build answers 503.
    const optedOut = yield* boot({ channel: "dev", projectConfig: { experimental: { session_retry: false } } })
    const outSession = yield* optedOut.sessions.create({
      title: "opted-out",
      agent: Agent.ID.make("build"),
      model: primary.ref,
      location: { directory: AbsolutePath.make(optedOut.project) },
    })
    expect(yield* optedOut.postRetry(outSession.id)).toMatchObject({
      status: 503,
      body: { _tag: "ServiceUnavailableError", service: "session_retry" },
    })
  }),
)

it.live("retries a failed turn without adding a user message, returns 204 immediately, and maps 404/409 errors", () =>
  Effect.gen(function* () {
    const env = yield* boot({ channel: "dev" })

    // Unknown session -> 404.
    expect(yield* env.postRetry(Session.ID.create())).toMatchObject({
      status: 404,
      body: { _tag: "SessionNotFoundError" },
    })

    const created = yield* Effect.promise(() =>
      env.client.session.create({ title: "retry-e2e", location: { directory: env.project }, model: primary.ref }),
    )
    const sessionID = Session.ID.make(created.id)

    // No turn yet -> 409 ConflictError.
    expect(yield* env.postRetry(sessionID)).toMatchObject({
      status: 409,
      body: { _tag: "ConflictError" },
    })

    // First turn fails after emitting partial text and no tool calls.
    yield* env.llm.push(
      TestLLM.failAfter(
        rejected("connection dropped"),
        StreamEvent.textStart({ id: "partial" }),
        StreamEvent.textDelta({ id: "partial", text: "Half-written" }),
      ),
    )
    const user = yield* env.sessions.prompt({ sessionID, text: "Explain the bug" })
    yield* env.sessions.wait(sessionID)
    expect((yield* env.sessions.get(sessionID)).outcome).toBe("failed")

    // Staged revert -> 409 ConflictError; clearing allows retry.
    yield* env.bus.publish(SessionEvent.RevertEvent.Staged, {
      sessionID,
      revert: { messageID: user.id, files: [] },
    })
    expect(yield* env.postRetry(sessionID)).toMatchObject({
      status: 409,
      body: { _tag: "ConflictError" },
    })
    yield* env.bus.publish(SessionEvent.RevertEvent.Cleared, { sessionID })

    // Retry while paused on a gate: returns 204 immediately, and a second call gets 409 SessionBusyError.
    yield* env.llm.push(TestLLM.text("Full answer", "recovered"))
    const gate = yield* env.llm.gate()
    expect(yield* env.postRetry(sessionID)).toEqual({ status: 204, body: undefined })
    yield* gate.started
    expect(yield* env.postRetry(sessionID)).toMatchObject({
      status: 409,
      body: { _tag: "SessionBusyError", sessionID },
    })
    yield* gate.release
    yield* env.sessions.wait(sessionID)

    expect((yield* env.sessions.get(sessionID)).outcome).toBe("succeeded")
    const messages = yield* env.sessions.messages({ sessionID })
    expect(messages.filter((m) => m.type === "user")).toHaveLength(1)
    const assistants = messages.filter((m) => m.type === "assistant")
    expect(assistants).toHaveLength(2)
    expect(assistants[0]?.id).not.toBe(assistants[1]?.id)

    // The retried model request omits the failed assistant's partial text.
    const requests = yield* env.llm.requests()
    expect(requests).toHaveLength(2)
    expect(JSON.stringify(requests[1]?.messages)).not.toContain("Half-written")
    expect(requests[1]?.messages.filter((m) => m.role === "user")).toHaveLength(1)

    // Succeeded session -> 409 ConflictError.
    expect(yield* env.postRetry(sessionID)).toMatchObject({
      status: 409,
      body: { _tag: "ConflictError" },
    })
  }),
)

it.live("retries a pre-step failure with a newly selected model and keeps queued prompts waiting", () =>
  Effect.gen(function* () {
    const env = yield* boot({ channel: "dev" })
    const created = yield* Effect.promise(() =>
      env.client.session.create({ title: "pre-step", location: { directory: env.project }, model: missingRef }),
    )
    const sessionID = Session.ID.make(created.id)

    // Fails during model resolution after delivering the user message, before any assistant message exists.
    yield* env.sessions.prompt({ sessionID, text: "First prompt" })
    yield* env.sessions.wait(sessionID)
    expect((yield* env.sessions.get(sessionID)).outcome).toBe("failed")
    expect((yield* env.sessions.messages({ sessionID })).filter((m) => m.type === "assistant")).toHaveLength(0)

    // Queue a next-turn prompt without waking, and switch to a working model.
    yield* env.sessions.prompt({ sessionID, text: "Queued follow-up", delivery: "queue", resume: false })
    yield* env.sessions.switchModel({ sessionID, model: secondary.ref })

    yield* env.llm.push(TestLLM.text("First reply", "r1"), TestLLM.text("Second reply", "r2"))
    const gate = yield* env.llm.gate()
    yield* Effect.promise(() => env.client.experimental.session.retry({ sessionID }))
    yield* gate.started

    // While the retried turn is running, the queued prompt stays in the inbox.
    expect((yield* env.sessions.inbox(sessionID)).map((item) => item.type)).toEqual(["user"])
    yield* gate.release
    yield* env.sessions.wait(sessionID)

    const requests = yield* env.llm.requests()
    expect(requests).toHaveLength(2)
    expect(requests[0]?.model.id).toBe(secondary.model.id)
    expect(JSON.stringify(requests[0]?.messages)).toContain("First prompt")
    expect(JSON.stringify(requests[0]?.messages)).not.toContain("Queued follow-up")
    expect(JSON.stringify(requests[1]?.messages)).toContain("Queued follow-up")
    expect(yield* env.sessions.inbox(sessionID)).toHaveLength(0)
  }),
)