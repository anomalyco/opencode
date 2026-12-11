import { describe, expect } from "bun:test"
import path from "path"
import { ChatCompletions } from "@opencode/ai/apis"
import { Message, ReasoningPart, TextPart, ToolCallPart } from "@opencode/ai/effect"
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
import { Context, DateTime, Effect } from "effect"
import { cases } from "./plugin/fixtures/provider-metadata"
import { cases as pluginCases } from "./plugin/fixtures/provider-metadata-plugins"
import { testEffect } from "./lib/effect"
import { PluginTestLayer } from "./plugin/fixture"
import { languageModel } from "../../ai/test/lib/model"

const it = testEffect(PluginTestLayer)

const session = Session.Info.make({
  id: Session.ID.make("ses_provider_metadata"),
  projectID: Project.ID.global,
  cost: Money.USD.zero,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: DateTime.makeUnsafe(0), updated: DateTime.makeUnsafe(0) },
  location: Location.Ref.make({ directory: AbsolutePath.make("/project") }),
})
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
const transport = SessionModelTransport.Service.of({
  context: () => Context.empty(),
  close: () => Effect.void,
  closeAll: Effect.void,
})
const fixture = path.join(import.meta.dir, "plugin/fixtures/provider-metadata.ts")
const pluginFixture = path.join(import.meta.dir, "plugin/fixtures/provider-metadata-plugins.ts")

// What a request sends as each part's `native` after the plugin's context hook ran, recorded on dev before
// `@opencode/ai` dropped `providerMetadata`.
const stored = { test: { signature: "stored" } }
const signed = (signature: string) => ({ test: { signature } })
const expected: Record<string, Array<[string, unknown]>> = {
  "edits providerMetadata, then new AssistantMessage": [
    ["reasoning", signed("edited")],
    ["text", null],
  ],
  "edits providerMetadata, then Message.make": [
    ["reasoning", signed("edited")],
    ["text", null],
  ],
  "deletes providerMetadata, then new AssistantMessage": [
    ["reasoning", null],
    ["text", null],
  ],
  "drops providerMetadata by destructuring, then Message.make": [
    ["reasoning", null],
    ["text", null],
  ],
  "spreads parts into new AssistantMessage": [
    ["reasoning", stored],
    ["text", null],
  ],
  "makes parts with providerMetadata in new AssistantMessage": [
    ["reasoning", signed("made")],
    ["text", signed("text")],
  ],
  "makes parts with providerMetadata in Message.assistant": [
    ["reasoning", signed("made")],
    ["text", signed("text")],
  ],
  "makes a tool result with providerMetadata in new ToolMessage": [
    ["reasoning", stored],
    ["text", null],
    ["tool-result", signed("tool")],
  ],
  // Hook parts carry `providerMetadata`, not `native`, so this part has none.
  "builds a plain part with only native": [
    ["reasoning", null],
    ["text", null],
  ],
}
const transcript = [Message.assistant([ReasoningPart.make("Think", { native: stored }), TextPart.make("Answer")])]

// Loads a fixture plugin through `PluginModule`, as the app does, and prepares a request through its context hook.
const request = (target: string, name: string, messages: Array<Message>) =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    yield* plugins.awaitActivation
    const modules = yield* PluginModule.make().pipe(Effect.provide(Watcher.testLayer))
    const definition = yield* modules.load({ type: "add", target, options: { case: name } })
    if ("pending" in definition || "blocked" in definition) return yield* Effect.die("plugin was not loaded")
    yield* plugins.activate([definition])
    const requests = yield* SessionModelRequest.Service.pipe(Effect.provide(SessionModelRequest.layer))
    const prepared = yield* requests.primary({ session, agent: Agent.ID.make("build"), model, system: [], messages })
    return prepared.request.messages
  }).pipe(Effect.provideService(SessionModelTransport.Service, transport))

describe("plugin hooks with providerMetadata", () => {
  for (const name of Object.keys(cases)) {
    it.live(name, () =>
      Effect.gen(function* () {
        const messages = yield* request(fixture, name, transcript)
        expect(
          messages.flatMap((message) =>
            message.content.map((part): [string, unknown] => [
              part.type,
              "native" in part ? (part.native ?? null) : null,
            ]),
          ),
        ).toEqual(expected[name]!)
      }),
    )
  }
})

// A request's messages as role, message `native`, and each part's type and `native`.
const natives = (messages: ReadonlyArray<Message>): Array<unknown> =>
  messages.map((message) => [
    message.role,
    "native" in message ? (message.native ?? null) : null,
    message.content.map((part) => [part.type, "native" in part ? (part.native ?? null) : null]),
  ])

