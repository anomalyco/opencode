import { describe, expect, test } from "bun:test"
import fs from "fs/promises"
import path from "path"
import { CodeMode } from "@opencode/codemode"
import { Agent } from "@opencode/core/agent"
import { CodeModeExecution } from "@opencode/core/codemode/execution"
import { CodeModeGenerate } from "@opencode/core/codemode/generate"
import { Flag } from "@opencode/core/flag"
import { Generate } from "@opencode/core/generate"
import { Location } from "@opencode/core/location"
import { Model } from "@opencode/core/model"
import { Permission } from "@opencode/core/permission"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { Provider } from "@opencode/core/provider"
import { Session } from "@opencode/core/session"
import { ClassifyTool } from "@opencode/core/tool/plugin/classify"
import { ImageGenerateTool } from "@opencode/core/tool/plugin/image-generate"
import { TranscriptionPlugin } from "@opencode/core/tool/plugin/transcription"
import { VideoGenerateTool } from "@opencode/core/tool/plugin/video-generate"
import type { DecisionRequest, ImageRequest } from "@opencode/schema/generate"
import { CallID } from "@opencode/schema/tool"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { FileMutation } from "@opencode/core/file-mutation"
import { FileWrite } from "@opencode/core/file-write"
import { Formatter } from "@opencode/core/formatter"
import { InstructionBuiltIns } from "@opencode/core/instructions/builtins"
import { InstructionDiscovery } from "@opencode/core/instruction-discovery"
import { Instructions } from "@opencode/core/instructions/index"
import { Mcp } from "@opencode/core/mcp/index"
import { ReferenceInstructions } from "@opencode/core/reference/instructions"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionContext } from "@opencode/core/session/context"
import { SkillInstructions } from "@opencode/core/skill/instructions"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Effect, Fiber, Layer, Stream } from "effect"
import { advance } from "../lib/clock"
import { testEffect } from "../lib/effect"
import { readInitial, readUpdate } from "../lib/instructions"
import { permissionLayer } from "../lib/permission"
import { codeModeListings, noToolCalls, toolIdentity } from "../lib/tool"
import { makePluginTestLayer, PluginTestLayer } from "../plugin/fixture"

const catalog = (entries: Record<string, ReadonlyArray<string>>): CodeModeGenerate.Catalog =>
  Object.entries(entries).map(([capability, models]) => ({
    capability: capability as CodeModeGenerate.Capability,
    models: models.map((id) => ({ id })),
  }))

const full = catalog({
  image: ["studio/flash", "lumen/lumen-3"],
  video: ["studio/motion"],
  transcription: ["voxa/scribe"],
  classify: ["studio/judge"],
})

describe("generation DSL instructions", () => {
  test("introduces the DSL with one line per capability and its models", async () => {
    const initial = await Effect.runPromise(readInitial(CodeModeGenerate.instructions(full)))
    expect(initial.text).toBe(
      [
        "## Generation DSL",
        "",
        "A small built-in DSL of global functions in `execute` scripts, not `tools.*`. Each call resolves once its result is saved. Only generate when asked.",
        "- `await generate.image({ prompt, model?, path?, images?, aspect? })` → `{ path, model }`; `images`: paths to edit or reference",
        "- `await generate.video({ prompt, model?, path?, image?, duration?, aspect? })` → `{ path, model }`; `image`: first frame's path",
        "- `await generate.transcription({ audio, model?, path? })` → `{ text, model }`",
        '- `await classify(input, [{ name, type: "predicate" | "choice" | "score", instructions, choices?, levels? }], { model? })` → `{ [name]: { probability | choice | score } }`; `input`: text, `{ file: path }` or an array',
        "",
        "`generate.models(capability?)` gives each model's options. Omit `model` for the default, listed first:",
        "- image: studio/flash, lumen/lumen-3",
        "- video: studio/motion",
        "- transcription: voxa/scribe",
        "- classify: studio/judge",
      ].join("\n"),
    )
  })

  test("sends only what changed, and says when the DSL is gone", async () => {
    const update = (previous: CodeModeGenerate.Catalog, current: CodeModeGenerate.Catalog | undefined) =>
      Effect.runPromise(
        Effect.gen(function* () {
          const state = yield* readInitial(CodeModeGenerate.instructions(previous))
          return (yield* readUpdate(CodeModeGenerate.instructions(current), state)).text
        }),
      )
    const base = catalog({ image: ["studio/flash", "lumen/lumen-3"], video: ["studio/motion"] })

    expect(
      await update(base, catalog({ image: ["studio/flash", "lumen/lumen-3", "studio/pro"], video: ["studio/motion"] })),
    ).toBe("Generation DSL updated:\n`generate.image()` added model studio/pro.")
    expect(await update(base, catalog({ image: ["studio/flash"], video: ["studio/motion"] }))).toBe(
      "Generation DSL updated:\n`generate.image()` model lumen/lumen-3 was removed; don't use it.",
    )
    expect(
      await update(
        base,
        catalog({ image: ["studio/flash", "lumen/lumen-3"], video: ["studio/motion"], classify: ["studio/judge"] }),
      ),
    ).toBe(
      [
        "Generation DSL updated:",
        "`classify()` is now available:",
        '- `await classify(input, [{ name, type: "predicate" | "choice" | "score", instructions, choices?, levels? }], { model? })` → `{ [name]: { probability | choice | score } }`; `input`: text, `{ file: path }` or an array',
        "- classify: studio/judge",
      ].join("\n"),
    )
    expect(await update(base, catalog({ image: ["studio/flash", "lumen/lumen-3"] }))).toBe(
      "Generation DSL updated:\n`generate.video()` is no longer available; don't call it.",
    )
    expect(await update(base, undefined)).toBe(
      "The generation DSL is no longer available; don't call `generate.*` or `classify()`.",
    )
  })
})

const PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg=="
const MP4 = Uint8Array.from([0, 0, 0, 0x18, 0x66, 0x74, 0x79, 0x70, 0x69, 0x73, 0x6f, 0x6d, 0, 0, 0, 0])
const WAV = Buffer.from(
  "524946462400000057415645666d74201000000001000100401f0000803e0000020010006461746100000000",
  "hex",
)

const fixture = {
  images: [] as ImageRequest[],
  decisions: [] as DecisionRequest[],
  transcriptions: [] as Generate.TranscriptionInput[],
  videos: [] as Generate.VideoInput[],
  assertions: [] as Permission.AssertInput[],
}

const it = testEffect(
  makePluginTestLayer(
    permissionLayer({
      assert: (input) => Effect.sync(() => void fixture.assertions.push(input)),
      assertNotDenied: (input) => Effect.sync(() => void fixture.assertions.push(input)),
    }),
    Layer.succeed(
      Generate.Service,
      Generate.Service.of({
        text: () => Effect.succeed(""),
        image: (input) =>
          Effect.sync(() => {
            fixture.images.push(input)
            return { images: [{ type: "image" as const, data: PNG, mime: "image/png" }] }
          }),
        decisions: (input) =>
          Effect.sync(() => {
            fixture.decisions.push(input)
            return {
              answers: input.questions.map((question) =>
                question.type === "choice"
                  ? {
                      type: "choice" as const,
                      name: question.name,
                      choice: question.choices[0].value,
                      probabilities: [{ value: question.choices[0].value, probability: 0.9 }],
                      confidence: 0.9,
                    }
                  : { type: "predicate" as const, name: question.name, probability: 0.2 },
              ),
            }
          }),
        transcription: (input) =>
          Effect.sync(() => {
            fixture.transcriptions.push(input)
            return { text: "The beta ships on Thursday.", language: "en" }
          }),
        video: {
          start: (input) =>
            Effect.sync(() => {
              fixture.videos.push(input)
              return { id: "req_1" }
            }),
          status: () => Effect.succeed({ status: "completed" } as const),
          result: () => Effect.succeed([{ mime: "video/mp4", stream: Stream.make(MP4) }]),
          cancel: () => Effect.void,
        },
      }),
    ),
  ).pipe(Layer.provide(Layer.succeed(Flag.Overrides, "full_codemode,codemode_generate"))),
)

const runtime = CodeMode.make({ tools: {}, extensions: [CodeModeGenerate.extension] })

const setup = Effect.gen(function* () {
  fixture.images.length = 0
  fixture.decisions.length = 0
  fixture.transcriptions.length = 0
  fixture.videos.length = 0
  fixture.assertions.length = 0
  const providers = yield* Provider.Service
  yield* providers.transform((editor) => {
    for (const [id, type] of [
      ["painter", "image"],
      ["director", "video"],
      ["judge", "decision"],
      ["scribe", "transcription"],
    ] as const)
      editor.models.update(Provider.ID.make("test"), Model.ID.make(id), (model) => {
        model.type = type
        if (type === "video") model.capabilities.input = ["text", "image"]
      })
  })
  const plugins = yield* Plugin.Service
  const host = yield* PluginHost.make(plugins, "test")
  yield* ImageGenerateTool.Plugin.effect(host)
  yield* VideoGenerateTool.Plugin.effect(host)
  yield* ClassifyTool.Plugin.effect(host)
  yield* TranscriptionPlugin.Plugin.effect(host)
  const location = yield* Location.Service
  const sessions = yield* Session.Service
  const session = yield* sessions.create({
    location: Location.Ref.make({ directory: location.directory }),
    model: Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("chat") }),
  })
  const generators = yield* CodeModeGenerate.Service
  const execute = (code: string) =>
    runtime.execute(code).pipe(
      Effect.provideService(CodeModeGenerate.Service, generators),
      Effect.provideService(CodeModeExecution.Service, {
        sessionID: session.id,
        ...toolIdentity,
        id: CallID.make("call_generate"),
        progress: () => Effect.void,
        tool: noToolCalls,
        signal: new AbortController().signal,
      }),
    )
  const write = (file: string, bytes: Uint8Array) =>
    Effect.promise(() => fs.writeFile(path.join(location.directory, file), bytes))
  return { execute, write, directory: location.directory, session }
})

