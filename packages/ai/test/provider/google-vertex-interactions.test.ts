import { internal } from "../../src/api-internal.js"
import { describe, expect, test } from "bun:test"
import { Effect } from "effect"
import { HttpClientRequest } from "effect/http"
import { ai, Message, ToolCallPart } from "../../src/effect.js"
import { GoogleVertex } from "../../src/providers/google-vertex.js"
import { Auth } from "../../src/route/auth.js"
import { compileRequest } from "../../src/route/client.js"
import { Secret } from "../../src/secret.js"
import { it } from "../lib/effect.js"
import { dynamicResponse, fixedResponse } from "../lib/http.js"
import { sseEvents } from "../lib/sse.js"
import { generateResponse } from "../lib/response.js"
import { languageModel } from "../lib/model.js"

describe("Google Vertex Interactions", () => {
  it.effect("streams through the global project endpoint with OAuth and Vertex service tiers", () =>
    Effect.gen(function* () {
      const response = yield* generateResponse(
        ai.request({
          model: GoogleVertex.googleVertex({
            accessToken: "vertex-token",
            location: "global",
            project: "vertex-project",
          }).model("gemini-3.8-flash", { api: "interactions" }),
          system: "Be concise.",
          prompt: "Say hello.",
          native: { serviceTier: "flex", thinkingLevel: "low" },
        }),
      ).pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.gen(function* () {
              const request = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
              expect(request.url).toBe(
                "https://aiplatform.googleapis.com/v1beta1/projects/vertex-project/locations/global/interactions?alt=sse",
              )
              expect(request.method).toBe("POST")
              expect(request.headers.get("authorization")).toBe("Bearer vertex-token")
              expect(request.headers.has("x-goog-api-key")).toBe(false)
              expect(request.headers.get("x-vertex-ai-llm-shared-request-type")).toBe("flex")
              expect(yield* Effect.promise(() => request.json())).toMatchObject({
                model: "gemini-3.8-flash",
                input: [{ type: "user_input", content: [{ type: "text", text: "Say hello." }] }],
                system_instruction: "Be concise.",
                stream: true,
                store: false,
                service_tier: "flex",
                generation_config: { thinking_level: "low" },
              })
              return input.respond(
                sseEvents(
                  { event_type: "interaction.created", interaction: { id: "interaction_1" } },
                  { event_type: "interaction.status_update", interaction_id: "interaction_1", status: "in_progress" },
                  { event_type: "step.start", index: 0, step: { type: "model_output", content: [] } },
                  { event_type: "step.delta", index: 0, delta: { type: "text", text: "Hello." } },
                  { event_type: "step.stop", index: 0 },
                  {
                    event_type: "interaction.completed",
                    interaction: {
                      id: "interaction_1",
                      status: "completed",
                      usage: { total_input_tokens: 10, total_cached_tokens: 4, total_output_tokens: 2 },
                    },
                  },
                ) + "event: done\ndata: {}\n\n",
                { headers: { "content-type": "text/event-stream" } },
              )
            }),
          ),
        ),
      )

      expect(response.text).toBe("Hello.")
      expect(response.usage?.cacheReadInputTokens).toBe(4)
      expect(response.usage?.native).toEqual({
        vertex: { total_input_tokens: 10, total_cached_tokens: 4, total_output_tokens: 2 },
      })
      expect(response.events.at(-1)?.native).toEqual({ vertex: { interactionId: "interaction_1" } })
    }),
  )

  it.effect("uses the project-free Express endpoint with API-key auth", () =>
    Effect.gen(function* () {
      yield* ai
        .generate(
          ai.request({
            model: GoogleVertex.googleVertex({ apiKey: "vertex-key" }).model("gemini-3.8-flash", {
              api: "interactions",
            }),
            prompt: "Say hello.",
          }),
        )
        .pipe(
          Effect.provide(
            dynamicResponse((input) =>
              Effect.sync(() => {
                expect(input.request.url).toBe(
                  "https://aiplatform.googleapis.com/v1beta1/locations/global/interactions?alt=sse",
                )
                expect(input.request.headers["x-goog-api-key"]).toBe("vertex-key")
                expect(input.request.headers).not.toHaveProperty("authorization")
                expect(input.request.headers).not.toHaveProperty("x-vertex-ai-llm-shared-request-type")
                return input.respond(
                  sseEvents({ event_type: "interaction.completed", interaction: { status: "completed" } }),
                  { headers: { "content-type": "text/event-stream" } },
                )
              }),
            ),
          ),
        )
    }),
  )

  it.effect("resolves an auth override on every request and honors a custom base URL without a project", () =>
    Effect.gen(function* () {
      const tokens = ["first-token", "refreshed-token"]
      const base = GoogleVertex.googleVertex({
        baseURL: "https://vertex.test/v1beta1/locations/global",
      }).model("gemini-3.8-flash", { api: "interactions" })
      const model = languageModel({
        ...base,
        auth: undefined,
        api: base.api.with({
          auth: Auth.effect(Effect.sync(() => Secret.make(tokens.shift() ?? "unexpected-token"))).bearer(),
        }),
      })
      const headers: string[] = []
      yield* Effect.forEach(["First.", "Second."], (prompt) => ai.generate(ai.request({ model, prompt }))).pipe(
        Effect.provide(
          dynamicResponse((input) =>
            Effect.sync(() => {
              expect(input.request.url).toBe("https://vertex.test/v1beta1/locations/global/interactions?alt=sse")
              headers.push(input.request.headers.authorization)
              return input.respond(
                sseEvents({ event_type: "interaction.completed", interaction: { status: "completed" } }),
                { headers: { "content-type": "text/event-stream" } },
              )
            }),
          ),
        ),
      )
      expect(headers).toEqual(["Bearer first-token", "Bearer refreshed-token"])
    }),
  )

  test("uses the jurisdictional host and lazily configures ADC", () => {
    const model = GoogleVertex.googleVertex({ project: "vertex-project", location: "eu" }).model("gemini-3.8-flash", {
      api: "interactions",
    })
    expect(model.api.baseURL).toBe(
      "https://aiplatform.eu.rep.googleapis.com/v1beta1/projects/vertex-project/locations/eu",
    )
    expect(model.provider).toBe("google-vertex")
    expect(internal(model.api).protocol.id).toBe("google-interactions")
  })

  it.effect("rejects conflicting credentials", () =>
    Effect.sync(() => {
      const models = [
        () =>
          // @ts-expect-error Exercise invalid credentials from untyped callers.
          GoogleVertex.googleVertex({ apiKey: "key", accessToken: "token" }).model("gemini-3.8-flash", {
            api: "interactions",
          }),
        // @ts-expect-error Exercise invalid credentials from untyped callers.
        () => GoogleVertex.model("gemini-3.8-flash", { apiKey: "key", accessToken: "token" }),
      ]
      for (const model of models)
        expect(model).toThrow("Google Vertex apiKey cannot be combined with accessToken or auth")
    }),
  )

  it.effect("requires a project unless a custom base URL or API key is provided", () =>
    Effect.sync(() => {
      expect(() =>
        GoogleVertex.googleVertex({ project: "", accessToken: "token" }).model("gemini-3.8-flash", {
          api: "interactions",
        }),
      ).toThrow("Google Vertex requires a project when baseURL is not configured")
    }),
  )

  it.effect("ignores unknown stream events but rejects malformed known ones", () =>
    Effect.gen(function* () {
      const model = GoogleVertex.googleVertex({ apiKey: "vertex-key" }).model("gemini-3.8-flash", {
        api: "interactions",
      })
      const generate = (...events: ReadonlyArray<unknown>) =>
        ai.generate(ai.request({ model, prompt: "Hi" })).pipe(Effect.provide(fixedResponse(sseEvents(...events))))
      const response = yield* generate(
        { event_type: "step.start", index: 0, step: { type: "model_output" } },
        { event_type: "interaction.heartbeat" },
        { event_type: "step.delta", index: 0, delta: { type: "text", text: "OK" } },
        { event_type: "step.stop", index: 0 },
        { event_type: "interaction.completed", interaction: { status: "completed" } },
      )
      expect(Message.text(response.message)).toBe("OK")

      const error = yield* generate(
        { event_type: "step.delta", delta: { type: "text", text: "OK" } },
        { event_type: "interaction.completed", interaction: { status: "completed" } },
      ).pipe(Effect.flip)
      expect(error.reason._tag).toBe("InvalidOutput")
    }),
  )

  it.effect("classifies failed interactions by their reported errors", () =>
    Effect.gen(function* () {
      const model = GoogleVertex.googleVertex({ apiKey: "vertex-key" }).model("gemini-3.8-flash", {
        api: "interactions",
      })
      const cases = [
        {
          errors: [{ code: "permission_denied", message: "Access denied" }],
          tag: "Authentication",
          message: "Access denied",
        },
        {
          errors: [{ message: "Out of credits" }, { code: "insufficient_quota", message: "Add billing" }],
          tag: "QuotaExceeded",
          message: "Out of credits\nAdd billing",
        },
        { errors: [], tag: "Provider", message: "Google Interactions failed" },
      ]
      for (const item of cases) {
        const event = { event_type: "interaction.completed", interaction: { status: "failed", errors: item.errors } }
        const error = yield* ai
          .generate(ai.request({ model, prompt: "Hi" }))
          .pipe(Effect.provide(fixedResponse(sseEvents(event))), Effect.flip)
        expect([error.reason._tag, error.reason.message, error.reason.body]).toEqual([
          item.tag,
          item.message,
          JSON.stringify(event),
        ])
      }
    }),
  )

  it.effect("round-trips tool signatures under Vertex metadata without enabling storage", () =>
    Effect.gen(function* () {
      const model = GoogleVertex.googleVertex({
        accessToken: "vertex-token",
        project: "vertex-project",
      }).model("gemini-3.8-flash", { api: "interactions" })
      const response = yield* generateResponse(ai.request({ model, prompt: "Check the weather." })).pipe(
        Effect.provide(
          fixedResponse(
            sseEvents(
              {
                event_type: "step.start",
                index: 0,
                step: { type: "function_call", id: "call_1", name: "lookup", arguments: { city: "Paris" } },
              },
              { event_type: "step.delta", index: 0, delta: { type: "thought_signature", signature: "tool_sig" } },
              { event_type: "step.stop", index: 0 },
              { event_type: "interaction.completed", interaction: { id: "interaction_1", status: "requires_action" } },
            ),
          ),
        ),
      )
      const call = response.toolCalls[0]
      expect(call.native).toEqual({ vertex: { interactionSignature: "tool_sig" } })
      const prepared = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([ToolCallPart.make(call)]),
            Message.tool({ id: call.id, name: call.name, result: { weather: "sunny" } }),
          ],
        }),
      )
      expect(prepared.body).toMatchObject({
        store: false,
        input: [
          { type: "function_call", id: "call_1", name: "lookup", arguments: { city: "Paris" }, signature: "tool_sig" },
          { type: "function_result", call_id: "call_1", name: "lookup", result: { weather: "sunny" } },
        ],
      })
      expect(prepared.body.previous_interaction_id).toBeUndefined()

      const unsigned = yield* compileRequest(
        ai.request({
          model,
          messages: [
            Message.assistant([ToolCallPart.make({ id: "call_foreign", name: "lookup", input: { city: "Paris" } })]),
            Message.tool({ id: "call_foreign", name: "lookup", result: { weather: "sunny" } }),
            Message.assistant([
              ToolCallPart.make({
                id: "call_signed",
                name: "lookup",
                input: { city: "Lyon" },
                native: { vertex: { interactionSignature: "sig_1" } },
              }),
              ToolCallPart.make({ id: "call_sibling", name: "lookup", input: { city: "Nice" } }),
            ]),
            Message.tool({ id: "call_signed", name: "lookup", result: { weather: "cloudy" } }),
            Message.tool({ id: "call_sibling", name: "lookup", result: { weather: "warm" } }),
          ],
        }),
      )
      expect(unsigned.body.input).toEqual([
        {
          type: "function_call",
          id: "call_foreign",
          name: "lookup",
          arguments: { city: "Paris" },
          signature: "skip_thought_signature_validator",
        },
        { type: "function_result", call_id: "call_foreign", name: "lookup", result: { weather: "sunny" } },
        {
          type: "function_call",
          id: "call_signed",
          name: "lookup",
          arguments: { city: "Lyon" },
          signature: "sig_1",
        },
        { type: "function_call", id: "call_sibling", name: "lookup", arguments: { city: "Nice" } },
        { type: "function_result", call_id: "call_signed", name: "lookup", result: { weather: "cloudy" } },
        { type: "function_result", call_id: "call_sibling", name: "lookup", result: { weather: "warm" } },
      ])
    }),
  )

  it.effect("omits cache_control when cache is none on Vertex Interactions", () =>
    Effect.gen(function* () {
      const model = GoogleVertex.googleVertex({
        accessToken: "vertex-token",
        location: "global",
        project: "vertex-project",
      }).model("gemini-3.8-flash", { api: "interactions" })
      const prepared = yield* compileRequest(ai.request({ model, prompt: "Hi", cache: "none" }))

      expect(prepared.body).not.toHaveProperty("cache_control")
      expect(prepared.body.generation_config).not.toHaveProperty("cache_control")
    }),
  )
})