// Built per test: some plugins edit metadata in place.
const history = () => [
  Message.make({ role: "user", id: "msg_user", content: "Hi" }),
  Message.make({
    role: "assistant",
    id: "msg_assistant",
    content: [
      ReasoningPart.make("Think", { native: { anthropic: { signature: "stored" } } }),
      TextPart.make("Answer <echo>hidden</echo>", { native: { openai: { itemId: "msg_1", phase: "final" } } }),
      ToolCallPart.make({ id: "call_1", name: "bash", input: {}, native: { cursor: { callID: "c1" } } }),
    ],
  }),
  Message.tool({ id: "call_1", name: "bash", result: "ok", native: { cursor: { resultID: "r1" } } }),
]

// Recorded on dev before `@opencode/ai` dropped `providerMetadata`.
const pluginExpected: Record<string, Array<unknown>> = {
  "multiuser: tags user messages in providerMetadata": [
    ["user", { claudeMultiuser: { messageId: "msg_user" } }, [["text", null]]],
    [
      "assistant",
      null,
      [
        ["reasoning", { anthropic: { signature: "stored" } }],
        ["text", { openai: { itemId: "msg_1", phase: "final" } }],
        ["tool-call", { cursor: { callID: "c1" } }],
      ],
    ],
    ["tool", null, [["tool-result", { cursor: { resultID: "r1" } }]]],
  ],
  "plugboard: appends plain reasoning parts with only providerMetadata": [
    ["user", null, [["text", null]]],
    [
      "assistant",
      null,
      [
        ["reasoning", { anthropic: { signature: "stored" } }],
        ["text", { openai: { itemId: "msg_1", phase: "final" } }],
        ["tool-call", { cursor: { callID: "c1" } }],
      ],
    ],
    ["tool", null, [["tool-result", { cursor: { resultID: "r1" } }]]],
    [
      "assistant",
      null,
      [
        ["reasoning", { anthropic: { signature: "replayed" } }],
        ["text", null],
      ],
    ],
  ],
  "token-slim: rewrites providerMetadata on a part": [
    ["user", null, [["text", null]]],
    [
      "assistant",
      null,
      [
        ["reasoning", { anthropic: { signature: "stored" } }],
        ["text", { openai: { phase: "final" } }],
        ["tool-call", { cursor: { callID: "c1" } }],
      ],
    ],
    ["tool", null, [["tool-result", { cursor: { resultID: "r1" } }]]],
  ],
  "clm: deletes or clears providerMetadata on edited parts": [
    ["user", null, [["text", null]]],
    [
      "assistant",
      null,
      [
        ["reasoning", { anthropic: { signature: "stored" } }],
        ["text", null],
        ["tool-call", { cursor: { callID: "c1" } }],
      ],
    ],
    ["tool", null, [["tool-result", null]]],
  ],
  "cursor: adds a status to tool results' providerMetadata": [
    ["user", null, [["text", null]]],
    [
      "assistant",
      null,
      [
        ["reasoning", { anthropic: { signature: "stored" } }],
        ["text", { openai: { itemId: "msg_1", phase: "final" } }],
        ["tool-call", { cursor: { callID: "c1" } }],
      ],
    ],
    ["tool", null, [["tool-result", { cursor: { resultID: "r1", opencodeToolResult: "failure" } }]]],
  ],
  "lacuna: rebuilds messages with their @opencode/ai constructor": [
    ["user", null, [["text", null]]],
    [
      "assistant",
      null,
      [
        ["reasoning", { anthropic: { signature: "stored" } }],
        ["text", { openai: { itemId: "msg_1", phase: "final" } }],
        ["tool-call", { cursor: { callID: "c1" } }],
      ],
    ],
    ["tool", null, [["tool-result", { cursor: { resultID: "r1" } }]]],
  ],
  "magic-context: restores plain parts with only providerMetadata": [
    ["user", null, [["text", null]]],
    [
      "assistant",
      null,
      [
        ["reasoning", { anthropic: { signature: "stored" } }],
        ["text", null],
        ["tool-call", { cursor: { callID: "c1" } }],
      ],
    ],
    ["tool", null, [["tool-result", { cursor: { resultID: "r1" } }]]],
  ],
  "leakshield: swaps provider state for sentinels in place": [
    ["user", null, [["text", null]]],
    [
      "assistant",
      null,
      [
        ["reasoning", { anthropic: { signature: "[leakshield:signature]" } }],
        ["text", { openai: { itemId: "[leakshield:itemId]", phase: "[leakshield:phase]" } }],
        ["tool-call", { cursor: { callID: "[leakshield:callID]" } }],
      ],
    ],
    ["tool", null, [["tool-result", { cursor: { resultID: "[leakshield:resultID]" } }]]],
  ],
}

describe("published plugins' providerMetadata patterns", () => {
  for (const name of Object.keys(pluginCases)) {
    it.live(name, () =>
      Effect.gen(function* () {
        expect(natives(yield* request(pluginFixture, name, history()))).toEqual(pluginExpected[name]!)
      }),
    )
  }
})