const value = (result: CodeMode.Result) => {
  if (!result.ok) throw new Error(result.error.message)
  return result.value
}

describe("generation DSL calls", () => {
  it.live("generate.image() saves the image and returns its path and model", () =>
    Effect.gen(function* () {
      const { execute, directory } = yield* setup
      const result = value(
        yield* execute('return await generate.image({ prompt: "a fox", path: "art/fox.png", aspect: "1:1" })'),
      )
      expect(result).toEqual({ path: path.join(directory, "art", "fox.png"), model: "test/painter" })
      expect(yield* Effect.promise(() => fs.readFile(path.join(directory, "art", "fox.png"), "base64"))).toBe(PNG)
      expect(fixture.images[0]).toMatchObject({ prompt: "a fox", aspect: "1:1", n: 1 })
      expect(fixture.assertions.map((item) => [item.action, item.resources])).toEqual([
        ["generate_image", ["test/painter"]],
        ["edit", ["art/fox.png"]],
        ["edit", ["art/fox.png"]],
      ])
    }),
  )

  it.effect("generate.video() starts from an image, waits for the video and returns its path", () =>
    Effect.gen(function* () {
      const { execute, write, directory } = yield* setup
      yield* write("hero.png", Buffer.from(PNG, "base64"))
      const fiber = yield* execute(
        'return await generate.video({ prompt: "steam rises", image: "hero.png", duration: 6, path: "hero.mp4" })',
      ).pipe(Effect.forkChild({ startImmediately: true }))
      yield* advance(() => fiber.pollUnsafe() !== undefined)
      expect(value(yield* Fiber.join(fiber))).toEqual({
        path: path.join(directory, "hero.mp4"),
        model: "test/director",
      })
      expect(new Uint8Array(yield* Effect.promise(() => fs.readFile(path.join(directory, "hero.mp4"))))).toEqual(MP4)
      expect(fixture.videos[0]).toMatchObject({ prompt: "steam rises", duration: 6 })
      expect(fixture.videos[0]?.start?.mediaType).toBe("image/png")
    }),
  )

  it.live("generate.transcription() returns the text and saves it when given a path", () =>
    Effect.gen(function* () {
      const { execute, write, directory } = yield* setup
      yield* write("meeting.wav", WAV)
      const result = value(
        yield* execute('return await generate.transcription({ audio: "meeting.wav", path: "meeting.txt" })'),
      )
      expect(result).toEqual({
        text: "The beta ships on Thursday.",
        model: "test/scribe",
        path: path.join(directory, "meeting.txt"),
        language: "en",
      })
      expect(yield* Effect.promise(() => fs.readFile(path.join(directory, "meeting.txt"), "utf8"))).toBe(
        "The beta ships on Thursday.",
      )
      expect(fixture.transcriptions[0]?.audio.mediaType).toBe("audio/wav")
    }),
  )

  it.live("classify() answers about text and files by question name", () =>
    Effect.gen(function* () {
      const { execute, write } = yield* setup
      yield* write("screen.png", Buffer.from(PNG, "base64"))
      const result = value(
        yield* execute(`return await classify([{ file: "screen.png" }, "a login form"], [
          { name: "login", type: "predicate", instructions: "This shows a login page." },
          { name: "kind", type: "choice", instructions: "What it shows.", choices: ["form", "chart"] },
        ])`),
      )
      expect(result).toEqual({
        login: { type: "predicate", probability: 0.2 },
        kind: {
          type: "choice",
          choice: "form",
          probabilities: [{ value: "form", probability: 0.9 }],
          confidence: 0.9,
        },
      })
      expect(fixture.decisions[0]?.model).toEqual(
        Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("judge") }),
      )
      expect(fixture.decisions[0]?.input.map((part) => (part.type === "file" ? part.mime : part.type))).toEqual([
        "image/png",
        "text",
      ])
    }),
  )

  it.live("generate.models() lists each capability's models, default first", () =>
    Effect.gen(function* () {
      const { execute } = yield* setup
      const result = value(yield* execute('return await generate.models("video")'))
      expect(result).toEqual([
        { id: "test/director", name: "director", accepts: ["image"], variants: [], default: true },
      ])
    }),
  )

  it.live("rejects options a capability doesn't take, naming the ones it does", () =>
    Effect.gen(function* () {
      const { execute } = yield* setup
      const result = yield* execute('return await generate.image({ prompt: "a fox", size: "big" })')
      expect(result.ok).toBe(false)
      if (result.ok) return
      expect(result.error.message).toContain("valid options: prompt, model, path, images, aspect")
    }),
  )
})

