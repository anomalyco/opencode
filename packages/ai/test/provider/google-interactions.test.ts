import { describe, expect } from "bun:test"
import { Deferred, Effect, Fiber, Stream } from "effect"
import { ai, Media, Message, MediaPart, ToolDefinition } from "../../src/effect.js"
import { GoogleInteractions } from "../../src/protocols/google-interactions.js"
import { Google } from "../../src/providers/google.js"
import { Auth } from "../../src/route/auth.js"
import { compileRequest } from "../../src/testing.js"
import { it } from "../lib/effect.js"
import { dynamicResponse, fixedResponse } from "../lib/http.js"
import { sseEvents } from "../lib/sse.js"
import { generateResponse } from "../lib/response.js"
import { languageModel } from "../lib/model.js"

const model = Google.google({ apiKey: "test", baseURL: "https://generativelanguage.test/v1beta" }).model(
  "gemini-3.8-flash",
  { api: "interactions" },
)

const interactions = GoogleInteractions.api.with({
  baseURL: "https://generativelanguage.test/v1beta",
  auth: Auth.header("x-goog-api-key", "test"),
  metadataKey: "google",
})
const toolUpdates = { updates: ["add", "remove", "replace"] } as const
const updating = languageModel({
  id: "gemini-4-neon",
  provider: "google",
  api: interactions,
  capabilities: { systemUpdates: true, tools: toolUpdates },
})

const defineTool = (name: string, description = `${name} tool`) =>
  ToolDefinition.make({ name, description, inputSchema: { type: "object" } })
const read = defineTool("read")
const edit = defineTool("edit")
const write = defineTool("write")
const fn = (tool: ToolDefinition) => ({
  type: "function",
  name: tool.name,
  description: tool.description,
  parameters: tool.inputSchema,
})
const ui = (text: string) => ({ type: "user_input", content: [{ type: "text", text }] })
const mo = (text: string) => ({ type: "model_output", content: [{ type: "text", text }] })
const si = (
  texts: ReadonlyArray<string>,
  tools: { removed?: ReadonlyArray<string>; added?: ReadonlyArray<ToolDefinition> } = {},
) => ({
  type: "system_input",
  ...(texts.length ? { content: texts.map((text) => ({ type: "text", text })) } : {}),
  ...(tools.removed ? { removed_tools: tools.removed.map((name) => ({ type: "function", name })) } : {}),
  ...(tools.added ? { added_tools: tools.added.map(fn) } : {}),
})
const wrapped = (text: string) => ui(`<system-update>\n${text}\n</system-update>`)
const call = Message.assistant([{ type: "tool-call", id: "call_1", name: "read", input: { path: "a.txt" } }])
const result = Message.tool({ id: "call_1", name: "read", result: { text: "contents" } })
const loop = [
  {
    type: "function_call",
    id: "call_1",
    name: "read",
    arguments: { path: "a.txt" },
    signature: "skip_thought_signature_validator",
  },
  { type: "function_result", call_id: "call_1", name: "read", result: { text: "contents" } },
]
const compile = (input: Parameters<typeof ai.request>[0]) =>
  compileRequest(ai.request(input)).pipe(Effect.map((prepared) => prepared.body))

const generate = (...events: ReadonlyArray<unknown>) =>
  ai.generate(ai.request({ model, prompt: "Hi" })).pipe(Effect.provide(fixedResponse(sseEvents(...events))))

