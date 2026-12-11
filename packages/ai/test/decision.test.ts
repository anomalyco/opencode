import { describe, expect } from "bun:test"
import { Effect, Layer } from "effect"
import { HttpClientRequest } from "effect/http"
import { AI, ai, Media, Usage } from "../src/effect.js"
import { Baseten } from "../src/providers/baseten.js"
import { CloudflareWorkersAI } from "../src/providers/cloudflare-workers-ai.js"
import { Google } from "../src/providers/google.js"
import { OpenAI } from "../src/providers/openai.js"
import { OpenCode } from "../src/providers/opencode.js"
import { OpenRouter } from "../src/providers/openrouter.js"
import { TypeSafeAI } from "../src/providers/typesafe-ai.js"
import { VercelAIGateway } from "../src/providers/vercel-ai-gateway.js"
import { it } from "./lib/effect.js"
import { dynamicResponse, json, type Handler } from "./lib/http.js"

const client = (handler: Handler) => AI.layer.pipe(Layer.provide(dynamicResponse(handler)))
const offline = client(() => Effect.die("an invalid decision request reached the network"))

const png = Media.bytes(new Uint8Array([1, 2, 3]), "image/png")

const questions = [
  {
    name: "department",
    type: "choice",
    instructions: "Which team should handle this?",
    choices: [{ value: "billing", description: "Payments and refunds" }, { value: "technical" }],
  },
  {
    name: "urgency",
    type: "score",
    instructions: "How urgent is this?",
    levels: [{ label: "Can wait" }, { label: "Needs attention", description: "Same day" }, { label: "Blocking" }],
  },
  { name: "refund", type: "predicate", instructions: "Is the customer asking for a refund?" },
] as const

const defect = {
  name: "defect",
  type: "predicate",
  instructions: "Is the customer reporting a product defect?",
  criteria: {
    true: "The product itself is broken or faulty.",
    false: "Preference, sizing, shipping, or pricing complaint.",
  },
} as const

const systemOneAnswers = {
  department: { type: "choice", choice: "billing", probabilities: { technical: 0.1, billing: 0.9 }, confidence: 0.8 },
  urgency: {
    type: "score",
    score: 1.2,
    probabilities: { "2": 0.2, "0": 0, "1": 0.8 },
    legend: { "0": "Can wait", "1": "Needs attention: Same day", "2": "Blocking" },
    confidence: 0.6,
  },
  refund: { type: "noul", noul: 0.97 },
}

const expectedAnswers = [
  {
    name: "department",
    type: "choice",
    choice: "billing",
    probabilities: [
      { value: "billing", probability: 0.9 },
      { value: "technical", probability: 0.1 },
    ],
    confidence: 0.8,
  },
  {
    name: "urgency",
    type: "score",
    score: 1.2,
    probabilities: [
      { value: 0, label: "Can wait", probability: 0 },
      { value: 1, label: "Needs attention", probability: 0.8 },
      { value: 2, label: "Blocking", probability: 0.2 },
    ],
    confidence: 0.6,
  },
  { name: "refund", type: "predicate", probability: 0.97 },
]