const emptyInstructions = () => Effect.succeed(Instructions.empty)
const contextLayer = (overrides: string) =>
  Layer.mergeAll(
    PluginTestLayer,
    AppNodeBuilder.build(LayerNode.group([SessionContext.node, FileMutation.node, FileWrite.node, Formatter.node]), [
      Location.node.replace(Location.boundNode({ directory: AbsolutePath.make("/project") })),
      Mcp.node.replace(
        Layer.mock(Mcp.Service, {
          awaitStartup: () => Effect.void,
          instructions: () => Effect.succeed([]),
          tools: () => Effect.succeed([]),
        }),
      ),
      InstructionBuiltIns.node.replace(Layer.mock(InstructionBuiltIns.Service, { load: emptyInstructions })),
      InstructionDiscovery.node.replace(
        Layer.mock(InstructionDiscovery.Service, {
          project: true,
          global: true,
          claude: true,
          load: emptyInstructions,
        }),
      ),
      SkillInstructions.node.replace(Layer.mock(SkillInstructions.Service, { load: emptyInstructions })),
      ReferenceInstructions.node.replace(Layer.mock(ReferenceInstructions.Service, { load: emptyInstructions })),
    ]),
  ).pipe(Layer.provide(Layer.succeed(Flag.Overrides, overrides)))

const selectSession = Effect.gen(function* () {
  const agents = yield* Agent.Service
  yield* agents.transform((editor) =>
    editor.update(Agent.defaultID, (agent) => {
      agent.mode = "primary"
    }),
  )
  const providers = yield* Provider.Service
  yield* providers.transform((editor) => {
    editor.update(Provider.ID.make("test"), (provider) => {
      provider.activation = "enabled"
    })
    editor.models.update(Provider.ID.make("test"), Model.ID.make("painter"), (model) => {
      model.type = "image"
    })
    editor.models.update(Provider.ID.make("test"), Model.ID.make("judge"), (model) => {
      model.type = "decision"
    })
  })
  const plugins = yield* Plugin.Service
  const host = yield* PluginHost.make(plugins, "test")
  yield* ImageGenerateTool.Plugin.effect(host)
  yield* ClassifyTool.Plugin.effect(host)
  const sessions = yield* Session.Service
  const context = yield* SessionContext.Service
  const session = yield* sessions.create({
    location: Location.Ref.make({ directory: AbsolutePath.make("/project") }),
    model: Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("chat") }),
  })
  const selected = yield* context.select(session.id)
  const script = (code: string) =>
    selected.tools
      .execute({
        sessionID: session.id,
        ...toolIdentity,
        call: { type: "tool-call", id: `call-${code.length}`, name: "execute", input: { code } },
      })
      .pipe(Effect.map((result) => result.content?.map((part) => (part.type === "text" ? part.text : "")).join("")))
  return {
    paths: codeModeListings(selected.tools.codeModeCatalog!).map((entry) => entry.path),
    instructions: (yield* readInitial(selected.instructions)).text,
    script,
  }
})

describe("generation DSL in a session", () => {
  testEffect(contextLayer("full_codemode")).live("is absent with the flag off, leaving the tools as they are", () =>
    Effect.gen(function* () {
      const selected = yield* selectSession
      expect(selected.paths).toContain("generate_image")
      expect(selected.paths).toContain("classify")
      expect(selected.instructions).not.toContain("Generation DSL")
      expect(yield* selected.script("return typeof generate + typeof classify")).toContain("undefinedundefined")
    }),
  )

  testEffect(contextLayer("full_codemode,codemode_generate")).live(
    "replaces the tools in the Code Mode catalog with the DSL's globals and guide",
    () =>
      Effect.gen(function* () {
        const selected = yield* selectSession
        expect(selected.paths).not.toContain("generate_image")
        expect(selected.paths).not.toContain("classify")
        expect(selected.instructions).toContain(
          "- image: test/painter [takes image]\n- classify: test/judge [takes image]",
        )
        expect(selected.instructions).not.toContain("generate.video(")
        expect(yield* selected.script("return typeof generate.image + typeof classify")).toContain("functionfunction")
      }),
  )
})
