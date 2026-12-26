import fs from "node:fs/promises"
import path from "node:path"
import { expect } from "bun:test"
import { OpenCode } from "@opencode/client"
import { Agent } from "@opencode/core/agent"
import { Environment } from "@opencode/core/environment/index"
import { Generate } from "@opencode/core/generate"
import { Job } from "@opencode/core/job"
import { Location } from "@opencode/core/location"
import { Model } from "@opencode/core/model"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Tool } from "@opencode/core/tool"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"
import { VideoGeneration } from "@opencode/core/video-generation"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Context, Effect, Layer, Stream } from "effect"
import { HttpServer } from "effect/http"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { eventually } from "../../core/test/lib/eventually"
import { ServerFetch } from "../src/fetch"
import { ServerProcess } from "../src/process"

// An MP4 `ftyp` box, so the blob has a video type.
const video = Uint8Array.from([0, 0, 0, 0x14, ...new TextEncoder().encode("ftypmp42"), 0, 0, 0, 0, 9, 8, 7, 6])

// A provider whose jobs finish on the first status read.
const generate = makeLocationNode({
  service: Generate.Service,
  layer: Layer.succeed(
    Generate.Service,
    Generate.Service.of({
      text: () => Effect.die("unused"),
      image: () => Effect.die("unused"),
      decisions: () => Effect.die("unused"),
      transcription: () => Effect.die("unused"),
      speech: () => Effect.die("unused"),
      video: {
        start: () => Effect.succeed({ id: "provider_1" }),
        status: () => Effect.succeed({ status: "completed" }),
        result: () => Effect.succeed([{ mime: "video/mp4", stream: Stream.make(video) }]),
        cancel: () => Effect.void,
      },
    }),
  ),
  deps: [],
})

it.live("resumes a running video job in ServerProcess.start with the route services", () =>
  Effect.gen(function* () {
    const root = (yield* tmpdirScoped("opencode-server-video-restart-")).path
    const directory = path.join(root, "project")
    const output = path.join(root, "output")
    const file = path.join(output, "restored.mp4")
    yield* Effect.promise(() => Promise.all([fs.mkdir(directory, { recursive: true }), fs.mkdir(output)]))

    const database = path.join(root, "opencode.db")
    const options = {
      app: { version: "test" },
      database: { path: database },
      config: { directory, project: false },
      models: { fetch: false },
      fs: { filewatcher: false },
    }

    const seeded = yield* Effect.scoped(
      Effect.gen(function* () {
        const { handler, context } = yield* ServerFetch.makeWithContext(options, {
          overrides: [Generate.node.replace(generate)],
        })
        const client = OpenCode.make({
          baseUrl: "http://opencode.local",
          fetch: Object.assign(
            (input: string | URL | Request, init?: RequestInit) => handler(new Request(input, init)),
            { preconnect: fetch.preconnect },
          ),
        })
        const session = yield* Effect.promise(() => client.session.create({ location: { directory } }))
        const sessionID = Session.ID.make(session.id)
        const videos = Context.get(context, VideoGeneration.Service)
        const started = yield* videos.start(
          {
            model: Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("video") }),
            prompt: "a cat",
          },
          {
            location: Location.Ref.make({ directory: AbsolutePath.make(directory) }),
            sessionID,
            name: path.basename(file),
          },
        )
        const completed = yield* eventually(
          videos.get(started.id).pipe(Effect.catchTag("VideoGeneration.NotFoundError", () => Effect.die("missing"))),
          (job) => job.status === "completed",
        )
        expect(completed.status).toBe("completed")

        const jobs = Context.get(context, Job.Service)
        yield* jobs.start({
          id: started.id,
          type: "generate_video",
          recovery: {
            kind: "video",
            sessionID,
            path: file,
            videoID: started.id,
            target: {
              base: { absolute: AbsolutePath.make(output), environment: { id: Environment.localID } },
              cwd: { absolute: AbsolutePath.make(directory), environment: { id: Environment.localID } },
              agent: Agent.defaultID,
              messageID: SessionMessage.ID.create(),
              callID: Tool.CallID.make(`call_${started.id}`),
              authorizedExternal: [path.join(output, "*").replaceAll("\\", "/")],
            },
          },
          run: Effect.never,
          background: true,
        })
        return { sessionID, videoID: started.id }
      }),
    )

    const server = yield* ServerProcess.start<never, never>(
      {
        ...options,
        hostname: "127.0.0.1",
        port: 0,
        password: "secret",
        // The notice wakes the session, so its model request needs an answer that stays off the network.
        fetch: () => Promise.resolve(new Response(null, { status: 400 })),
      },
      { onListen: () => Effect.succeed(Effect.void) },
    )
    const api = OpenCode.make({
      baseUrl: HttpServer.formatAddress(server.address),
      headers: { authorization: `Basic ${btoa("opencode:secret")}` },
    })

    // The woken session moves the notice from its inbox into its messages, usually before a poll can see it there.
    const notices = yield* eventually(
      Effect.promise(async () =>
        (await api.message.list({ sessionID: seeded.sessionID })).data.filter(
          (message) => message.type === "synthetic",
        ),
      ),
      (messages) => messages.length > 0,
    )
    expect(notices).toMatchObject([
      {
        text: `<background-result kind="video" id="${seeded.videoID}" state="completed">\nVideo request finished. Saved video: ${file}.\n</background-result>`,
      },
    ])
    expect(yield* Effect.promise(() => fs.readFile(file))).toEqual(Buffer.from(video))
  }),
)
