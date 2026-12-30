import { NodeWS } from "@effect/platform-node"
import { HttpRecorder } from "@opencode/http-recorder"
import { Effect, Layer, ManagedRuntime } from "effect"
import { HttpBody, HttpClient, HttpClientRequest } from "effect/http"
import { Socket } from "effect/socket"
import * as path from "node:path"
import type { WebSocket } from "../src/index.js"
import { AI } from "../src/effect.js"
import { exampleFiles, examplesDir } from "../script/examples.js"

// Runs every example against its cassette and writes `{ [file]: { error, value } }` as JSON to the path in `argv[2]`.
// `examples.test.ts` starts it in a process of its own: providers read their keys through Effect's default
// `ConfigProvider`, which snapshots `process.env` the first time anything in the process reads config, so the stand-in
// keys have to be in the environment before any test code runs.

const recordings = path.resolve(import.meta.dir, "fixtures", "recordings")

// An Effect example that exports `layer` builds its own services over the base it is given.
const runEffect = async (file: string, name: string) => {
  const example = await import(path.join(examplesDir, file))
  const base = AI.layerWith(http(name))
  const services = example.layer === undefined ? base : example.layer(base)
  return Effect.runPromise(example.program.pipe(Effect.provide(Layer.mergeAll(services, sockets(name)))))
}

const runPromise = async (file: string, name: string) => {
  const example = await import(path.join(examplesDir, file))
  const runtime = ManagedRuntime.make(Layer.mergeAll(http(name), sockets(name)))
  try {
    const services = await runtime.runPromise(
      Effect.all({ client: HttpClient.HttpClient, socket: Socket.WebSocketConstructor }),
    )
    return await example.main(fetchFrom(services.client), connectorFrom(services.socket))
  } finally {
    // Closing the recorder checks that the example used every recorded interaction.
    await runtime.dispose()
  }
}

const http = (name: string) => HttpRecorder.layerFetch(`examples/${name}`, recorderOptions)

const sockets = (name: string) =>
  HttpRecorder.layerWebSocketConstructor(`examples/${name}`, { directory: recordings }).pipe(
    Layer.provide(NodeWS.layerWebSocketConstructor),
  )

// Bodies are snapshotted as text, so binary uploads are replaced with a marker and the random multipart boundary is
// pinned. Requests match on method, URL, content type and body.
const redactBinary = (body: string) => {
  const boundary = /^--(\S+)\r\n/.exec(body)?.[1]
  if (boundary === undefined) return body.includes("\uFFFD") ? "[binary]" : body
  return body
    .replaceAll(boundary, "BOUNDARY")
    .replace(/(filename="[^"]*"\r\nContent-Type: [^\r]*\r\n\r\n)[\s\S]*?(\r\n--BOUNDARY)/g, "$1[binary]$2")
}

const contentType = (snapshot: HttpRecorder.RequestSnapshot) =>
  snapshot.headers["content-type"]?.replace(/boundary=.*/, "")

const recorderOptions: HttpRecorder.RecorderOptions = {
  directory: recordings,
  redact: { body: redactBinary },
  match: (incoming, recorded) =>
    incoming.method === recorded.method &&
    incoming.url === recorded.url &&
    contentType(incoming) === contentType(recorded) &&
    sameBody(incoming.body, recorded.body),
}

const sameBody = (left: string, right: string) =>
  left === right || (isJson(left) && isJson(right) && Bun.deepEquals(JSON.parse(left), JSON.parse(right)))

const isJson = (body: string) => body.startsWith("{") || body.startsWith("[")

// The Promise examples take a `fetch`; this one sends through the recorder's `HttpClient`.
const fetchFrom = (client: HttpClient.HttpClient) =>
  (async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init)
    const body = new Uint8Array(await request.arrayBuffer())
    return Effect.runPromise(
      client
        .execute(
          HttpClientRequest.make(request.method as "POST")(request.url, {
            headers: Object.fromEntries(request.headers),
            body:
              body.byteLength === 0
                ? undefined
                : HttpBody.uint8Array(body, request.headers.get("content-type") ?? undefined),
          }),
        )
        .pipe(
          Effect.flatMap((response) =>
            Effect.map(
              response.arrayBuffer,
              (bytes) =>
                new Response([204, 205, 304].includes(response.status) ? null : bytes, {
                  status: response.status,
                  headers: response.headers as Record<string, string>,
                }),
            ),
          ),
        ),
    )
  }) as typeof globalThis.fetch

// The Promise WebSocket examples take a connector; this one opens the recorder's sockets.
const connectorFrom = (construct: Socket.WebSocketConstructor["Service"]): WebSocket.Connector => ({
  connect: (_session, handshake) =>
    new Promise((resolve, reject) => {
      const socket = construct(handshake.url, { headers: handshake.headers } as never)
      const frames: Array<string> = []
      const waiting: Array<(result: IteratorResult<string>) => void> = []
      let closed = false
      socket.addEventListener("message", (event) => {
        const frame = String((event as MessageEvent).data)
        const next = waiting.shift()
        if (next) next({ value: frame, done: false })
        else frames.push(frame)
      })
      socket.addEventListener("close", () => {
        closed = true
        for (const next of waiting.splice(0)) next({ value: undefined, done: true })
      })
      socket.addEventListener("error", () => reject(new Error("WebSocket failed")))
      socket.addEventListener("open", () =>
        resolve({
          send: (frame) => socket.send(frame),
          close: () => socket.close(),
          receive: {
            [Symbol.asyncIterator]: () => ({
              next: () => {
                const frame = frames.shift()
                if (frame !== undefined) return Promise.resolve({ value: frame, done: false })
                if (closed) return Promise.resolve({ value: undefined, done: true })
                return new Promise((next) => waiting.push(next))
              },
            }),
          },
        }),
      )
    }),
})

// A replay finishes in milliseconds, so one that takes longer has hung; recording live gets no limit.
const REPLAY_TIMEOUT_MS = 10_000

type Result = { readonly error: string | null; readonly value?: unknown }

const results: Record<string, Result> = {}
for (const file of exampleFiles()) {
  const name = file.replace(/(\.effect)?\.ts$/, "")
  const run = (file.endsWith(".effect.ts") ? runEffect(file, name) : runPromise(file, name)).then(
    (value): Result => (value === undefined ? { error: "returned undefined" } : { error: null, value }),
    (error): Result => ({ error: error instanceof Error ? (error.stack ?? error.message) : String(error) }),
  )
  const replaying = process.env.CI || HttpRecorder.hasCassetteSync(`examples/${name}`, { directory: recordings })
  results[file] = replaying ? await withTimeout(run, `${file} did not finish within ${REPLAY_TIMEOUT_MS}ms`) : await run
}
await Bun.write(process.argv[2], JSON.stringify(results))
// A hung example may still hold the event loop open.
process.exit(0)

function withTimeout(run: Promise<Result>, message: string) {
  let timer: ReturnType<typeof setTimeout> | undefined
  return Promise.race([
    run,
    new Promise<Result>((resolve) => {
      timer = setTimeout(() => resolve({ error: message }), REPLAY_TIMEOUT_MS)
    }),
  ]).finally(() => clearTimeout(timer))
}
