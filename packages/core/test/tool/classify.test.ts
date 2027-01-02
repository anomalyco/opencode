import { describe, expect } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Generate } from "@opencode/core/generate"
import { Location } from "@opencode/core/location"
import { Model } from "@opencode/core/model"
import { Permission } from "@opencode/core/permission"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { Provider } from "@opencode/core/provider"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { Tool } from "@opencode/core/tool"
import { ClassifyTool } from "@opencode/core/tool/plugin/classify"
import { Document, Event, Info } from "@opencode/schema/config"
import { ConfigExperimental } from "@opencode/schema/config/experimental"
import type { DecisionRequest, DecisionResult } from "@opencode/schema/generate"
import { Money } from "@opencode/schema/money"
import { Effect, Layer, Schedule, Schema, Stream } from "effect"
import { testEffect } from "../lib/effect"
import { permissionLayer } from "../lib/permission"
import { executeTool, toolIdentity } from "../lib/tool"
import { makePluginTestLayer } from "../plugin/fixture"

const PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg=="
const PDF = Buffer.from("%PDF-1.4\n1 0 obj\n<<>>\nendobj\n%%EOF\n")
const WAV = Buffer.from("RIFF\x24\x00\x00\x00WAVEfmt \x10\x00\x00\x00")
const MP4 = Buffer.from([0, 0, 0, 0x18, 0x66, 0x74, 0x79, 0x70, 0x69, 0x73, 0x6f, 0x6d, 0, 0, 0, 0])

const defaultResult = (input: DecisionRequest): DecisionResult => ({
  answers: input.questions.map((question) =>
    question.type === "choice"
      ? {
          type: "choice" as const,
          name: question.name,
          choice: question.choices[0]!.value,
          probabilities: [{ value: question.choices[0]!.value, probability: 1 }],
          confidence: 1,
        }
      : { type: "predicate" as const, name: question.name, probability: 0.9 },
  ),
})

const fixture = {
  requests: [] as DecisionRequest[],
  assertions: [] as Permission.AssertInput[],
  respond: defaultResult as (input: DecisionRequest) => DecisionResult,
  deny: undefined as string | undefined,
}

const it = testEffect(
  makePluginTestLayer(
    permissionLayer({
      assert: (input) =>
        Effect.sync(() => void fixture.assertions.push(input)).pipe(
          Effect.andThen(
            fixture.deny === input.action
              ? Effect.fail(
                  new Permission.BlockedError({ rules: [], permission: input.action, resources: input.resources }),
                )
              : Effect.void,
          ),
        ),
    }),
    Layer.succeed(
      Generate.Service,
      Generate.Service.of({
        text: () => Effect.succeed(""),
        speech: () => Effect.die("unused"),
        image: () => Effect.die("unused"),
        decisions: (input) =>
          Effect.sync(() => {
            fixture.requests.push(input)
            return fixture.respond(input)
          }),
        transcription: () => Effect.die("unused"),
        video: {
          start: () => Effect.die("unused"),
          status: () => Effect.die("unused"),
          result: () => Effect.die("unused"),
          cancel: () => Effect.die("unused"),
        },
      }),
    ),
  ),
)

const decisionModel = (providerID: string, id: string, update: (model: Model.MutableInfo) => void = () => {}) =>
  Effect.gen(function* () {
    const catalog = yield* Provider.Service
    yield* catalog.transform((editor) =>
      editor.models.update(Provider.ID.make(providerID), Model.ID.make(id), (model) => {
        model.type = "decision"
        model.capabilities.input = ["text"]
        update(model)
      }),
    )
  })

const configure = (classify: ConfigExperimental.Info["classify"]) =>
  Effect.gen(function* () {
    const config = yield* Config.Test
    yield* config.setEntries([
      new Document({
        type: "document",
        info: new Info({ experimental: new ConfigExperimental.Info({ classify }) }),
      }),
    ])
    const bus = yield* Bus.Service
    yield* bus.publish(Event.Updated, {})
  })

const configuredModel = (providerID: string, model: string) => ({
  providerID: Provider.ID.make(providerID),
  model: Model.ID.make(model),
})

