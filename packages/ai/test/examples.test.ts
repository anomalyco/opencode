import { afterAll, beforeAll, describe, expect, test } from "bun:test"
import { NodeWS } from "@effect/platform-node"
import { HttpRecorder } from "@opencode/http-recorder"
import { Effect, Layer, ManagedRuntime } from "effect"
import { HttpBody, HttpClient, HttpClientRequest } from "effect/http"
import { Socket } from "effect/socket"
import * as path from "node:path"
import type { WebSocket } from "../src/index.js"
import { AI } from "../src/effect.js"
import { exampleFiles, examplesDir, renderReadme, unusedExports } from "../script/examples.js"

// Every file in examples/ runs here against its cassette in test/fixtures/recordings/examples. A Promise example
// exports `main(fetch?, connector?)` and builds its client with `AI.make({ fetch })`; an Effect example exports
// `program`, which needs `AI.Service`. The test hands both the same recorded transport, so the two versions of an
// example share one cassette and must send the same requests. Without a cassette and outside CI, the first run records
// it live with the provider's key from the environment.

const recordings = path.resolve(import.meta.dir, "fixtures", "recordings")

// Providers read their keys from the environment when a request is sent, as the examples rely on. Replay needs none,
// so stand-ins fill the ones that are unset or empty (CI sets some to ""); the recorder redacts credentials either way.
const KEYS = ["OPENAI_API_KEY", "ANTHROPIC_API_KEY", "GEMINI_API_KEY", "XAI_API_KEY", "ASSEMBLYAI_API_KEY"]
const original = Object.fromEntries(KEYS.map((key) => [key, process.env[key]]))
beforeAll(() => KEYS.filter((key) => !process.env[key]).forEach((key) => (process.env[key] = "fixture")))
afterAll(() =>
  KEYS.forEach((key) => {
    if (original[key] === undefined) delete process.env[key]
    else process.env[key] = original[key]
  }),
)

describe("examples", () => {
  for (const file of exampleFiles()) {
    const name = file.replace(/(\.effect)?\.ts$/, "")
    test(file, async () => {
      const result = file.endsWith(".effect.ts") ? await runEffect(file, name) : await runPromise(file, name)
      expect(result).toBeDefined()
    })
  }

  test("tutorial.ts runs its offline example", async () => {
    const tutorial = Bun.spawn([process.execPath, path.join(examplesDir, "tutorial.ts"), "fake"], {
      stdout: "pipe",
      stderr: "pipe",
    })
    expect(await tutorial.exited).toBe(0)
  })

  test("README example blocks match their regions", async () => {
    const readme = await Bun.file(path.resolve(import.meta.dir, "..", "README.md")).text()
    expect(renderReadme(readme)).toBe(readme)
  })

  test("tsconfig.types.json typechecks every example", async () => {
    const config = await Bun.file(path.resolve(import.meta.dir, "..", "tsconfig.types.json")).json()
    expect(config.include).toContain("examples/**/*.ts")
  })

  // Reported, not enforced yet: `bun script/examples.ts unused` prints the list, and `audit` refreshes the table in
  // examples/README.md.
  test("reports the public exports no example uses", () => {
    const unused = unusedExports()
    if (unused.length > 0) console.info(`${unused.length} public exports have no example`)
  })
})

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
