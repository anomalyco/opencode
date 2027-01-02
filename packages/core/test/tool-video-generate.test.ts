import { describe, expect } from "bun:test"
import fs from "fs/promises"
import path from "path"
import type { Media } from "@opencode/ai/effect"
import { BlobStore } from "@opencode/core/blob-store"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Environment } from "@opencode/core/environment/index"
import { Generate } from "@opencode/core/generate"
import { Job } from "@opencode/core/job"
import { Location } from "@opencode/core/location"
import { AbsolutePath } from "@opencode/core/schema"
import { Machines } from "@opencode/core/machine/machines"
import { Model } from "@opencode/core/model"
import { Permission } from "@opencode/core/permission"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { Provider } from "@opencode/core/provider"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { Tool } from "@opencode/core/tool"
import { OpenCodeTools } from "@opencode/core/tool/plugin/opencode"
import { ClassifyTool } from "@opencode/core/tool/plugin/classify"
import { VideoGenerateTool } from "@opencode/core/tool/plugin/video-generate"
import { Document, Event, Info } from "@opencode/schema/config"
import { ConfigExperimental } from "@opencode/schema/config/experimental"
import type { DecisionRequest } from "@opencode/schema/generate"
import { Effect, Layer, Schedule, Stream } from "effect"
import { enrollWorker, makeWorker } from "./fixture/machine-worker"
import { advance } from "./lib/clock"
import { testEffect } from "./lib/effect"
import { permissionLayer } from "./lib/permission"
import { executeTool, toolIdentity } from "./lib/tool"
import { makePluginTestLayer } from "./plugin/fixture"

const PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg=="
const MP4 = Uint8Array.from([0, 0, 0, 0x18, 0x66, 0x74, 0x79, 0x70, 0x69, 0x73, 0x6f, 0x6d, 0, 0, 0, 0])

const fixture = {
  starts: [] as Generate.VideoInput[],
  decisions: [] as DecisionRequest[],
  reads: [] as { model: Model.Ref; id: string }[],
  assertions: [] as Permission.AssertInput[],
  denyAction: undefined as string | undefined,
  denyResource: undefined as RegExp | undefined,
  /** How many videos a finished job returns. */
  videos: 1,
}

const it = testEffect(
  makePluginTestLayer(
    permissionLayer({
      assertNotDenied: (input) =>
        fixture.denyResource && input.resources.some((resource) => fixture.denyResource?.test(resource))
          ? Effect.fail(
              new Permission.BlockedError({ rules: [], permission: input.action, resources: input.resources }),
            )
          : Effect.void,
      assert: (input) => {
        fixture.assertions.push(input)
        return fixture.denyAction === input.action ||
          (fixture.denyResource && input.resources.some((r) => fixture.denyResource?.test(r)))
          ? Effect.fail(
              new Permission.BlockedError({ rules: [], permission: input.action, resources: input.resources }),
            )
          : Effect.void
      },
    }),
    Layer.succeed(
      Generate.Service,
      Generate.Service.of({
        text: () => Effect.succeed(""),
        speech: () => Effect.die("unused"),
        image: () => Effect.die("unused"),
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
                      probabilities: [{ value: question.choices[0].value, probability: 1 }],
                      confidence: 1,
                    }
                  : { type: "predicate" as const, name: question.name, probability: 0.9 },
              ),
            }
          }),
        transcription: () => Effect.die("unused"),
        video: {
          start: (input) =>
            Effect.suspend(() => {
              fixture.starts.push(input)
              return Effect.succeed({ id: "req_1" })
            }),
          status: (model, id) =>
            Effect.sync(() => {
              fixture.reads.push({ model, id })
              return { status: "completed" } as const
            }),
          result: () =>
            Effect.sync(() =>
              Array.from({ length: fixture.videos }, (_, index) => ({
                mime: "video/mp4",
                stream: Stream.make(MP4, Uint8Array.of(index)),
              })),
            ),
          cancel: () => Effect.die("unused"),
        },
      }),
    ),
  ),
)

const videoModel = (providerID: string, id: string) =>
  Effect.gen(function* () {
    const catalog = yield* Provider.Service
    yield* catalog.transform((editor) =>
      editor.models.update(Provider.ID.make(providerID), Model.ID.make(id), (model) => {
        model.type = "video"
      }),
    )
  })

