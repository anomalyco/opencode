import { describe, expect, test } from "bun:test"
import net from "node:net"
import { ai } from "../src/index.js"
import { google } from "../src/providers/google.js"
import { openai } from "../src/providers/openai.js"
import { deltaChunk, finishChunk } from "./lib/openai-chunks.js"
import { sseEvents } from "./lib/sse.js"

const chunk = (data: string) => `${Buffer.byteLength(data).toString(16)}\r\n${data}\r\n`

const chatPayload = sseEvents(deltaChunk({ role: "assistant", content: "hi" }), finishChunk("stop"))

const interactionsPayload = [
  `event: interaction.created\ndata: ${JSON.stringify({ event_type: "interaction.created", interaction: { object: "interaction", model: "gemini-3.8-flash" } })}\n\n`,
  `event: step.start\ndata: ${JSON.stringify({ event_type: "step.start", index: 0, step: { type: "model_output" } })}\n\n`,
  `event: step.delta\ndata: ${JSON.stringify({ event_type: "step.delta", index: 0, delta: { type: "text", text: "hi" } })}\n\n`,
  `event: step.stop\ndata: ${JSON.stringify({ event_type: "step.stop", index: 0 })}\n\n`,
  `event: interaction.completed\ndata: ${JSON.stringify({ event_type: "interaction.completed", interaction: { object: "interaction", status: "completed", model: "gemini-3.8-flash" } })}\n\n`,
].join("")

interface ServerOptions {
  readonly payload: string
  readonly onResponse: (socket: net.Socket, done: () => void) => void
}

async function startServer(options: ServerOptions) {
  let connections = 0
  let closed = 0
  const sockets = new Set<net.Socket>()
  const ended: Array<Promise<void>> = []
  let resolveClosed: (() => void) | undefined
  const firstClosed = new Promise<void>((resolve) => {
    resolveClosed = resolve
  })

  const server = net.createServer((socket) => {
    connections++
    sockets.add(socket)
    let buf = ""
    socket.on("error", () => {})
    socket.on("close", () => {
      sockets.delete(socket)
      closed++
      resolveClosed?.()
    })
    socket.on("data", (data) => {
      buf += data.toString("latin1")
      for (;;) {
        const head = buf.indexOf("\r\n\r\n")
        if (head < 0) return
        const len = Number(/content-length:\s*(\d+)/i.exec(buf.slice(0, head))?.[1] ?? 0)
        if (buf.length < head + 4 + len) return
        buf = buf.slice(head + 4 + len)
        socket.write(
          "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: keep-alive\r\n\r\n" +
            chunk(options.payload),
        )
        ended.push(
          new Promise<void>((resolve) => {
            options.onResponse(socket, resolve)
          }),
        )
      }
    })
  })

  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve))
  const address = server.address() as net.AddressInfo
  return {
    url: `http://127.0.0.1:${address.port}`,
    get connections() {
      return connections
    },
    get closed() {
      return closed
    },
    firstClosed,
    waitEnded: (index: number) => ended[index],
    close: async () => {
      for (const socket of sockets) socket.destroy()
      await new Promise<void>((resolve) => server.close(() => resolve()))
    },
  }
}

function trackEofFetch() {
  const eofs: Array<Promise<void>> = []
  const wrapped = Object.assign(
    async (input: RequestInfo | URL, init?: RequestInit) => {
      const response = await fetch(input, init)
      const body = response.body
      if (!body) {
        eofs.push(Promise.resolve())
        return response
      }
      let resolveEof: (() => void) | undefined
      eofs.push(
        new Promise<void>((resolve) => {
          resolveEof = resolve
        }),
      )
      const reader = body.getReader()
      const tracked = new ReadableStream<Uint8Array>({
        async pull(controller) {
          const next = await reader.read()
          if (next.done) {
            controller.close()
            resolveEof?.()
            return
          }
          controller.enqueue(next.value)
        },
        async cancel(reason) {
          await reader.cancel(reason)
          resolveEof?.()
        },
      })
      return new Response(tracked, { status: response.status, headers: response.headers })
    },
    { preconnect: fetch.preconnect },
  )
  return { fetch: wrapped, waitEof: (index: number) => eofs[index] }
}