const setup = (providerID = "test") =>
  Effect.gen(function* () {
    fixture.requests.length = 0
    fixture.assertions.length = 0
    fixture.respond = defaultResult
    fixture.deny = undefined
    const plugins = yield* Plugin.Service
    const sessions = yield* Session.Service
    const location = yield* Location.Service
    const host = yield* PluginHost.make(plugins, "test")
    yield* ClassifyTool.Plugin.effect(host)
    const session = yield* sessions.create({
      location: Location.Ref.make({ directory: location.directory }),
      model: Model.Ref.make({ providerID: Provider.ID.make(providerID), id: Model.ID.make("chat") }),
    })
    const registry = yield* Tool.Service
    const run = (input: Record<string, unknown>) =>
      executeTool(registry, {
        sessionID: session.id,
        ...toolIdentity,
        call: { type: "tool-call", id: `call-${JSON.stringify(input)}`, name: ClassifyTool.name, input },
      })
    const usage: SessionEvent.UsageRecorded["data"][] = []
    const bus = yield* Bus.Service
    yield* bus.subscribe(SessionEvent.UsageRecorded).pipe(
      Stream.runForEach((event) =>
        Effect.sync(() => {
          if (event.data.sessionID === session.id) usage.push(event.data)
        }),
      ),
      Effect.forkScoped({ startImmediately: true }),
    )
    const waitUsage = (count: number) =>
      Effect.sync(() => usage.length).pipe(
        Effect.repeat({ until: (length) => length >= count, schedule: Schedule.spaced("5 millis") }),
        Effect.timeout("10 seconds"),
        Effect.as(usage),
      )
    return { session, run, usage, waitUsage, directory: location.directory }
  })

const registered = Tool.Service.use((registry) => registry.list()).pipe(
  Effect.map((tools) =>
    tools.some(
      (tool) =>
        tool.id === ClassifyTool.name &&
        tool.name === ClassifyTool.name &&
        typeof tool.options?.codemode === "object" &&
        tool.options.codemode.pinned === true &&
        tool.options.codemode.idempotent === true,
    ),
  ),
)

const until = (expected: boolean) =>
  registered.pipe(
    Effect.repeat({ until: (value) => value === expected, schedule: Schedule.spaced("5 millis") }),
    Effect.timeout("10 seconds"),
  )

const text = (result: { readonly content?: ReadonlyArray<Tool.Content> }) =>
  result.content?.[0]?.type === "text" ? result.content[0].text : undefined