const setup = (providerID = "test") =>
  Effect.gen(function* () {
    fixture.starts.length = 0
    fixture.decisions.length = 0
    fixture.reads.length = 0
    fixture.assertions.length = 0
    fixture.denyAction = undefined
    fixture.denyResource = undefined
    fixture.videos = 1
    const plugins = yield* Plugin.Service
    const sessions = yield* Session.Service
    const location = yield* Location.Service
    const host = yield* PluginHost.make(plugins, "test")
    yield* VideoGenerateTool.Plugin.effect(host)
    yield* OpenCodeTools.Plugin.effect(host)
    const session = yield* sessions.create({
      location: Location.Ref.make({ directory: location.directory }),
      model: Model.Ref.make({ providerID: Provider.ID.make(providerID), id: Model.ID.make("chat") }),
    })
    const registry = yield* Tool.Service
    const run = (input: Record<string, unknown>) =>
      executeTool(registry, {
        sessionID: session.id,
        ...toolIdentity,
        call: { type: "tool-call", id: `call-${JSON.stringify(input)}`, name: VideoGenerateTool.name, input },
      })
    const notices: { text: string; metadata?: Record<string, unknown> }[] = []
    const bus = yield* Bus.Service
    yield* bus.subscribe(SessionEvent.InboxEnqueued).pipe(
      Stream.runForEach((event) =>
        Effect.sync(() => {
          if (event.data.sessionID === session.id && event.data.item.type === "synthetic")
            notices.push(event.data.item.payload)
        }),
      ),
      Effect.forkScoped({ startImmediately: true }),
    )
    // VideoGeneration polls its jobs every 5 seconds on the test clock, so the wait advances it.
    const notice = Effect.fnUntraced(function* (result: { readonly metadata?: Record<string, unknown> }) {
      const find = () => notices.find((item) => item.metadata?.jobID === result.metadata?.jobID)
      yield* advance(() => find() !== undefined)
      return find()?.text
    })
    return { session, run, notice, directory: location.directory }
  })

const configure = (video_generate: ConfigExperimental.Info["video_generate"], devices?: boolean) =>
  Effect.gen(function* () {
    const config = yield* Config.Test
    yield* config.setEntries([
      new Document({
        type: "document",
        info: new Info({ experimental: new ConfigExperimental.Info({ video_generate, devices }) }),
      }),
    ])
    const bus = yield* Bus.Service
    yield* bus.publish(Event.Updated, {})
  })

const registered = Tool.Service.use((registry) => registry.list()).pipe(
  Effect.map((tools) =>
    tools.some(
      (tool) =>
        tool.id === VideoGenerateTool.name &&
        tool.name === "video" &&
        tool.options?.namespace === "generate" &&
        typeof tool.options.codemode === "object" &&
        tool.options.codemode.pinned === true,
    ),
  ),
)
// Catalog and config changes reach the tool through events, so wait for them instead of a fixed delay.
const until = (expected: boolean) =>
  registered.pipe(
    Effect.repeat({ until: (value) => value === expected, schedule: Schedule.spaced("5 millis") }),
    Effect.timeout("10 seconds"),
  )

const kinds = (assets: ReadonlyArray<Media.Asset> | undefined) => assets?.map((asset) => asset.mediaType)