describe("Google Interactions", () => {
  it.effect("sends Gemini safety settings in the Interactions request", () =>
    Effect.gen(function* () {
      const bodies: unknown[] = []
      const layer = dynamicResponse((input) =>
        Effect.sync(() => {
          bodies.push(JSON.parse(input.text))
          return input.respond(
            sseEvents({ event_type: "interaction.completed", interaction: { status: "completed" } }),
            {
              headers: { "content-type": "text/event-stream" },
            },
          )
        }),
      )
      const configured = Google.google({
        apiKey: "test",
        baseURL: "https://generativelanguage.test/v1beta",
        safetySettings: [
          { category: "HARM_CATEGORY_HARASSMENT", threshold: "BLOCK_LOW_AND_ABOVE" },
          { category: "HARM_CATEGORY_HATE_SPEECH", threshold: "BLOCK_ONLY_HIGH" },
        ],
      }).model("gemini-3.8-flash", { api: "interactions" })
      yield* ai.generate(ai.request({ model: configured, prompt: "Hi" })).pipe(Effect.provide(layer))

      expect(bodies).toHaveLength(1)
      expect(bodies[0]).toHaveProperty("safety_settings", [
        { type: "harassment", threshold: "block_low_and_above" },
        { type: "hate_speech", threshold: "block_only_high" },
      ])
      expect(bodies[0]).not.toHaveProperty("safetySettings")
    }),
  )

  it.effect("lowers DOCX as a document and rejects an undocumented Office MIME type", () =>
    Effect.gen(function* () {
      const docx = "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
      const docm = "application/vnd.ms-word.document.macroenabled.12"
      const request = (mime: string) => ai.request({ model, prompt: MediaPart.make(Media.base64("UEsDBA==", mime)) })

      const compiled = yield* compileRequest(request(docx))
      expect(compiled.body.input).toEqual([
        { type: "user_input", content: [{ type: "document", mime_type: docx, data: "UEsDBA==" }] },
      ])

      const error = yield* compileRequest(request(docm)).pipe(Effect.flip)
      expect(error.reason).toMatchObject({
        _tag: "InvalidRequest",
        message: `Google Interactions does not support ${docm} document input`,
      })
    }),
  )

  it.effect("classifies premature EOF before interaction.completed as an incomplete stream", () =>
    Effect.gen(function* () {
      const error = yield* generate(
        { event_type: "interaction.created", interaction: { id: "int_1" } },
        { event_type: "step.start", index: 0, step: { type: "model_output", content: [] } },
        { event_type: "step.delta", index: 0, delta: { type: "text", text: "Partial" } },
      ).pipe(Effect.flip)

      expect(error.reason).toMatchObject({
        _tag: "Provider",
        message: "The provider response ended unexpectedly.",
        problem: "incomplete-stream",
      })
      expect(error.partial?.text).toBe("Partial")
      expect(error.isRetryable).toBe(true)
    }),
  )

  it.effect("normalizes completed interactions that emitted function_call steps to tool-calls", () =>
    Effect.gen(function* () {
      const withToolCall = yield* generate(
        {
          event_type: "step.start",
          index: 0,
          step: { type: "function_call", id: "call_1", name: "lookup", arguments: { query: "weather" } },
        },
        { event_type: "step.stop", index: 0 },
        { event_type: "interaction.completed", interaction: { id: "int_1", status: "completed" } },
      )
      const textOnly = yield* generate(
        { event_type: "step.start", index: 0, step: { type: "model_output", content: [] } },
        { event_type: "step.delta", index: 0, delta: { type: "text", text: "Done." } },
        { event_type: "step.stop", index: 0 },
        { event_type: "interaction.completed", interaction: { id: "int_2", status: "completed" } },
      )

      expect(Message.toolCalls(withToolCall.message)).toMatchObject([
        { id: "call_1", name: "lookup", input: { query: "weather" } },
      ])
      expect(withToolCall.finish).toEqual({ reason: "tool-calls", raw: "completed" })
      expect(textOnly.finish).toEqual({ reason: "stop", raw: "completed" })
    }),
  )

  it.effect("omits native metadata for unsigned thought and function_call steps", () =>
    Effect.gen(function* () {
      const response = yield* generate(
        { event_type: "step.start", index: 0, step: { type: "thought", summary: [{ type: "text", text: "Plan." }] } },
        { event_type: "step.stop", index: 0 },
        {
          event_type: "step.start",
          index: 1,
          step: { type: "function_call", id: "call_1", name: "lookup", arguments: { query: "weather" } },
        },
        { event_type: "step.stop", index: 1 },
        { event_type: "interaction.completed", interaction: { id: "int_1", status: "completed" } },
      )

      expect(response.message.content.map((part) => part.type)).toEqual(["reasoning", "tool-call"])
      for (const part of response.message.content) expect(Object.hasOwn(part, "native")).toBe(false)
    }),
  )

  it.effect("discards unclosed tool calls at interaction.completed", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(ai.request({ model, prompt: "Hi" })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              {
                event_type: "step.start",
                index: 0,
                step: { type: "function_call", id: "call_1", name: "lookup", arguments: {} },
              },
              {
                event_type: "step.delta",
                index: 0,
                delta: { type: "arguments_delta", arguments: '{"query":"wea' },
              },
              { event_type: "interaction.completed", interaction: { id: "int_1", status: "incomplete" } },
            ),
          ),
        ),
      )

      expect(response.toolCalls).toEqual([])
      expect(
        response.events.some(
          (event) => event.type === "tool-input-end" || event.type === "tool-call" || event.type === "tool-input-error",
        ),
      ).toBe(false)
      expect(response.finish).toEqual({ reason: "length", raw: "incomplete" })
    }),
  )

  it.effect("marks malformed and unexpected tool-call failures as retryable incomplete streams", () =>
    Effect.gen(function* () {
      const codes = ["malformed_function_call", "malformed_tool_call", "unexpected_tool_call", "malformed_response"]
      for (const code of codes) {
        const completedEvent = {
          event_type: "interaction.completed",
          interaction: { status: "failed", errors: [{ code, message: `Stopped: ${code}` }] },
        }
        const fromCompleted = yield* generate(
          { event_type: "step.start", index: 0, step: { type: "thought", signature: "sig_1" } },
          {
            event_type: "step.delta",
            index: 0,
            delta: { type: "thought_summary", content: { type: "text", text: "Planning tool call" } },
          },
          { event_type: "step.stop", index: 0 },
          completedEvent,
        ).pipe(Effect.flip)

        expect(fromCompleted.reason).toMatchObject({
          _tag: "Provider",
          problem: "incomplete-stream",
          message: `Stopped: ${code}`,
          body: JSON.stringify(completedEvent),
        })
        // The partial keeps only the answer text, and only reasoning arrived.
        expect(fromCompleted.partial).toEqual({ text: "" })
        expect(fromCompleted.isRetryable).toBe(true)

        const streamEvent = { event_type: "error", error: { code, message: `Stream error: ${code}` } }
        const fromError = yield* generate(streamEvent).pipe(Effect.flip)
        expect(fromError.reason).toMatchObject({
          _tag: "Provider",
          problem: "incomplete-stream",
          message: `Stream error: ${code}`,
          body: JSON.stringify(streamEvent),
        })
        expect(fromError.isRetryable).toBe(true)
      }
    }),
  )

  it.effect("keeps deterministic tool and image output rejections non-retryable", () =>
    Effect.gen(function* () {
      for (const code of ["missing_thought_signature", "too_many_tool_calls", "no_image"]) {
        const completedEvent = {
          event_type: "interaction.completed",
          interaction: { status: "failed", errors: [{ code, message: `Rejected: ${code}` }] },
        }
        const fromCompleted = yield* generate(completedEvent).pipe(Effect.flip)
        expect(fromCompleted.reason).toMatchObject({
          _tag: "InvalidOutput",
          route: "google/interactions",
          message: `Rejected: ${code}`,
          body: JSON.stringify(completedEvent),
        })
        expect(fromCompleted.isRetryable).toBe(false)

        const streamEvent = { event_type: "error", error: { code, message: `Stream rejected: ${code}` } }
        const fromError = yield* generate(streamEvent).pipe(Effect.flip)
        expect(fromError.reason).toMatchObject({
          _tag: "InvalidOutput",
          route: "google/interactions",
          message: `Stream rejected: ${code}`,
          body: JSON.stringify(streamEvent),
        })
        expect(fromError.isRetryable).toBe(false)
      }
    }),
  )

  it.effect("classifies plain-string stream error payloads by their message", () =>
    Effect.gen(function* () {
      const rateLimited = { event_type: "error", error: "Rate limit exceeded, too many requests" }
      const rateLimitError = yield* generate(rateLimited).pipe(Effect.flip)
      expect(rateLimitError.reason).toMatchObject({
        _tag: "RateLimit",
        message: "Rate limit exceeded, too many requests",
        body: JSON.stringify(rateLimited),
      })

      const overflow = { event_type: "error", error: "prompt is too long" }
      const overflowError = yield* generate(overflow).pipe(Effect.flip)
      expect(overflowError.reason).toMatchObject({
        _tag: "ContextOverflow",
        message: "prompt is too long",
        body: JSON.stringify(overflow),
      })

      const bare = yield* generate({ event_type: "error" }).pipe(Effect.flip)
      expect(bare.reason).toMatchObject({ _tag: "Provider", message: "Google Interactions stream error" })
    }),
  )

  it.effect("classifies blocked Interactions generations as non-retryable content policy errors", () =>
    Effect.gen(function* () {
      const codes = [
        "safety",
        "recitation",
        "prohibited_content",
        "spii",
        "blocklist",
        "image_safety",
        "image_prohibited_content",
        "image_recitation",
        "content_blocked",
      ]
      for (const code of codes) {
        const completedEvent = {
          event_type: "interaction.completed",
          interaction: { status: "failed", errors: [{ code, message: `Blocked: ${code}` }] },
        }
        const fromCompleted = yield* generate(completedEvent).pipe(Effect.flip)
        expect(fromCompleted.reason).toMatchObject({
          _tag: "ContentFilter",
          message: `Blocked: ${code}`,
          body: JSON.stringify(completedEvent),
        })
        expect(fromCompleted.isRetryable).toBe(false)

        const streamEvent = { event_type: "error", error: { code, message: `Stream blocked: ${code}` } }
        const fromError = yield* generate(streamEvent).pipe(Effect.flip)
        expect(fromError.reason).toMatchObject({
          _tag: "ContentFilter",
          message: `Stream blocked: ${code}`,
          body: JSON.stringify(streamEvent),
        })
        expect(fromError.isRetryable).toBe(false)
      }
    }),
  )

  it.effect("ignores text_annotation_delta on model_output while rejecting unknown delta modalities", () =>
    Effect.gen(function* () {
      const response = yield* generate(
        { event_type: "step.start", index: 0, step: { type: "model_output", content: [] } },
        { event_type: "step.delta", index: 0, delta: { type: "text", text: "Hello " } },
        {
          event_type: "step.delta",
          index: 0,
          delta: {
            type: "text_annotation_delta",
            annotations: [
              { type: "url_citation", url: "https://example.com", title: "Example", start_index: 0, end_index: 5 },
            ],
          },
        },
        { event_type: "step.delta", index: 0, delta: { type: "text", text: "world." } },
        { event_type: "step.stop", index: 0 },
        { event_type: "interaction.completed", interaction: { id: "int_ann", status: "completed" } },
      )

      expect(Message.text(response.message)).toBe("Hello world.")
      expect(response.finish).toEqual({ reason: "stop", raw: "completed" })

      const unknown = yield* generate(
        { event_type: "step.start", index: 0, step: { type: "model_output", content: [] } },
        { event_type: "step.delta", index: 0, delta: { type: "image", mime_type: "image/png", data: "AA==" } },
      ).pipe(Effect.flip)

      expect(unknown.reason).toMatchObject({
        _tag: "InvalidOutput",
        route: "google-interactions",
        message: "Unsupported Interactions delta: image",
      })
    }),
  )

  describe("system and tool updates", () => {
    it.effect("sends a system update before the next user turn as a system_input", () =>
      Effect.gen(function* () {
        const messages = [
          Message.user("One."),
          Message.assistant("Done."),
          Message.system("Reply in French."),
          Message.user("Two."),
        ]
        const body = yield* compile({ model: updating, system: "Be helpful.", messages })
        expect(body.system_instruction).toBe("Be helpful.")
        expect(body.input).toEqual([ui("One."), mo("Done."), si(["Reply in French."]), ui("Two.")])

        const after = yield* compile({
          model: updating,
          system: "Be helpful.",
          messages: [
            Message.user("One."),
            Message.assistant("Done."),
            Message.user("Two."),
            Message.system("Reply in French."),
          ],
        })
        expect(after.input).toEqual(body.input)
      }),
    )

    it.effect("keeps today's wrapped user text without the capability", () =>
      Effect.gen(function* () {
        const body = yield* compile({
          model,
          tools: [read, edit],
          messages: [
            Message.user("One."),
            Message.assistant("Done."),
            Message.system("Reply in French."),
            Message.tools({ add: [write], remove: ["edit"] }),
            Message.user("Two."),
          ],
        })
        expect(body.input).toEqual([ui("One."), mo("Done."), wrapped("Reply in French."), ui("Two.")])
        expect(body.tools).toEqual([fn(read), fn(write)])
      }),
    )

    it.effect("continues a tool loop after a placeholder model step", () =>
      Effect.gen(function* () {
        const history = [Message.user("Read a.txt."), call, result, Message.system("Reply in French.")]
        const body = yield* compile({ model: updating, tools: [read], messages: history })
        const expected = [ui("Read a.txt."), ...loop, mo("…"), si(["Reply in French."]), ui("Continue.")]
        expect(body.input).toEqual(expected)

        const replay = yield* compile({
          model: updating,
          tools: [read],
          messages: [...history, Message.assistant("Fini.")],
        })
        expect(replay.input).toEqual([...expected, mo("Fini.")])
      }),
    )

    it.effect("sends an update between a tool call and its result after the result", () =>
      Effect.gen(function* () {
        const body = yield* compile({
          model: updating,
          tools: [read],
          messages: [Message.user("Read a.txt."), call, Message.system("Reply in French."), result],
        })
        expect(body.input).toEqual([ui("Read a.txt."), ...loop, mo("…"), si(["Reply in French."]), ui("Continue.")])
      }),
    )

    it.effect("merges the text and tool updates of one boundary into one step", () =>
      Effect.gen(function* () {
        const body = yield* compile({
          model: updating,
          system: "Be helpful.",
          tools: [read, edit],
          messages: [
            Message.user("One."),
            call,
            result,
            Message.system("Reply in French."),
            Message.tools({ add: [write], remove: ["edit"] }),
            Message.system("Be brief."),
          ],
        })
        expect(body.system_instruction).toBe("Be helpful.")
        expect(body.tools).toEqual([fn(read), fn(edit)])
        expect(body.input).toEqual([
          ui("One."),
          ...loop,
          mo("…"),
          si(["Reply in French.", "Be brief."], { removed: ["edit"], added: [write] }),
          ui("Continue."),
        ])
      }),
    )

    it.effect("adds, removes and redefines function tools while top-level tools stay frozen", () =>
      Effect.gen(function* () {
        const v2 = defineTool("edit", "edit v2")
        const body = yield* compile({
          model: updating,
          tools: [read, edit],
          messages: [
            Message.user("One."),
            Message.assistant("A."),
            Message.tools({ add: [write] }),
            Message.user("Two."),
            Message.assistant("B."),
            Message.tools({ add: [v2] }),
            Message.tools({ remove: ["write"] }),
            Message.user("Three."),
            Message.assistant("C."),
            Message.tools({ add: [read], remove: ["read"] }),
            Message.tools({ remove: ["read"] }),
            Message.user("Four."),
          ],
        })
        expect(body.tools).toEqual([fn(read), fn(edit)])
        expect(body.input).toEqual([
          ui("One."),
          mo("A."),
          si([], { added: [write] }),
          ui("Two."),
          mo("B."),
          si([], { removed: ["edit", "write"], added: [v2] }),
          ui("Three."),
          mo("C."),
          si([], { removed: ["read"] }),
          ui("Four."),
        ])
      }),
    )

    it.effect("re-adds a tool removed earlier without removing it again", () =>
      Effect.gen(function* () {
        const body = yield* compile({
          model: updating,
          tools: [read, edit],
          messages: [
            Message.user("One."),
            Message.assistant("A."),
            Message.tools({ remove: ["edit"] }),
            Message.user("Two."),
            Message.assistant("B."),
            Message.tools({ add: [edit] }),
            Message.user("Three."),
          ],
        })
        expect(body.tools).toEqual([fn(read), fn(edit)])
        expect(body.input).toEqual([
          ui("One."),
          mo("A."),
          si([], { removed: ["edit"] }),
          ui("Two."),
          mo("B."),
          si([], { added: [edit] }),
          ui("Three."),
        ])
      }),
    )

    it.effect("folds tool updates without system updates and keeps hosted tools unsupported", () =>
      Effect.gen(function* () {
        const toolsOnly = languageModel({
          id: "gemini-4-neon",
          provider: "google",
          api: interactions,
          capabilities: { tools: toolUpdates },
        })
        const messages = [
          Message.user("One."),
          Message.assistant("A."),
          Message.tools({ add: [write] }),
          Message.user("Two."),
        ]
        const folded = yield* compile({ model: toolsOnly, tools: [read], messages })
        expect(folded.tools).toEqual([fn(read), fn(write)])
        expect(folded.input).toEqual([ui("One."), mo("A."), ui("Two.")])

        const withHosted = yield* compile({
          model: updating,
          tools: [read],
          messages: [
            Message.user("One."),
            Message.assistant("A."),
            Message.tools({ add: [Google.googleSearch()] }),
            Message.user("Two."),
          ],
        })
        expect(withHosted.tools).toEqual([fn(read), { type: "google_search" }])
        expect(withHosted.input).toEqual([ui("One."), mo("A."), ui("Two.")])
      }),
    )

    it.effect("starts a previous_interaction_id continuation with the update", () =>
      Effect.gen(function* () {
        const body = yield* compile({
          model: updating,
          tools: [read],
          native: { previousInteractionId: "int_1" },
          messages: [result, Message.system("Reply in French.")],
        })
        expect(body.previous_interaction_id).toBe("int_1")
        expect(body.input).toEqual([loop[1], mo("…"), si(["Reply in French."]), ui("Continue.")])

        const next = yield* compile({
          model: updating,
          tools: [read],
          native: { previousInteractionId: "int_2" },
          messages: [Message.system("Reply in French."), Message.user("Two.")],
        })
        expect(next.input).toEqual([si(["Reply in French."]), ui("Two.")])
      }),
    )
  })
})

