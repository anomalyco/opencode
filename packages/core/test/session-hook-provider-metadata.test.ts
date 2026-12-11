import { expect } from "bun:test"
import path from "path"
import { ChatCompletions } from "@opencode/ai/apis"
import { Message, ReasoningPart, TextPart } from "@opencode/ai/effect"
import { Agent } from "@opencode/schema/agent"
import { Money } from "@opencode/schema/money"
import { Session } from "@opencode/schema/session"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { Location } from "@opencode/core/location"
import { Plugin } from "@opencode/core/plugin"
import { PluginModule } from "@opencode/core/plugin/module"
import { Project } from "@opencode/core/project"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionModelRequest } from "@opencode/core/session/model-request"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { SessionRunnerModel } from "@opencode/core/session/runner/model"
import { ensurePluginRuntime } from "@opencode/plugin/runtime"
import { Context, DateTime, Effect } from "effect"
import { testEffect } from "./lib/effect"
import { PluginTestLayer } from "./plugin/fixture"
import { languageModel } from "../../ai/test/lib/model"

// As the CLI does at startup, so plugins' imports resolve the way they do in the app.
ensurePluginRuntime()

const it = testEffect(PluginTestLayer)

const signed = (signature: string) => ({ test: { signature } })
// Each request message's `native` and its parts', after the fixture plugin's context hook ran: recorded on dev, before
// `@opencode/ai` dropped `providerMetadata`, for the history below.
const rows: Record<string, Array<Array<unknown>>> = {
  "edit, then constructor": [
    [null, null],
    [null, signed("edited"), signed("answer")],
    [null, signed("result")],
  ],
  "delete, then Message.make": [
    [null, null],
    [null, null, signed("answer")],
    [null, signed("result")],
  ],
  "parts made with only providerMetadata": [
    [null, null],
    [null, signed("made"), signed("text")],
    [null, signed("result")],
    [null, signed("tool")],
  ],
  // Hook parts carry no `native`, so the part ends up with none.
  "plain part with only native": [
    [null, null],
    [null, null, signed("answer")],
    [null, signed("result")],
  ],
  "plain edits": [
    [{ multiuser: { messageId: "msg_user" } }, null],
    [null, signed("replayed"), null],
    [null, { test: { signature: "result", status: "failure" } }],
  ],
}

const fixture = path.join(import.meta.dir, "plugin/fixtures/provider-metadata.ts")
const model = SessionRunnerModel.resolved(
  languageModel({
    id: "gpt-5.5",
    provider: "test",
    api: ChatCompletions.with({ baseURL: "https://api.openai.com/v1" }),
  }),
  {
    capabilities: { tools: true, input: ["text"], output: ["text"] },
    cost: [],
    limit: { context: 200_000, output: 32_000 },
  },
)
const session = Session.Info.make({
  id: Session.ID.make("ses_provider_metadata"),
  projectID: Project.ID.global,
  cost: Money.USD.zero,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: DateTime.makeUnsafe(0), updated: DateTime.makeUnsafe(0) },
  location: Location.Ref.make({ directory: AbsolutePath.make("/project") }),
})

for (const name of Object.keys(rows)) {
  it.live(`plugins using providerMetadata: ${name}`, () =>
    Effect.gen(function* () {
      const plugins = yield* Plugin.Service
      yield* plugins.awaitActivation
      const modules = yield* PluginModule.make().pipe(Effect.provide(Watcher.testLayer))
      const definition = yield* modules.load({ type: "add", target: fixture, options: { case: name } })
      if ("pending" in definition || "blocked" in definition) return yield* Effect.die("plugin was not loaded")
      yield* plugins.activate([definition])
      const requests = yield* SessionModelRequest.Service.pipe(Effect.provide(SessionModelRequest.layer))
      const prepared = yield* requests.primary({
        session,
        agent: Agent.ID.make("build"),
        model,
        system: [],
        // Built per test: some plugins edit metadata in place.
        messages: [
          Message.make({ role: "user", id: "msg_user", content: "Hi" }),
          Message.assistant([
            ReasoningPart.make("Think", { native: signed("stored") }),
            TextPart.make("Answer", { native: signed("answer") }),
          ]),
          Message.tool({ id: "call_1", name: "bash", result: "ok", native: signed("result") }),
        ],
      })
      const natives = prepared.request.messages.map(
        (message): Array<unknown> => [
          "native" in message ? (message.native ?? null) : null,
          ...message.content.map((part) => ("native" in part ? (part.native ?? null) : null)),
        ],
      )
      expect(natives).toEqual(rows[name]!)
    }).pipe(
      Effect.provideService(
        SessionModelTransport.Service,
        SessionModelTransport.Service.of({
          context: () => Context.empty(),
          close: () => Effect.void,
          closeAll: Effect.void,
        }),
      ),
    ),
  )
}