describe("generate_video", () => {
  it.live("is on by default while a video model is available, and off with experimental.video_generate: false", () =>
    Effect.gen(function* () {
      yield* setup()
      expect(yield* registered).toBe(false)
      yield* videoModel("test", "director")
      expect(yield* until(true)).toBe(true)
      yield* configure(false)
      expect(yield* until(false)).toBe(false)
      yield* configure({})
      expect(yield* until(true)).toBe(true)
    }),
  )

  it.effect("sends experimental.video_generate.duration only with the configured model, unless the call sets one", () =>
    Effect.gen(function* () {
      yield* videoModel("test", "director")
      yield* videoModel("test", "short")
      const { run } = yield* setup()
      const director = { providerID: Provider.ID.make("test"), model: Model.ID.make("director") }

      yield* configure({ model: director })
      yield* run({ prompt: "no default" })
      expect(fixture.starts[0]?.duration).toBeUndefined()

      yield* configure({ model: director, duration: 30 })
      fixture.starts.length = 0
      const defaulted = yield* run({ prompt: "ocean sunset" })
      expect(defaulted.status).toBe("completed")
      expect(fixture.starts[0]?.duration).toBe(30)

      fixture.starts.length = 0
      yield* run({ prompt: "short clip", duration: 8 })
      expect(fixture.starts[0]?.duration).toBe(8)

      fixture.starts.length = 0
      yield* run({ prompt: "other model", model: "test/short" })
      expect(fixture.starts[0]?.duration).toBeUndefined()

      yield* configure({ duration: 30 })
      fixture.starts.length = 0
      yield* run({ prompt: "automatic pick" })
      expect(fixture.starts[0]?.duration).toBeUndefined()
    }),
  )

  it.effect("starts the job, saves every video it returns and lists them all in the notice", () =>
    Effect.gen(function* () {
      yield* videoModel("test", "director")
      const { run, notice, directory, session } = yield* setup()
      fixture.videos = 2
      yield* Effect.promise(() => fs.writeFile(path.join(directory, "first.png"), Buffer.from(PNG, "base64")))

      const result = yield* run({
        prompt: "the kite takes off",
        start: "first.png",
        end: "https://example.test/last.png",
        references: ["https://example.test/voice.mp3?sig=1", "https://example.test/motion.mp4"],
        duration: 6,
        aspect: "16:9",
        resolution: "720p",
        sound: true,
        path: "kite.mp4",
      })
      const file = path.join(directory, "kite.mp4")
      const second = path.join(directory, "kite-1.mp4")
      const id = String(result.metadata?.jobID)
      expect(id).toStartWith("video_")
      expect(result.metadata).toEqual({ jobID: id, path: file, model: "test/director" })
      expect(result.output).toBe(
        [
          `Video job ${id} started in the background with test/director. It will be saved to ${file}; if the model returns more than one video, the others are saved next to it with -1, -2, … added to the name.`,
          "You will be notified automatically when it finishes or fails. Videos usually take a few minutes.",
          "DO NOT sleep, poll, check whether the file exists, or request the same video again while it runs.",
          "Work on other tasks, or briefly tell the user what you started and end your response.",
        ].join("\n"),
      )
      expect(yield* notice(result)).toBe(
        `<background-result kind="video" id="${id}" state="completed">\nVideo request finished. Saved 2 videos: ${file}, ${second}.\n</background-result>`,
      )
      expect(new Uint8Array(yield* Effect.promise(() => fs.readFile(file)))).toEqual(Uint8Array.of(...MP4, 0))
      expect(new Uint8Array(yield* Effect.promise(() => fs.readFile(second)))).toEqual(Uint8Array.of(...MP4, 1))
      const blobs = yield* BlobStore.Service
      expect((yield* blobs.list({ sessionID: session.id })).data).toMatchObject([
        { sessionID: session.id, name: "kite-1.mp4" },
        { sessionID: session.id, name: "kite.mp4" },
      ])

      const start = fixture.starts[0]
      expect(start).toMatchObject({
        model: Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("director") }),
        prompt: "the kite takes off",
        duration: 6,
        aspect: "16:9",
        resolution: "720p",
        sound: true,
      })
      expect(start?.start?.source).toMatchObject({ type: "bytes", mediaType: "image/png" })
      expect(start?.end?.source).toEqual({ type: "url", url: "https://example.test/last.png" })
      expect(kinds(start?.references)).toEqual(["audio/mpeg", "video/mp4"])
      // The server polls the provider's job ID that start returned.
      expect(fixture.reads).toEqual([
        {
          model: Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("director") }),
          id: "req_1",
        },
      ])
      expect(fixture.assertions.map((item) => [item.action, item.resources])).toEqual([
        ["generate_video", ["test/director"]],
        ["edit", ["kite.mp4"]],
        ["read", ["first.png"]],
        ["webfetch", ["https://example.test/last.png"]],
        ["webfetch", ["https://example.test/voice.mp3?sig=1"]],
        ["webfetch", ["https://example.test/motion.mp4"]],
      ])
      expect(fixture.assertions[0]?.sessionID).toBe(session.id)
    }),
  )

  it.effect(
    "saves multi-video outputs inside a Windows machine's dotted directory and names blobs with remote basenames",
    () =>
      Effect.gen(function* () {
        yield* configure(undefined, true)
        yield* videoModel("test", "director")
        const machines = yield* Machines.Service
        const id = yield* enrollWorker("win")
        const worker = yield* makeWorker({ connect: (connection) => machines.connect(id, connection) }, {
          os: "win32",
          home: "C:\\Users\\worker",
          shell: "pwsh",
        })
        yield* worker.restore
        const machine = yield* machines.get(id)
        yield* machine.files.mkdir("C:\\Users\\worker\\Project.v2")

        const { run, notice, directory, session } = yield* setup()
        fixture.videos = 2

        const result = yield* run({ prompt: "a launch", path: "win:C:\\Users\\worker\\Project.v2\\out" }).pipe(
          Effect.provideService(Environment.CurrentWorkingDirectory, {
            absolute: AbsolutePath.make("C:\\Users\\worker\\Other"),
            environment: machine,
          }),
        )
        const jobs = yield* Job.Service
        expect(yield* jobs.pendingBackground).toMatchObject([
          {
            id: result.metadata?.jobID,
            recovery: {
              kind: "video",
              sessionID: session.id,
              path: "C:\\Users\\worker\\Project.v2\\out",
              target: {
                base: { absolute: "C:\\Users\\worker\\Project.v2", environment: { id: "win" } },
                cwd: { absolute: "C:\\Users\\worker\\Other", environment: { id: "win" } },
                authorizedExternal: ["win:C:/Users/worker/Project.v2/*"],
              },
            },
          },
        ])
        expect(yield* notice(result)).toContain(
          "Saved 2 videos: C:\\Users\\worker\\Project.v2\\out, C:\\Users\\worker\\Project.v2\\out-1.",
        )
        expect(new Uint8Array((yield* machine.files.read("C:\\Users\\worker\\Project.v2\\out")).bytes)).toEqual(
          Uint8Array.of(...MP4, 0),
        )
        expect(new Uint8Array((yield* machine.files.read("C:\\Users\\worker\\Project.v2\\out-1")).bytes)).toEqual(
          Uint8Array.of(...MP4, 1),
        )
        const blobs = yield* BlobStore.Service
        expect((yield* blobs.list({ sessionID: session.id })).data).toMatchObject([
          { sessionID: session.id, name: "out-1" },
          { sessionID: session.id, name: "out" },
        ])
        expect(yield* Effect.promise(() => fs.readdir(directory))).toEqual([])
        expect(fixture.assertions.filter((item) => item.action === "external_directory")).toHaveLength(1)
      }),
  )

  it.effect("enforces edit deny and overwrite checks on derived -1 outputs and blocks workspace-root escapes", () =>
    Effect.gen(function* () {
      yield* videoModel("test", "director")
      const { run, notice, directory } = yield* setup()
      fixture.videos = 2

      // Workspace-root path ("." -> directory) would write directory-1 outside the workspace; external_directory runs in foreground.
      fixture.denyAction = "external_directory"
      const escaped = yield* run({ prompt: "escape", path: "." })
      expect(escaped.status).toBe("error")
      expect(fixture.starts).toEqual([])
      expect(fixture.assertions.map((item) => [item.action, item.resources])).toEqual([
        ["generate_video", ["test/director"]],
        ["external_directory", [path.join(path.dirname(directory), "*").replaceAll("\\", "/")]],
      ])

      // An edit deny rule matching *-1* rejects the derived output before writing it.
      fixture.denyAction = undefined
      fixture.denyResource = /-1\.mp4$/
      const denied = yield* run({ prompt: "two takes", path: "take.mp4" })
      expect(yield* notice(denied)).toContain("Permission denied: edit")
      expect(yield* Effect.promise(() => Bun.file(path.join(directory, "take-1.mp4")).exists())).toBe(false)

      // Pre-existing take-1.mp4 triggers an explicit edit assertion on overwrite.
      fixture.assertions.length = 0
      fixture.denyResource = undefined
      yield* Effect.promise(() => fs.writeFile(path.join(directory, "take-1.mp4"), "old"))
      expect(yield* notice(yield* run({ prompt: "two takes", path: "take.mp4" }))).toContain("Saved 2 videos:")
      expect(fixture.assertions.filter((item) => item.action === "edit").map((item) => item.resources)).toEqual([
        ["take.mp4"],
        ["take-1.mp4"],
      ])
    }),
  )

  it.effect("reads media inputs in bounded chunks via readAhead and handles symlinks and size changes", () =>
    Effect.gen(function* () {
      yield* configure(undefined, true)
      yield* videoModel("test", "director")
      const machines = yield* Machines.Service
      const id = yield* enrollWorker("gpu")
      const overrides: { statSize?: number; readSize?: number } = {}
      const calls = new Map<number, string>()
      const worker = yield* makeWorker({
        connect: (connection) =>
          machines.connect(id, {
            ...connection,
            send: (message) => {
              if (message.type === "fs") calls.set(message.req, message.call)
              connection.send(message)
            },
            messages: connection.messages.pipe(
              Stream.map((message) => {
                if (message.type !== "fs" || !message.ok) return message
                const call = calls.get(message.req)
                if (call === "stat" && overrides.statSize !== undefined && message.result && "size" in message.result)
                  return { ...message, result: { ...message.result, size: overrides.statSize } }
                if (call === "read" && overrides.readSize !== undefined && message.result && "info" in message.result)
                  return {
                    ...message,
                    result: { ...message.result, info: { ...message.result.info, size: overrides.readSize } },
                  }
                return message
              }),
            ),
          }),
      })
      yield* worker.restore
      const machineFiles = Environment.makeFiles(worker.files)
      const { run } = yield* setup()

      // 1.5 MiB valid MP4 payload: requires multiple chunks (256 KiB, 512 KiB, 1 MiB) and never calls un-ranged read.
      const large = new Uint8Array(1536 * 1024)
      large.set(MP4, 0)
      for (let i = MP4.length; i < large.length; i++) large[i] = i & 0xff
      yield* machineFiles.write("/home/worker/clip.mp4", large)
      yield* worker.files.symlink("clip.mp4", "/home/worker/clip-link.mp4")

      const okResult = yield* run({ prompt: "animate", references: ["gpu:/home/worker/clip.mp4"] })
      expect(okResult).toMatchObject({ status: "completed" })
      const readCalls = worker.received.filter(
        (message): message is Extract<typeof message, { type: "fs"; call: "read" }> =>
          message.type === "fs" && message.call === "read",
      )
      expect(readCalls.length).toBeGreaterThanOrEqual(3)
      expect(readCalls.every((call) => call.range !== undefined && call.range.length <= 1024 * 1024)).toBe(true)
      const ref = fixture.starts[0]?.references?.[0]
      expect(ref?.source.type).toBe("bytes")
      if (ref?.source.type === "bytes") expect(ref.source.data).toEqual(large)

      // Symlink to multi-chunk file follows target size instead of truncating to symlink name length.
      fixture.starts.length = 0
      const linkResult = yield* run({ prompt: "animate", references: ["gpu:/home/worker/clip-link.mp4"] })
      expect(linkResult).toMatchObject({ status: "completed" })
      const linkRef = fixture.starts[0]?.references?.[0]
      expect(linkRef?.source.type).toBe("bytes")
      if (linkRef?.source.type === "bytes") expect(linkRef.source.data).toEqual(large)

      // File growing past MAX_INPUT_BYTES after stat is rejected cleanly.
      fixture.starts.length = 0
      overrides.statSize = 1024
      overrides.readSize = VideoGenerateTool.MAX_INPUT_BYTES + 1
      const grewTooBig = yield* run({ prompt: "animate", references: ["gpu:/home/worker/clip.mp4"] })
      expect(grewTooBig.status).toBe("error")
      expect(grewTooBig.error?.message).toContain("is larger than 100 MiB.")
      expect(fixture.starts).toEqual([])

      // File growing within MAX_INPUT_BYTES after stat still reads all bytes.
      overrides.readSize = undefined
      const grewOk = yield* run({ prompt: "animate", references: ["gpu:/home/worker/clip.mp4"] })
      expect(grewOk).toMatchObject({ status: "completed" })
      const grewRef = fixture.starts[0]?.references?.[0]
      expect(grewRef?.source.type).toBe("bytes")
      if (grewRef?.source.type === "bytes") expect(grewRef.source.data).toEqual(large)

      // File truncated after stat returns exact truncated bytes.
      fixture.starts.length = 0
      const truncated = large.slice(0, 300 * 1024)
      yield* machineFiles.write("/home/worker/shrunk.mp4", truncated)
      overrides.statSize = large.length
      const shrunkOk = yield* run({ prompt: "animate", references: ["gpu:/home/worker/shrunk.mp4"] })
      expect(shrunkOk).toMatchObject({ status: "completed" })
      const shrunkRef = fixture.starts[0]?.references?.[0]
      expect(shrunkRef?.source.type).toBe("bytes")
      if (shrunkRef?.source.type === "bytes") expect(shrunkRef.source.data).toEqual(truncated)
    }),
  )
})