describe("Google Interactions response continuation", () => {
  const request = ai.request({
    model,
    prompt: "Count.",
    maxTokens: 66000,
    tools: [{ name: "lookup", description: "Lookup", inputSchema: { type: "object" } }],
  })
  const scripted = (...responses: ReadonlyArray<string | ReadableStream<Uint8Array> | Response>) => {
    const bodies: Array<Record<string, unknown>> = []
    const layer = dynamicResponse((input) =>
      Effect.sync(() => {
        const response = responses[Math.min(bodies.length, responses.length - 1)]
        bodies.push(JSON.parse(input.text))
        if (response instanceof Response) return input.respond(response.body, response)
        return input.respond(response, { headers: { "content-type": "text/event-stream" } })
      }),
    )
    return { bodies, layer }
  }
  const startText = (index: number) => ({ event_type: "step.start", index, step: { type: "model_output" } })
  const text = (index: number, value: string) => ({
    event_type: "step.delta",
    index,
    delta: { type: "text", text: value },
  })
  const checkpoint = (token: string, usage?: Record<string, number>) => ({
    event_type: "interaction.status_update",
    status: "in_progress",
    continuation_token: token,
    usage,
  })
  const completed = (interaction: Record<string, unknown> = {}) => ({
    event_type: "interaction.completed",
    interaction: { status: "completed", ...interaction },
  })

  const continueWith = (token: string) =>
    sseEvents(completed({ status: "requires_continuation", continuation_token: token }))

  const disconnect = (frames: string, message: string) => {
    let sent = false
    return new ReadableStream<Uint8Array>({
      pull(controller) {
        if (sent) return controller.error(new Error(message))
        sent = true
        controller.enqueue(new TextEncoder().encode(frames))
      },
    })
  }

  it.effect("joins two hops into one response with signatures, tool calls, and combined usage", () =>
    Effect.gen(function* () {
      const server = scripted(
        sseEvents(
          {
            event_type: "step.start",
            index: 0,
            step: { type: "thought", summary: [{ type: "text", text: "Plan." }], signature: "signed-thought" },
          },
          { event_type: "step.stop", index: 0 },
          startText(1),
          text(1, "One"),
          checkpoint("older-checkpoint", { total_input_tokens: 7, total_output_tokens: 1 }),
          text(1, ", two"),
          completed({
            status: "requires_continuation",
            continuation_token: "next-hop",
            usage: {
              total_input_tokens: 10,
              total_cached_tokens: 3,
              total_output_tokens: 3,
              total_thought_tokens: 4,
              total_tokens: 17,
            },
          }),
        ),
        sseEvents(
          startText(1),
          text(1, ", three."),
          { event_type: "step.stop", index: 1 },
          {
            event_type: "step.start",
            index: 2,
            step: { type: "function_call", id: "call_1", name: "lookup", arguments: { count: 3 } },
          },
          {
            event_type: "step.delta",
            index: 2,
            delta: { type: "thought_signature", signature: "signed-tool" },
          },
          { event_type: "step.stop", index: 2 },
          completed({
            id: "final-hop",
            usage: {
              total_input_tokens: 17,
              total_cached_tokens: 10,
              total_output_tokens: 4,
              total_thought_tokens: 2,
              total_tokens: 23,
            },
          }),
        ),
      )
      const result = yield* generateResponse(request).pipe(Effect.provide(server.layer))

      expect(server.bodies).toHaveLength(2)
      expect(server.bodies[0]).toMatchObject({ store: false, generation_config: { max_output_tokens: 66000 } })
      expect(server.bodies[1]).toEqual({ ...server.bodies[0], continuation_token: "next-hop" })
      expect(result.text).toBe("One, two, three.")
      expect(result.reasoning).toBe("Plan.")
      expect(result.events.find((event) => event.type === "reasoning-end")).toMatchObject({
        native: { google: { interactionSignature: "signed-thought" } },
      })
      expect(result.toolCalls).toMatchObject([
        {
          id: "call_1",
          input: { count: 3 },
          native: { google: { interactionSignature: "signed-tool" } },
        },
      ])
      expect(result.events.filter((event) => event.type === "finish")).toHaveLength(1)
      expect(result.finish).toEqual({ reason: "tool-calls", raw: "completed" })
      expect(result.events.find((event) => event.type === "finish")).toMatchObject({
        native: { google: { interactionId: "final-hop" } },
      })
      expect(result.usage).toMatchObject({
        inputTokens: 10,
        nonCachedInputTokens: 7,
        cacheReadInputTokens: 3,
        outputTokens: 13,
        reasoningTokens: 6,
        totalTokens: 23,
        native: {
          google: {
            total_input_tokens: 27,
            total_cached_tokens: 13,
            total_output_tokens: 7,
            total_thought_tokens: 6,
            total_tokens: 40,
            requests: 2,
          },
        },
      })
    }),
  )

  it.effect("resumes a broken connection at a checkpoint with no later output", () =>
    Effect.gen(function* () {
      const frames = sseEvents(
        startText(0),
        text(0, "One"),
        checkpoint("resume", { total_input_tokens: 10, total_output_tokens: 1 }),
        { event_type: "step.stop", index: 0 },
      )
      const server = scripted(
        disconnect(frames, "connection reset"),
        sseEvents(
          startText(0),
          text(0, ", two."),
          completed({ usage: { total_input_tokens: 11, total_output_tokens: 2 } }),
        ),
      )
      const result = yield* generateResponse(request).pipe(Effect.provide(server.layer))

      expect(server.bodies).toHaveLength(2)
      expect(server.bodies[1]).toEqual({ ...server.bodies[0], continuation_token: "resume" })
      expect(result.text).toBe("One, two.")
      expect(result.usage).toMatchObject({ inputTokens: 10, outputTokens: 3 })
    }),
  )

  it.effect("does not replay visible output emitted after a checkpoint", () =>
    Effect.gen(function* () {
      const server = scripted(
        sseEvents(startText(0), text(0, "One"), checkpoint("stale"), text(0, ", two"), checkpoint("stale")),
      )
      const error = yield* ai.generate(request).pipe(Effect.provide(server.layer), Effect.flip)

      expect(server.bodies).toHaveLength(1)
      expect(error.partial?.text).toBe("One, two")
      expect(error.reason).toMatchObject({ _tag: "Provider", problem: "incomplete-stream" })
      expect(error.isRetryable).toBe(true)
    }),
  )

  it.effect("does not resume a tool call whose arguments or completion can be replayed", () =>
    Effect.gen(function* () {
      const server = scripted(
        sseEvents(
          {
            event_type: "step.start",
            index: 0,
            step: { type: "function_call", id: "call_1", name: "lookup", arguments: {} },
          },
          checkpoint("stale"),
          { event_type: "step.delta", index: 0, delta: { type: "arguments_delta", arguments: "{}" } },
        ),
      )
      const error = yield* ai.generate(request).pipe(Effect.provide(server.layer), Effect.flip)

      expect(server.bodies).toHaveLength(1)
      expect(error.reason).toMatchObject({ _tag: "Provider", problem: "incomplete-stream" })
    }),
  )

  it.effect("continues from a status update owned by a stored interaction", () =>
    Effect.gen(function* () {
      const server = scripted(
        sseEvents(
          { ...checkpoint("stored-token"), interaction_id: "hop-owner", status: "requires_continuation" },
          completed({ status: "requires_continuation" }),
        ),
        sseEvents(completed()),
      )
      yield* ai.generate({ ...request, native: { store: true } }).pipe(Effect.provide(server.layer))

      expect(server.bodies).toHaveLength(2)
      expect(server.bodies[1]).not.toHaveProperty("input")
      expect(server.bodies[1]).toMatchObject({
        store: true,
        continuation_token: "stored-token",
        previous_interaction_id: "hop-owner",
      })
    }),
  )

  it.effect("cancels a continued response without reconnecting from its checkpoint", () =>
    Effect.gen(function* () {
      const checkpointRead = yield* Deferred.make<void>()
      const server = scripted(
        sseEvents(completed({ status: "requires_continuation", continuation_token: "next-hop" })),
        new ReadableStream({
          start(controller) {
            controller.enqueue(new TextEncoder().encode(sseEvents(checkpoint("resume"))))
          },
        }),
      )
      const fiber = yield* ai.stream({ ...request, includeRaw: true }).pipe(
        Stream.tap((event) =>
          event.type === "raw" && JSON.stringify(event.data).includes('"continuation_token":"resume"')
            ? Deferred.succeed(checkpointRead, undefined)
            : Effect.void,
        ),
        Stream.runDrain,
        Effect.provide(server.layer),
        Effect.forkChild({ startImmediately: true }),
      )
      yield* Deferred.await(checkpointRead)
      yield* Fiber.interrupt(fiber)

      expect(server.bodies).toHaveLength(2)
    }),
  )

  it.effect("stops when a completed hop returns its own start token", () =>
    Effect.gen(function* () {
      const server = scripted(continueWith("repeat"), continueWith("repeat"), sseEvents(completed()))
      const error = yield* ai.generate(request).pipe(Effect.provide(server.layer), Effect.flip)

      expect(server.bodies.map((body) => body.continuation_token)).toEqual([undefined, "repeat"])
      expect(error.reason).toMatchObject({ _tag: "Provider", problem: "incomplete-stream" })
    }),
  )

  it.effect("reconnects three times without progress and surfaces the last disconnect", () =>
    Effect.gen(function* () {
      const empty = sseEvents()
      const server = scripted(
        continueWith("repeat"),
        disconnect(empty, "first connection reset"),
        empty,
        disconnect(empty, "last connection reset"),
        empty,
        sseEvents(completed()),
      )
      const error = yield* ai.generate(request).pipe(Effect.provide(server.layer), Effect.flip)

      expect(server.bodies.map((body) => body.continuation_token)).toEqual([
        undefined,
        "repeat",
        "repeat",
        "repeat",
        "repeat",
      ])
      expect(error.reason).toMatchObject({
        _tag: "Provider",
        problem: "incomplete-stream",
        message: expect.stringContaining("last connection reset"),
      })
      expect(error.isRetryable).toBe(true)
    }),
  )

  it.effect("resets the reconnect budget after a new checkpoint", () =>
    Effect.gen(function* () {
      const empty = sseEvents()
      const server = scripted(
        continueWith("first"),
        empty,
        empty,
        empty,
        sseEvents(checkpoint("new")),
        empty,
        empty,
        empty,
        sseEvents(completed()),
      )
      const result = yield* generateResponse(request).pipe(Effect.provide(server.layer))

      expect(server.bodies.map((body) => body.continuation_token)).toEqual([
        undefined,
        "first",
        "first",
        "first",
        "first",
        "new",
        "new",
        "new",
        "new",
      ])
      expect(result.finish.reason).toBe("stop")
    }),
  )

  it.effect("does not resume when a continuation request gets an HTTP error", () =>
    Effect.gen(function* () {
      const server = scripted(
        continueWith("next-hop"),
        Response.json({ error: { message: "Too many requests" } }, { status: 429 }),
        sseEvents(completed()),
      )
      const error = yield* ai.generate(request).pipe(Effect.provide(server.layer), Effect.flip)

      expect(server.bodies.map((body) => body.continuation_token)).toEqual([undefined, "next-hop"])
      expect(error.reason).toMatchObject({ _tag: "RateLimit", http: { status: 429 } })
      expect(error.isRetryable).toBe(true)
    }),
  )

  it.effect("encodes Google hosted tools and rejects unknown native tools", () =>
    Effect.gen(function* () {
      const prepared = yield* compileRequest(
        ai.request({
          model,
          prompt: "Hi",
          tools: [read, Google.googleSearch(), Google.urlContext(), Google.codeExecution()],
        }),
      )
      expect(prepared.body.tools).toEqual([
        fn(read),
        { type: "google_search" },
        { type: "url_context" },
        { type: "code_execution" },
      ])

      const typed = yield* compileRequest(
        ai.request({
          model,
          prompt: "Hi",
          tools: [Google.googleSearch({ searchTypes: ["web_search", "enterprise_web_search"] })],
        }),
      )
      expect(typed.body.tools).toEqual([
        { type: "google_search", search_types: ["web_search", "enterprise_web_search"] },
      ])

      const unknown = ToolDefinition.make({
        name: "file_search",
        description: "Unknown.",
        inputSchema: { type: "object" },
        native: { google: { type: "file_search" } },
      })
      const error = yield* compileRequest(ai.request({ model, prompt: "Hi", tools: [unknown] })).pipe(Effect.flip)
      expect(error.reason._tag).toBe("InvalidRequest")
    }),
  )

  it.effect("decodes and replays hosted tool steps and maps grounding_tool_count", () =>
    Effect.gen(function* () {
      const body = sseEvents(
        {
          event_type: "step.start",
          index: 0,
          step: { type: "google_search_call", id: "s1", search_type: "web_search" },
        },
        {
          event_type: "step.delta",
          index: 0,
          delta: { type: "google_search_call", arguments: { queries: ["bun"] }, signature: "sig_sc" },
        },
        { event_type: "step.stop", index: 0 },
        { event_type: "step.start", index: 1, step: { type: "google_search_result", call_id: "s1" } },
        {
          event_type: "step.delta",
          index: 1,
          delta: { type: "google_search_result", result: [{ search_suggestions: "ok" }], signature: "sig_sr" },
        },
        { event_type: "step.stop", index: 1 },
        { event_type: "step.start", index: 2, step: { type: "url_context_call", id: "u1" } },
        {
          event_type: "step.delta",
          index: 2,
          delta: { type: "url_context_call", arguments: { urls: ["https://example.com"] } },
        },
        { event_type: "step.stop", index: 2 },
        { event_type: "step.start", index: 3, step: { type: "url_context_result", call_id: "u1" } },
        {
          event_type: "step.delta",
          index: 3,
          delta: {
            type: "url_context_result",
            is_error: true,
            result: [{ url: "https://example.com", status: "error" }],
          },
        },
        { event_type: "step.stop", index: 3 },
        { event_type: "step.start", index: 4, step: { type: "code_execution_call", id: "c1" } },
        {
          event_type: "step.delta",
          index: 4,
          delta: { type: "code_execution_call", arguments: { language: "python", code: "print(4)" } },
        },
        { event_type: "step.stop", index: 4 },
        { event_type: "step.start", index: 5, step: { type: "code_execution_result", call_id: "c1" } },
        { event_type: "step.delta", index: 5, delta: { type: "code_execution_result", result: "4\n" } },
        { event_type: "step.stop", index: 5 },
        { event_type: "step.start", index: 6, step: { type: "model_output" } },
        { event_type: "step.delta", index: 6, delta: { type: "text", text: "Done." } },
        { event_type: "step.stop", index: 6 },
        {
          event_type: "interaction.completed",
          interaction: {
            id: "int_1",
            status: "completed",
            usage: {
              total_input_tokens: 10,
              total_output_tokens: 5,
              total_tokens: 15,
              grounding_tool_count: [{ type: "google_search", count: 2 }],
            },
          },
        },
      )
      const response = yield* ai
        .generate(
          ai.request({
            model,
            prompt: "Go",
            tools: [Google.googleSearch(), Google.urlContext(), Google.codeExecution()],
          }),
        )
        .pipe(Effect.provide(fixedResponse(body)))

      expect(response.finish.reason).toBe("stop")
      expect(response.usage?.webSearches).toBe(2)
      expect(response.message.content.filter((p) => p.type === "tool-call" || p.type === "tool-result")).toHaveLength(6)

      const replay = yield* compileRequest(
        ai.request({
          model,
          messages: [Message.user("Go"), response.message, Message.user("Again")],
        }),
      )
      expect(replay.body.input).toEqual([
        ui("Go"),
        {
          type: "google_search_call",
          id: "s1",
          arguments: { queries: ["bun"] },
          search_type: "web_search",
          signature: "sig_sc",
        },
        {
          type: "google_search_result",
          call_id: "s1",
          result: [{ search_suggestions: "ok" }],
          signature: "sig_sr",
        },
        { type: "url_context_call", id: "u1", arguments: { urls: ["https://example.com"] } },
        {
          type: "url_context_result",
          call_id: "u1",
          result: [{ url: "https://example.com", status: "error" }],
          is_error: true,
        },
        { type: "code_execution_call", id: "c1", arguments: { language: "python", code: "print(4)" } },
        { type: "code_execution_result", call_id: "c1", result: "4\n" },
        mo("Done."),
        ui("Again"),
      ])
    }),
  )
})