describe("Decision", () => {
  it.effect("decides through System One with TypeSafe image assets", () =>
    Effect.gen(function* () {
      const response = yield* ai.decision.generate({
        model: TypeSafeAI.typesafeAI({
          apiKey: "test",
          baseURL: "https://typesafe.test/v1/",
          headers: { "x-default": "yes" },
          body: { deployment: "test" },
        }).decision("jev-latest", { api: "system-one" }),
        input: [
          { type: "text", text: "Ticket:" },
          { type: "json", value: { ticket: "Please refund the duplicate charge." } },
          { type: "media", media: png },
        ],
        questions,
        native: { trace: { enabled: true } },
        http: { headers: { "x-request": "yes" }, body: { request_metadata: "value" }, query: { trace: "1" } },
      })

      expect(response.answers).toEqual(expectedAnswers)
      expect(response.usage?.totalTokens).toBe(36)
      expect(response.native).toEqual({
        typesafe: { model: "jev-1.14.0", usage: { input_tokens: 30, output_tokens: 6 } },
      })
    }).pipe(
      Effect.provide(
        client((input) =>
          Effect.gen(function* () {
            const request = yield* HttpClientRequest.toWeb(input.request).pipe(Effect.orDie)
            expect(request.url).toBe("https://typesafe.test/v1/systemone?trace=1")
            expect(request.headers.get("authorization")).toBe("Bearer test")
            expect(request.headers.get("x-default")).toBe("yes")
            expect(request.headers.get("x-request")).toBe("yes")
            expect(request.headers.get("typesafe-danger-zone-images")).toBe("true")
            expect(JSON.parse(input.text)).toEqual({
              deployment: "test",
              request_metadata: "value",
              trace: { enabled: true },
              model: "jev-latest",
              state: ["Ticket:", { ticket: "Please refund the duplicate charge." }, "<image-1>"],
              assets: { "<image-1>": { type: "image", format: "png", data_base64: "AQID" } },
              questions: {
                department: {
                  type: "choice",
                  instructions: "Which team should handle this?",
                  criteria: { billing: "Payments and refunds", technical: "" },
                },
                urgency: {
                  type: "score",
                  instructions: "How urgent is this?",
                  criteria: ["Can wait", "Needs attention: Same day", "Blocking"],
                },
                refund: { type: "noul", instructions: "Is the customer asking for a refund?" },
              },
            })
            return json(input, {
              model: "jev-1.14.0",
              answers: systemOneAnswers,
              usage: { input_tokens: 30, output_tokens: 6 },
            })
          }),
        ),
      ),
    ),
  )

  it.effect("sends a lone input object as the System One state and maps boolean choices back", () =>
    ai.decision
      .generate({
        model: OpenCode.opencode({ apiKey: "opencode-key", baseURL: "https://opencode.test/v1" }).decision("jev-1.13", {
          api: "system-one",
        }),
        input: { ticket: "hello" },
        questions: [
          {
            name: "greeting",
            type: "choice",
            instructions: "Is this a greeting?",
            choices: [{ value: true }, { value: false }],
          },
        ],
      })
      .pipe(
        Effect.tap((response) =>
          Effect.sync(() => {
            const answer = response.answers[0]
            if (answer.type !== "choice") throw new Error("expected a choice answer")
            expect(answer.choice).toBe(true)
            expect(answer.probabilities).toEqual([
              { value: true, probability: 0.99 },
              { value: false, probability: 0.01 },
            ])
            expect(response.usage).toEqual(
              new Usage({
                inputTokens: 10,
                outputTokens: 2,
                totalTokens: 12,
                cost: { usd: 0.0004, source: "provider" },
              }),
            )
            expect(response.native).toEqual({
              opencode: { model: "jev-1.13.0", usage: { input_tokens: 10, output_tokens: 2, cost: 0.0004 } },
            })
          }),
        ),
        Effect.provide(
          client((input) => {
            expect(input.request.url).toBe("https://opencode.test/v1/systemone")
            expect(input.request.headers.authorization).toBe("Bearer opencode-key")
            expect(input.request.headers["typesafe-danger-zone-images"]).toBe("true")
            expect(JSON.parse(input.text)).toEqual({
              model: "jev-1.13",
              state: { ticket: "hello" },
              questions: {
                greeting: {
                  type: "choice",
                  instructions: "Is this a greeting?",
                  criteria: { true: "", false: "" },
                },
              },
            })
            return Effect.succeed(
              json(input, {
                model: "jev-1.13.0",
                answers: {
                  greeting: {
                    type: "choice",
                    choice: "true",
                    probabilities: { false: 0.01, true: 0.99 },
                    confidence: 1,
                  },
                },
                usage: { input_tokens: 10, output_tokens: 2, cost: 0.0004 },
              }),
            )
          }),
        ),
      ),
  )

  it.effect("rejects a choice with both a boolean and a string of the same text for System One", () =>
    Effect.gen(function* () {
      const error = yield* ai.decision
        .generate({
          model: TypeSafeAI.typesafeAI().decision("jev-latest", { api: "system-one" }),
          input: { ticket: "hello" },
          questions: [
            { name: "ok", type: "choice", instructions: "OK?", choices: [{ value: true }, { value: "true" }] },
          ],
        })
        .pipe(Effect.flip)
      expect(error.reason._tag).toBe("InvalidRequest")
      expect(error.message).toContain("ok")
    }).pipe(Effect.provide(offline)),
  )

  it.effect("places media in the OpenRouter state and downloads URL media first", () =>
    ai.decision
      .generate({
        model: OpenRouter.openrouter({ apiKey: "openrouter-key", baseURL: "https://openrouter.test/api/v1" }).decision(
          "cloudflare/clef-omni",
          { api: "system-one" },
        ),
        input: [
          { type: "text", text: "Before:" },
          { type: "media", media: Media.url("https://assets.test/before.png", { mediaType: "image/png" }) },
          { type: "media", media: Media.base64("AAAA", "audio/wav") },
        ],
        questions: [{ name: "red", type: "predicate", instructions: "Is the image mostly red?" }],
        native: { user: "user-1", session_id: "session-1" },
      })
      .pipe(
        Effect.tap((response) =>
          Effect.sync(() => {
            expect(response.answers).toEqual([{ name: "red", type: "predicate", probability: 0.98 }])
            expect(response.native?.openrouter).toEqual({
              model: "cloudflare/clef-omni-20261001",
              responseId: "gen-1",
              provider: "Cloudflare",
            })
          }),
        ),
        Effect.provide(
          client((input) => {
            if (input.request.method === "GET") {
              expect(input.request.url).toBe("https://assets.test/before.png")
              return Effect.succeed(
                input.respond(new Uint8Array([1, 2, 3]), { headers: { "content-type": "image/png" } }),
              )
            }
            expect(input.request.url).toBe("https://openrouter.test/api/v1/systemone")
            expect(JSON.parse(input.text)).toEqual({
              model: "cloudflare/clef-omni",
              user: "user-1",
              session_id: "session-1",
              state: [
                "Before:",
                { type: "image_url", image_url: { url: "data:image/png;base64,AQID" } },
                { type: "input_audio", input_audio: { data: "AAAA", format: "wav" } },
              ],
              questions: { red: { type: "noul", instructions: "Is the image mostly red?" } },
            })
            return Effect.succeed(
              json(input, {
                id: "gen-1",
                model: "cloudflare/clef-omni-20261001",
                provider: "Cloudflare",
                answers: { red: { type: "noul", noul: 0.98 } },
              }),
            )
          }),
        ),
      ),
  )

  it.effect("sends PDFs as file parts and audio by its OpenRouter format name in the OpenRouter state", () =>
    ai.decision
      .generate({
        model: OpenRouter.openrouter({ apiKey: "openrouter-key", baseURL: "https://openrouter.test/api/v1" }).decision(
          "google/gemini-decision-1",
          { api: "system-one" },
        ),
        input: [
          { type: "media", media: Media.base64("JVBE", "application/pdf"), filename: "invoice.pdf" },
          { type: "media", media: Media.base64("AAAA", "audio/x-wav") },
        ],
        questions: [{ name: "refund", type: "predicate", instructions: "Is this a refund request?" }],
      })
      .pipe(
        Effect.provide(
          client((input) => {
            expect(JSON.parse(input.text).state).toEqual([
              { type: "file", file: { file_data: "data:application/pdf;base64,JVBE", filename: "invoice.pdf" } },
              { type: "input_audio", input_audio: { data: "AAAA", format: "wav" } },
            ])
            return Effect.succeed(
              json(input, { model: "google/gemini-decision-1", answers: { refund: { type: "noul", noul: 0.9 } } }),
            )
          }),
        ),
      ),
  )

  it.effect("returns a System One host's refusals as per-question errors", () =>
    ai.decision
      .generate({
        model: OpenRouter.openrouter({ apiKey: "openrouter-key", baseURL: "https://openrouter.test/api/v1" }).decision(
          "openai/gpt-6-luna-decisions",
          { api: "system-one" },
        ),
        input: [{ type: "text", text: "hello" }],
        questions: [
          { name: "greeting", type: "predicate", instructions: "Is this a greeting?" },
          { name: "unsafe", type: "predicate", instructions: "Something the model declines" },
        ],
      })
      .pipe(
        Effect.tap((response) =>
          Effect.sync(() =>
            expect(response.answers).toEqual([
              { name: "greeting", type: "predicate", probability: 0.99 },
              { name: "unsafe", type: "error", reason: "refusal" },
            ]),
          ),
        ),
        Effect.provide(
          client((input) =>
            Effect.succeed(
              json(input, {
                model: "openai/gpt-6-luna-decisions",
                answers: { greeting: { type: "noul", noul: 0.99 }, unsafe: { type: "refusal" } },
              }),
            ),
          ),
        ),
      ),
  )

  it.effect("puts media in a user message inside the Baseten state", () =>
    ai.decision
      .generate({
        model: Baseten.baseten({ apiKey: "baseten-key" }).decision("decision-models/baseten-mammoth-27b-latest", {
          api: "baseten-system-one",
        }),
        input: [
          { type: "text", text: "Photo:" },
          { type: "media", media: png },
          { type: "json", value: { source: "upload" } },
        ],
        questions: [{ name: "red", type: "predicate", instructions: "Is the photo mostly red?" }],
      })
      .pipe(
        Effect.tap((response) =>
          Effect.sync(() => expect(response.answers).toEqual([{ name: "red", type: "predicate", probability: 0.99 }])),
        ),
        Effect.provide(
          client((input) => {
            expect(input.request.url).toBe("https://inference.baseten.co/v1/systemone")
            expect(JSON.parse(input.text)).toEqual({
              model: "decision-models/baseten-mammoth-27b-latest",
              state: {
                messages: [
                  {
                    role: "user",
                    content: [
                      { type: "text", text: "Photo:" },
                      { type: "image_url", image_url: { url: "data:image/png;base64,AQID" } },
                      { type: "text", text: '{"source":"upload"}' },
                    ],
                  },
                ],
              },
              questions: { red: { type: "noul", instructions: "Is the photo mostly red?" } },
            })
            return Effect.succeed(json(input, { model: "mammoth", answers: { red: { type: "noul", noul: 0.99 } } }))
          }),
        ),
      ),
  )

  it.effect("decides through OpenAI Decisions", () =>
    ai.decision
      .generate({
        model: OpenAI.openai({
          apiKey: "openai-key",
          baseURL: "https://openai.test/v1",
          queryParams: { api: "v1" },
        }).decision("gpt-6-luna", { api: "openai-decisions" }),
        input: [
          { type: "text", text: "Ticket:" },
          { type: "json", value: { ticket: "Please refund the duplicate charge." } },
          { type: "json", value: 42 },
          { type: "media", media: png },
          { type: "media", media: Media.url("https://assets.test/receipt.jpg", { mediaType: "image/jpeg" }) },
        ],
        questions,
        native: { safetyIdentifier: "user-1", promptCacheKey: "support-v1" },
      })
      .pipe(
        Effect.tap((response) =>
          Effect.sync(() => {
            expect(response.answers).toEqual(expectedAnswers)
            expect(response.usage?.inputTokens).toBe(40)
            expect(response.native).toEqual({
              openai: { model: "gpt-6-luna", usage: { input_tokens: 40, output_tokens: 0, total_tokens: 40 } },
            })
          }),
        ),
        Effect.provide(
          client((input) => {
            expect(input.request.url).toBe("https://openai.test/v1/decisions?api=v1")
            expect(input.request.headers.authorization).toBe("Bearer openai-key")
            expect(JSON.parse(input.text)).toEqual({
              safety_identifier: "user-1",
              prompt_cache_key: "support-v1",
              model: "gpt-6-luna",
              input: [
                {
                  role: "user",
                  content: [
                    { type: "input_text", text: "Ticket:" },
                    { type: "input_json", data: { ticket: "Please refund the duplicate charge." } },
                    { type: "input_text", text: "42" },
                    { type: "input_image", image_url: "data:image/png;base64,AQID" },
                    { type: "input_image", image_url: "https://assets.test/receipt.jpg" },
                  ],
                },
              ],
              questions: [
                {
                  name: "department",
                  type: "choice",
                  instructions: "Which team should handle this?",
                  choices: [
                    { value: "billing", description: "Payments and refunds" },
                    { value: "technical", description: "" },
                  ],
                },
                {
                  name: "urgency",
                  type: "score",
                  instructions: "How urgent is this?",
                  levels: [
                    { label: "Can wait" },
                    { label: "Needs attention", description: "Same day" },
                    { label: "Blocking" },
                  ],
                },
                { name: "refund", type: "predicate", instructions: "Is the customer asking for a refund?" },
              ],
            })
            // Answers come back out of order; the protocol restores question order by name.
            return Effect.succeed(
              json(input, {
                model: "gpt-6-luna",
                answers: [
                  { type: "predicate", name: "refund", probability: 0.97 },
                  {
                    type: "choice",
                    name: "department",
                    choice: "billing",
                    probabilities: [
                      { value: "billing", probability: 0.9 },
                      { value: "technical", probability: 0.1 },
                    ],
                    confidence: 0.8,
                  },
                  {
                    type: "score",
                    name: "urgency",
                    score: 1.2,
                    probabilities: [
                      { value: 0, label: "Can wait", probability: 0 },
                      { value: 1, label: "Needs attention", probability: 0.8 },
                      { value: 2, label: "Blocking", probability: 0.2 },
                    ],
                    confidence: 0.6,
                  },
                ],
                usage: { input_tokens: 40, output_tokens: 0, total_tokens: 40 },
              }),
            )
          }),
        ),
      ),
  )

  it.effect("returns OpenAI refusals as per-question errors", () =>
    ai.decision
      .generate({
        model: OpenAI.openai({ apiKey: "openai-key" }).decision("gpt-6-luna", { api: "openai-decisions" }),
        input: [{ type: "text", text: "hello" }],
        questions: [
          { name: "greeting", type: "predicate", instructions: "Is this a greeting?" },
          { name: "unsafe", type: "predicate", instructions: "Something the model declines" },
          { name: "explained", type: "predicate", instructions: "Something the model declines with a reason" },
        ],
      })
      .pipe(
        Effect.tap((response) =>
          Effect.sync(() =>
            expect(response.answers).toEqual([
              { name: "greeting", type: "predicate", probability: 0.99 },
              { name: "unsafe", type: "error", reason: "refusal" },
              { name: "explained", type: "error", reason: "refusal", message: "I can't help with that." },
            ]),
          ),
        ),
        Effect.provide(
          client((input) =>
            Effect.succeed(
              json(input, {
                model: "gpt-6-luna",
                answers: [
                  { type: "predicate", name: "greeting", probability: 0.99 },
                  { type: "refusal", name: "unsafe" },
                  { type: "refusal", name: "explained", message: "I can't help with that." },
                ],
              }),
            ),
          ),
        ),
      ),
  )

  it.effect("rejects audio for OpenAI Decisions before network I/O", () =>
    Effect.gen(function* () {
      const error = yield* ai.decision
        .generate({
          model: OpenAI.openai({ apiKey: "openai-key" }).decision("gpt-6-luna", { api: "openai-decisions" }),
          input: [{ type: "media", media: Media.base64("AAAA", "audio/wav") }],
          questions: [{ name: "speech", type: "predicate", instructions: "Is someone speaking?" }],
        })
        .pipe(Effect.flip)
      expect(error.reason._tag).toBe("Unsupported")
      expect(error.message).toContain("audio")
    }).pipe(Effect.provide(offline)),
  )

  it.effect("decides through Google Decisions with every media kind", () =>
    ai.decision
      .generate({
        model: Google.google({
          apiKey: "google-key",
          baseURL: "https://google.test/v1beta",
        }).decision("gemini-decision-1", { api: "google-decisions" }),
        input: [
          { type: "text", text: "Ticket:" },
          { type: "json", value: { ticket: "Please refund the duplicate charge." } },
          { type: "media", media: png },
          { type: "media", media: Media.base64("AAAA", "audio/wav") },
          { type: "media", media: Media.url("https://assets.test/clip.mp4", { mediaType: "video/mp4" }) },
          { type: "media", media: Media.base64("JVBERi0=", "application/pdf") },
          { type: "media", media: Media.ref("google", "https://google.test/v1beta/files/abc", "image/png") },
        ],
        questions: [
          ...questions.slice(0, 2),
          { ...questions[2], criteria: { true: "They want money back.", false: "Anything else." } },
        ],
        native: { mediaResolution: "low", labels: { team: "support" } },
      })
      .pipe(
        Effect.tap((response) =>
          Effect.sync(() => {
            expect(response.answers).toEqual(expectedAnswers)
            expect(response.usage).toEqual(new Usage({ inputTokens: 147, outputTokens: 0, totalTokens: 147 }))
            expect(response.native?.google?.usage).toEqual({
              total_input_tokens: 147,
              input_tokens_by_modality: [{ modality: "text", tokens: 147 }],
              total_output_tokens: 0,
              total_tokens: 147,
            })
          }),
        ),
        Effect.provide(
          client((input) => {
            expect(input.request.url).toBe("https://google.test/v1beta/decisions")
            expect(input.request.headers["x-goog-api-key"]).toBe("google-key")
            expect(JSON.parse(input.text)).toEqual({
              labels: { team: "support" },
              model: "gemini-decision-1",
              input: [
                { type: "text", text: "Ticket:" },
                { type: "text", text: '\n{"ticket":"Please refund the duplicate charge."}' },
                { type: "image", mime_type: "image/png", resolution: "low", data: "AQID" },
                { type: "audio", mime_type: "audio/wav", data: "AAAA" },
                { type: "video", mime_type: "video/mp4", resolution: "low", uri: "https://assets.test/clip.mp4" },
                { type: "document", mime_type: "application/pdf", data: "JVBERi0=" },
                {
                  type: "image",
                  mime_type: "image/png",
                  resolution: "low",
                  uri: "https://google.test/v1beta/files/abc",
                },
              ],
              questions: {
                department: {
                  type: "choice",
                  instructions: "Which team should handle this?",
                  criteria: { billing: "Payments and refunds", technical: "" },
                },
                urgency: {
                  type: "score",
                  instructions: "How urgent is this?",
                  criteria: ["Can wait", "Needs attention: Same day", "Blocking"],
                },
                refund: {
                  type: "noul",
                  instructions: "Is the customer asking for a refund?",
                  criteria: { true_description: "They want money back.", false_description: "Anything else." },
                },
              },
            })
            return Effect.succeed(
              json(input, {
                answers: { ...systemOneAnswers, refund: { type: "noul", noul: 0.97, confidence: 0.97 } },
                usage: {
                  total_input_tokens: 147,
                  input_tokens_by_modality: [{ modality: "text", tokens: 147 }],
                  total_output_tokens: 0,
                  total_tokens: 147,
                },
              }),
            )
          }),
        ),
      ),
  )

  // A downloaded Omni result keeps its credentials, and Google reads its own Files API URI with the request's key.
  const files = "https://generativelanguage.googleapis.com/v1beta/files/out:download?alt=media"
  it.effect("sends an ultra_high resolution to Google Decisions images but not video", () =>
    ai.decision
      .generate({
        model: Google.google({ apiKey: "google-key" }).decision("gemini-decision-1", { api: "google-decisions" }),
        input: [
          { type: "media", media: png },
          { type: "media", media: Media.url("https://assets.test/clip.mp4", { mediaType: "video/mp4" }) },
          {
            type: "media",
            media: Media.url(files, { mediaType: "video/mp4", headers: { "x-goog-api-key": "google-key" } }),
          },
        ],
        questions: [{ name: "match", type: "predicate", instructions: "Does the clip match the image?" }],
        native: { mediaResolution: "ultra_high" },
      })
      .pipe(
        Effect.provide(
          client((input) => {
            expect(JSON.parse(input.text).input).toEqual([
              { type: "image", mime_type: "image/png", resolution: "ultra_high", data: "AQID" },
              { type: "video", mime_type: "video/mp4", uri: "https://assets.test/clip.mp4" },
              { type: "video", mime_type: "video/mp4", uri: files },
            ])
            return Effect.succeed(json(input, { answers: { match: { type: "noul", noul: 0.5, confidence: 0.5 } } }))
          }),
        ),
      ),
  )

  it.effect("reports Google Decisions safety blocks as content policy errors", () =>
    Effect.gen(function* () {
      const error = yield* ai.decision
        .generate({
          model: Google.google({ apiKey: "google-key" }).decision("gemini-decision-1", { api: "google-decisions" }),
          input: [{ type: "text", text: "blocked" }],
          questions: [{ name: "safe", type: "predicate", instructions: "Is this safe?" }],
        })
        .pipe(Effect.flip)
      expect(error.reason._tag).toBe("ContentFilter")
    }).pipe(
      Effect.provide(
        client((input) =>
          Effect.succeed(
            json(
              input,
              {
                error: {
                  code: "safety",
                  message:
                    "Request blocked due to safety violations (harmful content). Please modify your input and retry.",
                },
              },
              { status: 400 },
            ),
          ),
        ),
      ),
    ),
  )

  it.effect("rejects media Google Decisions can't read before network I/O", () =>
    Effect.gen(function* () {
      const model = Google.google({ apiKey: "google-key" }).decision("gemini-decision-1", { api: "google-decisions" })
      const question = [{ name: "readable", type: "predicate", instructions: "Is it readable?" }] as const
      const csv = yield* ai.decision
        .generate({ model, input: [{ type: "media", media: Media.base64("YSxi", "text/csv") }], questions: question })
        .pipe(Effect.flip)
      expect(csv.reason._tag).toBe("Unsupported")
      const files = yield* ai.decision
        .generate({
          model,
          input: [{ type: "media", media: Media.ref("openai", "file-abc", "image/png") }],
          questions: question,
        })
        .pipe(Effect.flip)
      expect(files.reason._tag).toBe("InvalidRequest")
      const http = yield* ai.decision
        .generate({
          model,
          input: [{ type: "media", media: Media.url("http://assets.test/a.png", { mediaType: "image/png" }) }],
          questions: question,
        })
        .pipe(Effect.flip)
      expect(http.reason._tag).toBe("InvalidRequest")
    }).pipe(Effect.provide(offline)),
  )

  it.effect("decides through Vercel AI Gateway's OpenAI Decisions endpoint", () =>
    ai.decision
      .generate({
        model: VercelAIGateway.vercelAIGateway({ apiKey: "gateway-key", baseURL: "https://gateway.test/v1/" }).decision(
          "typesafe-ai/jev",
          { api: "openai-decisions" },
        ),
        input: [{ type: "text", text: "refund" }],
        questions: [{ name: "refund", type: "predicate", instructions: "Is a refund requested?" }],
      })
      .pipe(
        Effect.tap((response) =>
          Effect.sync(() => {
            expect(response.answers).toEqual([{ name: "refund", type: "predicate", probability: 0.98 }])
            expect(response.native).toEqual({
              "vercel-ai-gateway": { model: "typesafe-ai/jev", usage: { input_tokens: 10, output_tokens: 0 } },
            })
          }),
        ),
        Effect.provide(
          client((input) => {
            expect(input.request.url).toBe("https://gateway.test/v1/decisions")
            expect(input.request.headers.authorization).toBe("Bearer gateway-key")
            expect(JSON.parse(input.text)).toEqual({
              model: "typesafe-ai/jev",
              input: [{ role: "user", content: [{ type: "input_text", text: "refund" }] }],
              questions: [{ name: "refund", type: "predicate", instructions: "Is a refund requested?" }],
            })
            return Effect.succeed(
              json(input, {
                model: "typesafe-ai/jev",
                answers: [{ type: "predicate", name: "refund", probability: 0.98 }],
                usage: { input_tokens: 10, output_tokens: 0 },
              }),
            )
          }),
        ),
      ),
  )

  it.effect("sends predicate criteria as System One criteria", () =>
    ai.decision
      .generate({
        model: TypeSafeAI.typesafeAI({ apiKey: "test" }).decision("jev-latest", { api: "system-one" }),
        input: [{ type: "text", text: "I returned the sweater because I prefer green." }],
        questions: [defect],
      })
      .pipe(
        Effect.tap((response) =>
          Effect.sync(() =>
            expect(response.answers).toEqual([{ name: "defect", type: "predicate", probability: 0.03 }]),
          ),
        ),
        Effect.provide(
          client((input) => {
            expect(JSON.parse(input.text).questions).toEqual({
              defect: {
                type: "noul",
                instructions: "Is the customer reporting a product defect?",
                criteria: {
                  true: "The product itself is broken or faulty.",
                  false: "Preference, sizing, shipping, or pricing complaint.",
                },
              },
            })
            return Effect.succeed(
              json(input, { model: "jev-latest", answers: { defect: { type: "noul", noul: 0.03 } } }),
            )
          }),
        ),
      ),
  )

  it.effect("appends predicate criteria to OpenAI Decisions instructions", () =>
    ai.decision
      .generate({
        model: OpenAI.openai({ apiKey: "openai-key" }).decision("gpt-6-luna", { api: "openai-decisions" }),
        input: [{ type: "text", text: "I returned the sweater because I prefer green." }],
        questions: [defect, { ...defect, name: "only_true", criteria: { true: "The product is broken." } }],
      })
      .pipe(
        Effect.provide(
          client((input) => {
            expect(JSON.parse(input.text).questions).toEqual([
              {
                name: "defect",
                type: "predicate",
                instructions:
                  "Is the customer reporting a product defect?\n\nTrue means: The product itself is broken or faulty.\nFalse means: Preference, sizing, shipping, or pricing complaint.",
              },
              {
                name: "only_true",
                type: "predicate",
                instructions: "Is the customer reporting a product defect?\n\nTrue means: The product is broken.",
              },
            ])
            return Effect.succeed(
              json(input, {
                model: "gpt-6-luna",
                answers: [
                  { type: "predicate", name: "defect", probability: 0.03 },
                  { type: "predicate", name: "only_true", probability: 0.04 },
                ],
              }),
            )
          }),
        ),
      ),
  )

  it.effect("puts media in Clef's top-level lists on Cloudflare Run", () =>
    ai.decision
      .generate({
        model: CloudflareWorkersAI.cloudflareWorkersAI({
          accountId: "test-account",
          apiKey: "cloudflare-key",
        }).decision("@cf/cloudflare/clef-omni", { api: "cloudflare-run-decisions" }),
        input: [
          { type: "text", text: "Compare:" },
          { type: "media", media: png },
          { type: "media", media: Media.base64("AAAA", "audio/wav") },
        ],
        questions: [{ name: "red", type: "predicate", instructions: "Is the image mostly red?" }],
      })
      .pipe(
        Effect.tap((response) =>
          Effect.sync(() => {
            expect(response.answers).toEqual([{ name: "red", type: "predicate", probability: 0.9 }])
            expect(response.native).toEqual({ "cloudflare-workers-ai": { model: "clef-omni" } })
          }),
        ),
        Effect.provide(
          client((input) => {
            expect(input.request.url).toBe("https://api.cloudflare.com/client/v4/accounts/test-account/ai/run")
            expect(JSON.parse(input.text)).toEqual({
              model: "@cf/cloudflare/clef-omni",
              input: {
                state: "Compare:",
                images: ["data:image/png;base64,AQID"],
                audio: ["data:audio/wav;base64,AAAA"],
                questions: { red: { type: "noul", instructions: "Is the image mostly red?" } },
              },
            })
            return Effect.succeed(
              json(input, { result: { model: "clef-omni", answers: { red: { type: "noul", noul: 0.9 } } } }),
            )
          }),
        ),
      ),
  )

  it.effect("surfaces Cloudflare Run errors", () =>
    ai.decision
      .generate({
        model: CloudflareWorkersAI.cloudflareWorkersAI({
          accountId: "test-account",
          apiKey: "cloudflare-key",
        }).decision("@cf/cloudflare/clef", { api: "cloudflare-run-decisions" }),
        input: [{ type: "text", text: "refund" }],
        questions: [{ name: "refund", type: "predicate", instructions: "Is a refund requested?" }],
      })
      .pipe(
        Effect.flip,
        Effect.tap((error) =>
          Effect.sync(() => {
            expect(error.reason._tag).toBe("InvalidRequest")
            expect(error.message).toContain("At least one question is required")
          }),
        ),
        Effect.provide(
          client((input) =>
            Effect.succeed(
              json(
                input,
                {
                  errors: [
                    {
                      message:
                        "Model execution failed (User Input Error): Validation error at questions: At least one question is required",
                      code: 7003,
                    },
                  ],
                  success: false,
                  result: {},
                  messages: [],
                },
                { status: 400 },
              ),
            ),
          ),
        ),
      ),
  )

  it.effect("fails the call when an answer picks an option that wasn't offered", () =>
    ai.decision
      .generate({
        model: OpenAI.openai({ apiKey: "openai-key" }).decision("gpt-6-luna", { api: "openai-decisions" }),
        input: [{ type: "text", text: "refund" }],
        questions: [{ name: "tone", type: "choice", instructions: "Tone?", choices: [{ value: "calm" }] }],
      })
      .pipe(
        Effect.flip,
        Effect.tap((error) => Effect.sync(() => expect(error.reason._tag).toBe("InvalidOutput"))),
        Effect.provide(
          client((input) =>
            Effect.succeed(
              json(input, {
                model: "gpt-6-luna",
                answers: [
                  {
                    type: "choice",
                    name: "tone",
                    choice: "angry",
                    probabilities: [{ value: "angry", probability: 1 }],
                    confidence: 1,
                  },
                ],
              }),
            ),
          ),
        ),
      ),
  )

  it.effect("fails the call when System One leaves a question unanswered", () =>
    ai.decision
      .generate({
        model: TypeSafeAI.typesafeAI({ apiKey: "test" }).decision("jev-latest", { api: "system-one" }),
        input: [{ type: "text", text: "refund" }],
        questions: [
          { name: "refund", type: "predicate", instructions: "Refund?" },
          { name: "angry", type: "predicate", instructions: "Angry?" },
        ],
      })
      .pipe(
        Effect.flip,
        Effect.tap((error) => Effect.sync(() => expect(error.reason._tag).toBe("InvalidOutput"))),
        Effect.provide(
          client((input) =>
            Effect.succeed(json(input, { model: "jev-1.14.0", answers: { refund: { type: "noul", noul: 0.9 } } })),
          ),
        ),
      ),
  )

  it.effect("rejects duplicate question names before network I/O", () =>
    Effect.gen(function* () {
      const error = yield* ai.decision
        .generate({
          model: TypeSafeAI.typesafeAI().decision("jev-latest", { api: "system-one" }),
          input: [{ type: "text", text: "hello" }],
          questions: [
            { name: "same", type: "predicate", instructions: "One?" },
            { name: "same", type: "predicate", instructions: "Two?" },
          ],
        })
        .pipe(Effect.flip)
      expect(error.reason._tag).toBe("InvalidRequest")
    }).pipe(Effect.provide(offline)),
  )
})