describe("HTTP SSE background drain", () => {
  test("reuses one HTTP/1.1 connection when 0\\r\\n\\r\\n arrives after [DONE]", async () => {
    const server = await startServer({
      payload: chatPayload,
      onResponse: (socket, done) => {
        setTimeout(() => {
          if (socket.destroyed) return done()
          socket.write("0\r\n\r\n", () => done())
        }, 20)
      },
    })
    try {
      const tracked = trackEofFetch()
      const model = openai({ baseURL: `${server.url}/v1`, apiKey: "test" }).model("gpt-4.1-mini", {
        api: "chat-completions",
      })
      for (let i = 0; i < 5; i++) {
        const res = await ai.generate({ model, prompt: "hi", http: { fetch: tracked.fetch } })
        expect(res.finish.reason).toBe("stop")
        await tracked.waitEof(i)
      }
      expect(server.connections).toBe(1)
    } finally {
      await server.close()
    }
  })

  test("reuses one HTTP/1.1 connection for Google Interactions when 0\\r\\n\\r\\n arrives after interaction.completed", async () => {
    const server = await startServer({
      payload: interactionsPayload,
      onResponse: (socket, done) => {
        setTimeout(() => {
          if (socket.destroyed) return done()
          socket.write(chunk("event: done\ndata: [DONE]\n\n") + "0\r\n\r\n", () => done())
        }, 20)
      },
    })
    try {
      const tracked = trackEofFetch()
      const model = google({ baseURL: `${server.url}/v1beta`, apiKey: "test" }).model("gemini-3.8-flash", {
        api: "interactions",
      })
      for (let i = 0; i < 5; i++) {
        const res = await ai.generate({ model, prompt: "hi", http: { fetch: tracked.fetch } })
        expect(res.finish.reason).toBe("stop")
        await tracked.waitEof(i)
      }
      expect(server.connections).toBe(1)
    } finally {
      await server.close()
    }
  })

  test("returns immediately when 0\\r\\n\\r\\n never arrives and closes after the drain timeout", async () => {
    const server = await startServer({
      payload: chatPayload,
      onResponse: (_socket, done) => done(),
    })
    try {
      const model = openai({ baseURL: `${server.url}/v1`, apiKey: "test" }).model("gpt-4.1-mini", {
        api: "chat-completions",
      })
      const res = await ai.generate({ model, prompt: "hi" })
      expect(res.finish.reason).toBe("stop")
      expect(server.closed).toBe(0)
      await server.firstClosed
      expect(server.closed).toBe(1)
    } finally {
      await server.close()
    }
  })

  test("stops draining and cancels the body once trailing bytes reach the 64 KiB cap", async () => {
    const encoder = new TextEncoder()
    const trailing = new Uint8Array(16 * 1024).fill(0x78)
    let trailingPulls = 0
    let resolveCancelled: (() => void) | undefined
    const cancelled = new Promise<void>((resolve) => {
      resolveCancelled = resolve
    })
    const model = openai({ baseURL: "https://api.openai.test/v1", apiKey: "test" }).model("gpt-4.1-mini", {
      api: "chat-completions",
    })
    const res = await ai.generate({
      model,
      prompt: "hi",
      http: {
        fetch: async () =>
          new Response(
            new ReadableStream<Uint8Array>({
              start(controller) {
                controller.enqueue(encoder.encode(chatPayload))
              },
              pull(controller) {
                trailingPulls++
                controller.enqueue(trailing)
              },
              cancel() {
                resolveCancelled?.()
              },
            }),
            { status: 200, headers: { "content-type": "text/event-stream" } },
          ),
      },
    })
    expect(res.finish.reason).toBe("stop")
    await cancelled
    expect(trailingPulls).toBeGreaterThanOrEqual(4)
    expect(trailingPulls).toBeLessThanOrEqual(6)
  })

  test("aborts immediately when cancelled before the terminal event", async () => {
    const partial = `data: ${JSON.stringify(deltaChunk({ role: "assistant", content: "hi" }))}\n\n`
    const server = await startServer({
      payload: partial,
      onResponse: (_socket, done) => done(),
    })
    try {
      const model = openai({ baseURL: `${server.url}/v1`, apiKey: "test" }).model("gpt-4.1-mini", {
        api: "chat-completions",
      })
      const controller = new AbortController()
      const stream = ai.stream({ model, prompt: "hi" }, { signal: controller.signal })
      let sawDelta = false
      try {
        for await (const event of stream) {
          if (event.type === "text-delta") {
            sawDelta = true
            controller.abort()
          }
        }
      } catch {
        // Expected abort error.
      }
      expect(sawDelta).toBe(true)
      await server.firstClosed
      expect(server.closed).toBe(1)
    } finally {
      await server.close()
    }
  })
})