describe("classify", () => {
  it.live("registers once a decision model is available and returns answers by name", () =>
    Effect.gen(function* () {
      const { session } = yield* setup()
      yield* ClassifyTool.Plugin.effect(yield* PluginHost.make(yield* Plugin.Service, "test"))
      const classify = Tool.Service.use((registry) => registry.list()).pipe(
        Effect.map((tools) => tools.some((tool) => tool.name === ClassifyTool.name && tool.options?.codemode === true)),
      )
      expect(yield* classify).toBe(false)
      const catalog = yield* Provider.Service
      yield* catalog.transform((editor) =>
        editor.models.update(Provider.ID.make("test"), Model.ID.make("judge"), (model) => {
          model.type = "decision"
        }),
      )
      yield* classify.pipe(
        Effect.repeat({ until: (value) => value, schedule: Schedule.spaced("5 millis") }),
        Effect.timeout("10 seconds"),
      )

      const result = yield* executeTool(yield* Tool.Service, {
        sessionID: session.id,
        ...toolIdentity,
        call: {
          type: "tool-call",
          id: "call-classify",
          name: ClassifyTool.name,
          input: {
            input: "Sorry about that, refunding you now.",
            questions: [{ type: "predicate", name: "apology", instructions: "The reply apologizes." }],
          },
        },
      })
      expect(result.output).toEqual({ apology: { type: "predicate", probability: 0.9 } })
      expect(result.content).toEqual([{ type: "text", text: "apology: true 0.9" }])
      expect(result.metadata).toMatchObject({ model: "test/judge" })
      expect(fixture.decisions).toMatchObject([
        {
          model: { providerID: "test", id: "judge" },
          input: [{ type: "text", text: "Sorry about that, refunding you now." }],
        },
      ])

      // Loose input: one object becomes a JSON part, and numeric choices are sent and answered as strings.
      const call = (input: Record<string, unknown>) =>
        Tool.Service.use((registry) =>
          executeTool(registry, {
            sessionID: session.id,
            ...toolIdentity,
            call: { type: "tool-call", id: `call-${JSON.stringify(input)}`, name: ClassifyTool.name, input },
          }),
        )
      const rating = yield* call({
        input: { stars: 5, text: "Great" },
        questions: [
          { type: "choice", name: "rating", instructions: "The rating.", choices: [{ value: 5 }, { value: 1 }] },
        ],
      })
      expect(rating.output).toEqual({
        rating: { type: "choice", choice: "5", probabilities: [{ value: "5", probability: 1 }], confidence: 1 },
      })
      expect(fixture.decisions[1]).toMatchObject({
        input: [{ type: "json", value: { stars: 5, text: "Great" } }],
        questions: [{ choices: [{ value: "5" }, { value: "1" }] }],
      })
      expect(yield* call({ input: "x", questions: ["Is it a bug?"] })).toMatchObject({
        status: "error",
        error: {
          message: expect.stringContaining('questions[0]: Expected a question object, e.g. { type: "predicate"'),
        },
      })
    }),
  )

  it.live("reads text and media files, checks permissions, and filters models by modality", () =>
    Effect.gen(function* () {
      const { session } = yield* setup()
      const location = yield* Location.Service
      yield* ClassifyTool.Plugin.effect(yield* PluginHost.make(yield* Plugin.Service, "test"))
      const catalog = yield* Provider.Service
      yield* catalog.transform((editor) => {
        editor.models.update(Provider.ID.make("test"), Model.ID.make("judge"), (model) => {
          model.type = "decision"
          model.capabilities = { ...model.capabilities, input: ["text", "image"] }
        })
      })
      const ready = Tool.Service.use((registry) => registry.list()).pipe(
        Effect.map((tools) => tools.some((tool) => tool.name === ClassifyTool.name)),
      )
      yield* ready.pipe(
        Effect.repeat({ until: (value) => value, schedule: Schedule.spaced("5 millis") }),
        Effect.timeout("10 seconds"),
      )

      const dir = location.directory
      const png = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0])
      const pdf = Buffer.from("%PDF-1.4\n1 0 obj\n<<>>\nendobj\n")
      const bin = Buffer.from([0x50, 0x4b, 0x03, 0x04, 0x00, 0x01, 0x02, 0x00])
      yield* Effect.promise(() =>
        Promise.all([
          fs.writeFile(path.join(dir, "README.md"), "# Hello\nRefund please."),
          fs.writeFile(path.join(dir, "shot.png"), png),
          fs.writeFile(path.join(dir, "doc.pdf"), pdf),
          fs.writeFile(path.join(dir, "archive.zip"), bin),
        ]),
      )

      const questions = [{ type: "predicate", name: "ok", instructions: "Looks fine." }]
      let seq = 0
      const call = (input: Record<string, unknown>) =>
        Tool.Service.use((registry) =>
          executeTool(registry, {
            sessionID: session.id,
            ...toolIdentity,
            call: { type: "tool-call", id: `call-file-${++seq}`, name: ClassifyTool.name, input },
          }),
        )

      // Neither input nor files
      expect(yield* call({ questions })).toMatchObject({
        status: "error",
        error: { message: expect.stringContaining("Provide input, files, or both.") },
      })

      // Text + image files without input
      const mixed = yield* call({ files: ["README.md", "shot.png"], questions })
      expect(mixed.status).toBe("completed")
      expect(fixture.decisions.at(-1)).toMatchObject({
        model: { providerID: "test", id: "judge" },
        input: [
          { type: "text", text: "# Hello\nRefund please." },
          { type: "file", mime: "image/png", name: "shot.png", data: png.toString("base64") },
        ],
      })

      // Unsupported binary rejected
      expect(yield* call({ files: ["archive.zip"], questions })).toMatchObject({
        status: "error",
        error: { message: expect.stringContaining("not a supported file type") },
      })

      // PDF rejected when no decision model accepts pdf
      expect(yield* call({ files: ["doc.pdf"], questions })).toMatchObject({
        status: "error",
        error: { message: expect.stringContaining("None of the available decision models accept pdf input.") },
      })

      // Symlinks to oversized files and directories are rejected with clear errors
      if (process.platform !== "win32") {
        const big = path.join(dir, "big.png")
        const sub = path.join(dir, "sub")
        yield* Effect.promise(async () => {
          await fs.writeFile(big, png)
          await fs.truncate(big, ClassifyTool.MAX_INPUT_BYTES + 1)
          await fs.symlink(big, path.join(dir, "big-link.png"))
          await fs.mkdir(sub)
          await fs.symlink(sub, path.join(dir, "sub-link"))
        })
        expect(yield* call({ files: ["big-link.png"], questions })).toMatchObject({
          status: "error",
          error: { message: expect.stringContaining("larger than 20 MiB") },
        })
        expect(yield* call({ files: ["sub-link"], questions })).toMatchObject({
          status: "error",
          error: { message: expect.stringContaining("is a directory, not a file") },
        })
      }

      // Read permission enforced on local files
      fixture.denyAction = "read"
      expect(yield* call({ files: ["README.md"], questions })).toMatchObject({ status: "error" })
      fixture.denyAction = undefined
    }),
  )
})