describe("classify", () => {
  it.live("registers pinned and idempotent only while a decision model is available", () =>
    Effect.gen(function* () {
      yield* setup()
      expect(yield* registered).toBe(false)
      yield* decisionModel("test", "judge")
      expect(yield* until(true)).toBe(true)
      const catalog = yield* Provider.Service
      yield* catalog.transform((editor) => editor.models.remove(Provider.ID.make("test"), Model.ID.make("judge")))
      expect(yield* until(false)).toBe(false)
    }),
  )

  it.live("is on by default and hidden when experimental.classify is false", () =>
    Effect.gen(function* () {
      const parsed = Schema.decodeUnknownSync(ConfigExperimental.Info)({
        classify: { model: "typesafe/jev-1.16.0" },
      })
      expect(parsed.classify).toEqual({
        model: { providerID: Provider.ID.make("typesafe"), model: Model.ID.make("jev-1.16.0") },
      })

      yield* decisionModel("test", "judge")
      yield* setup()
      expect(yield* until(true)).toBe(true)
      yield* configure(false)
      expect(yield* until(false)).toBe(false)
      yield* configure(true)
      expect(yield* until(true)).toBe(true)
      yield* configure(false)
      expect(yield* until(false)).toBe(false)
      yield* configure({})
      expect(yield* until(true)).toBe(true)
    }),
  )

  it.live("uses experimental.classify.model by default and emits a fallback note when unavailable or lacking modality input", () =>
    Effect.gen(function* () {
      yield* decisionModel("test", "vision", (model) => {
        model.capabilities.input = ["text", "image"]
      })
      yield* decisionModel("other", "text-only", (model) => {
        model.capabilities.input = ["text"]
      })
      yield* decisionModel("google", "gemini-decision", (model) => {
        model.capabilities.input = ["text", "image", "pdf"]
      })
      yield* configure({ model: configuredModel("other", "text-only") })
      const { run, directory } = yield* setup()
      yield* Effect.promise(() =>
        Promise.all([
          fs.writeFile(path.join(directory, "photo.png"), Buffer.from(PNG, "base64")),
          fs.writeFile(path.join(directory, "doc.pdf"), PDF),
        ]),
      )

      const question = { type: "predicate", name: "ok", instructions: "The input looks valid." }

      // Configured default beats the session provider; explicit model beats both.
      const configured = yield* run({ input: "hello", questions: [question] })
      expect(configured.status).toBe("completed")
      expect(configured.metadata).toEqual({ model: "other/text-only" })
      expect(text(configured)).toBe("ok: true 0.9")

      const explicit = yield* run({ input: "hello", questions: [question], model: "test/vision" })
      expect(explicit.status).toBe("completed")
      expect(explicit.metadata).toEqual({ model: "test/vision" })

      // Configured model without image input falls back to an image-capable decision model with a note.
      const fallbackImage = yield* run({ files: ["photo.png"], questions: [question] })
      expect(fallbackImage.status).toBe("completed")
      expect(fallbackImage.output).toEqual({ ok: { type: "predicate", probability: 0.9 } })
      expect(fallbackImage.metadata).toEqual({
        model: "test/vision",
        note: "other/text-only doesn't accept input images; used test/vision.",
      })
      expect(text(fallbackImage)).toBe("ok: true 0.9\nNote: other/text-only doesn't accept input images; used test/vision.")

      // Configured model without pdf input names the missing modality instead of saying "input images".
      const fallbackPdf = yield* run({ files: ["doc.pdf"], questions: [question] })
      expect(fallbackPdf.status).toBe("completed")
      expect(fallbackPdf.metadata).toEqual({
        model: "google/gemini-decision",
        note: "other/text-only doesn't accept pdf input; used google/gemini-decision.",
      })
      expect(text(fallbackPdf)).toBe(
        "ok: true 0.9\nNote: other/text-only doesn't accept pdf input; used google/gemini-decision.",
      )

      // Configured model missing from the catalog falls back with a note.
      yield* configure({ model: configuredModel("gone", "model") })
      const fallbackMissing = yield* run({ input: "hello", questions: [question] })
      expect(fallbackMissing.status).toBe("completed")
      expect(fallbackMissing.metadata).toEqual({
        model: "test/vision",
        note: "gone/model isn't available; used test/vision.",
      })
      expect(text(fallbackMissing)).toBe("ok: true 0.9\nNote: gone/model isn't available; used test/vision.")
    }),
  )

  it.live("loads media files via FileAccess.authorizeRead, detects MIME types, and converts them to base64", () =>
    Effect.gen(function* () {
      yield* decisionModel("test", "multimodal", (model) => {
        model.capabilities.input = ["text", "image", "pdf", "audio", "video"]
      })
      const { run, directory, session } = yield* setup()
      yield* Effect.promise(() =>
        Promise.all([
          fs.writeFile(path.join(directory, "img.png"), Buffer.from(PNG, "base64")),
          fs.writeFile(path.join(directory, "doc.pdf"), PDF),
          fs.writeFile(path.join(directory, "clip.wav"), WAV),
          fs.writeFile(path.join(directory, "movie.mp4"), MP4),
        ]),
      )

      const question = { type: "predicate", name: "relevant", instructions: "The media is relevant." }
      const result = yield* run({
        input: "Inspect these attachments",
        files: ["img.png", "doc.pdf", "clip.wav", "movie.mp4"],
        questions: [question],
      })
      expect(result.status).toBe("completed")
      expect(fixture.requests).toEqual([
        {
          model: Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("multimodal") }),
          input: [
            { type: "text", text: "Inspect these attachments" },
            { type: "file", data: PNG, mime: "image/png", name: "img.png" },
            { type: "file", data: PDF.toString("base64"), mime: "application/pdf", name: "doc.pdf" },
            { type: "file", data: WAV.toString("base64"), mime: "audio/wav", name: "clip.wav" },
            { type: "file", data: MP4.toString("base64"), mime: "video/mp4", name: "movie.mp4" },
          ],
          questions: [question],
        },
      ])
      expect(fixture.assertions.map((item) => [item.action, item.resources])).toEqual([
        ["read", ["img.png"]],
        ["read", ["doc.pdf"]],
        ["read", ["clip.wav"]],
        ["read", ["movie.mp4"]],
      ])
      expect(fixture.assertions[0]?.sessionID).toBe(session.id)

      // Read permission denial blocks file access cleanly without calling generate.decisions.
      fixture.requests.length = 0
      fixture.deny = "read"
      const denied = yield* run({ files: ["img.png"], questions: [question] })
      expect(denied.status).toBe("error")
      expect(fixture.requests).toEqual([])
    }),
  )

  it.live("fails cleanly on missing, oversized, or unsupported-modality files", () =>
    Effect.gen(function* () {
      yield* decisionModel("test", "vision", (model) => {
        model.capabilities.input = ["text", "image"]
      })
      yield* decisionModel("other", "text-only", (model) => {
        model.capabilities.input = ["text"]
      })
      yield* decisionModel("google", "gemini-decision", (model) => {
        model.capabilities.input = ["text", "image", "pdf"]
      })
      const { run, directory } = yield* setup()
      const oversized = path.join(directory, "huge.png")
      yield* Effect.promise(async () => {
        await fs.writeFile(path.join(directory, "img.png"), Buffer.from(PNG, "base64"))
        await fs.writeFile(path.join(directory, "doc.pdf"), PDF)
        const handle = await fs.open(oversized, "w")
        try {
          await handle.truncate(ClassifyTool.MAX_INPUT_BYTES + 1)
        } finally {
          await handle.close()
        }
      })

      const question = { type: "predicate", name: "ok", instructions: "Valid." }

      const missing = yield* run({ files: ["missing.png"], questions: [question] })
      expect(missing).toMatchObject({ status: "error", error: { message: "File not found: missing.png" } })

      const huge = yield* run({ files: ["huge.png"], questions: [question] })
      expect(huge).toMatchObject({ status: "error", error: { message: "huge.png is larger than 20 MiB." } })

      // Explicit model lacking image input fails and names capable decision models.
      const explicitUnsupported = yield* run({
        files: ["img.png"],
        questions: [question],
        model: "other/text-only",
      })
      expect(explicitUnsupported).toMatchObject({
        status: "error",
        error: {
          message:
            'Model "other/text-only" does not accept image input. Decision models that do: test/vision, google/gemini-decision.',
        },
      })

      // When input.model is omitted, automatically picks the pdf-capable decision model instead of failing on test/vision.
      const autoSelectedPdf = yield* run({ files: ["doc.pdf"], questions: [question] })
      expect(autoSelectedPdf.status).toBe("completed")
      expect(autoSelectedPdf.metadata).toEqual({ model: "google/gemini-decision" })

      // Explicit model lacking pdf input fails and names the pdf-capable model.
      const explicitUnsupportedPdf = yield* run({
        files: ["doc.pdf"],
        questions: [question],
        model: "test/vision",
      })
      expect(explicitUnsupportedPdf).toMatchObject({
        status: "error",
        error: {
          message: 'Model "test/vision" does not accept pdf input. Decision models that do: google/gemini-decision.',
        },
      })

      // Explicit pdf-capable model succeeds.
      const explicitPdf = yield* run({
        files: ["doc.pdf"],
        questions: [question],
        model: "google/gemini-decision",
      })
      expect(explicitPdf.status).toBe("completed")
      expect(explicitPdf.metadata).toEqual({ model: "google/gemini-decision" })
      expect(fixture.requests).toHaveLength(2)
    }),
  )

  it.live("publishes SessionEvent.UsageRecorded with source generate, cost, and tokens", () =>
    Effect.gen(function* () {
      yield* decisionModel("test", "metered", (model) => {
        model.cost = [
          {
            input: Money.USDPerMillionTokens.make(2),
            output: Money.USDPerMillionTokens.make(0),
            cache: { read: Money.USDPerMillionTokens.zero, write: Money.USDPerMillionTokens.zero },
          },
        ]
      })
      yield* decisionModel("other", "free")
      const { run, session, waitUsage } = yield* setup()
      const question = { type: "predicate", name: "ok", instructions: "Valid." }

      // Call with neither cost nor tokens publishes nothing; subsequent metered calls serve as ordering barriers.
      fixture.respond = defaultResult
      const unmetered = yield* run({ input: "no usage", questions: [question] })
      expect(unmetered.status).toBe("completed")

      // Provider-reported cost and tokens are published verbatim.
      fixture.respond = (input) => ({
        ...defaultResult(input),
        cost: Money.USD.make(0.0012),
        tokens: { input: 420, output: 12 },
      })
      const reported = yield* run({ input: "reported", questions: [question] })
      expect(reported.status).toBe("completed")
      expect(reported.metadata).toEqual({
        model: "test/metered",
        cost: Money.USD.make(0.0012),
        tokens: { input: 420, output: 12 },
      })

      // Tokens without provider cost fall back to catalog cost (or zero when unpriced).
      fixture.respond = (input) => ({
        ...defaultResult(input),
        tokens: { input: 500_000, output: 0 },
      })
      yield* run({ input: "catalog-cost", questions: [question] })
      yield* run({ input: "zero-cost", questions: [question], model: "other/free" })

      const events = yield* waitUsage(3)
      expect(events).toEqual([
        {
          sessionID: session.id,
          source: "generate",
          cost: Money.USD.make(0.0012),
          tokens: { input: 420, output: 12, reasoning: 0, cache: { read: 0, write: 0 } },
        },
        {
          sessionID: session.id,
          source: "generate",
          cost: Money.USD.make(1),
          tokens: { input: 500_000, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
        },
        {
          sessionID: session.id,
          source: "generate",
          cost: Money.USD.zero,
          tokens: { input: 500_000, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
        },
      ])
    }),
  )

  it.live("formats structured output and text content cleanly for predicate, choice, score, and error answers", () =>
    Effect.gen(function* () {
      yield* decisionModel("test", "judge")
      const { run } = yield* setup()
      fixture.respond = () => ({
        answers: [
          { type: "predicate", name: "apology", probability: 0.916 },
          { type: "predicate", name: "spam", probability: 0.15 },
          {
            type: "choice",
            name: "area",
            choice: "payments",
            probabilities: [
              { value: "payments", probability: 0.65 },
              { value: "ui", probability: 0.25 },
              { value: "auth", probability: 0.05 },
            ],
            confidence: 0.65,
          },
          {
            type: "score",
            name: "tone",
            score: 1.2,
            probabilities: [
              { value: 0, label: "negative", probability: 0.08 },
              { value: 1, label: "neutral", probability: 0.72 },
              { value: 2, label: "positive", probability: 0.2 },
            ],
            confidence: 0.72,
          },
          { type: "error", name: "safety", reason: "refusal", message: "policy" },
          { type: "error", name: "timeout_q", reason: "timeout" },
        ],
      })

      const result = yield* run({
        input: "Thanks, I received my refund.",
        questions: [
          { type: "predicate", name: "apology", instructions: "Apologizes." },
          { type: "predicate", name: "spam", instructions: "Is spam." },
          {
            type: "choice",
            name: "area",
            instructions: "Product area.",
            choices: [{ value: "payments" }, { value: "ui" }, { value: "auth" }],
          },
          {
            type: "score",
            name: "tone",
            instructions: "Sentiment.",
            levels: [{ label: "negative" }, { label: "neutral" }, { label: "positive" }],
          },
          { type: "predicate", name: "safety", instructions: "Safe." },
          { type: "predicate", name: "timeout_q", instructions: "Fast." },
        ],
      })

      expect(result.status).toBe("completed")
      expect(result.output).toEqual({
        apology: { type: "predicate", probability: 0.916 },
        spam: { type: "predicate", probability: 0.15 },
        area: {
          type: "choice",
          choice: "payments",
          probabilities: [
            { value: "payments", probability: 0.65 },
            { value: "ui", probability: 0.25 },
            { value: "auth", probability: 0.05 },
          ],
          confidence: 0.65,
        },
        tone: {
          type: "score",
          score: 1.2,
          probabilities: [
            { value: 0, label: "negative", probability: 0.08 },
            { value: 1, label: "neutral", probability: 0.72 },
            { value: 2, label: "positive", probability: 0.2 },
          ],
          confidence: 0.72,
        },
        safety: { type: "error", reason: "refusal", message: "policy" },
        timeout_q: { type: "error", reason: "timeout" },
      })
      expect(text(result)).toBe(
        [
          "apology: true 0.92",
          "spam: false 0.85",
          "area: payments 0.65 (ui 0.25)",
          "tone: neutral 0.72 (positive 0.2)",
          "safety: error refusal: policy",
          "timeout_q: error timeout",
        ].join("\n"),
      )
    }),
  )
})
