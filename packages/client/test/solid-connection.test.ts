import { afterEach, beforeEach, describe, expect, jest, test } from "bun:test"
import { createRoot } from "solid-js"
import { createClientConnection } from "../src/solid"
import { OpenCode, type OpenCodeEvent } from "../src/promise"

const connected = { id: "evt_connected", created: 1, type: "server.connected", data: {} }

// One fake server whose event streams stay open until the test writes to them or the client aborts.
function server() {
  const encoder = new TextEncoder()
  const streams: {
    headers: Headers
    write: (text: string) => void
    close: () => void
    error: (reason: Error) => void
    aborted: boolean
  }[] = []
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      let controller!: ReadableStreamDefaultController<Uint8Array>
      const entry = {
        headers: request.headers,
        write: (text: string) => controller.enqueue(encoder.encode(text)),
        close: () => controller.close(),
        error: (reason: Error) => controller.error(reason),
        aborted: false,
      }
      const body = new ReadableStream<Uint8Array>({
        start(value) {
          controller = value
        },
        cancel() {
          entry.aborted = true
        },
      })
      request.signal.addEventListener("abort", () => {
        entry.aborted = true
        controller.error(request.signal.reason)
      })
      streams.push(entry)
      return new Response(body, { headers: { "content-type": "text/event-stream" } })
    },
  })
  return { api, streams }
}

function setup(input: ReturnType<typeof server>, idleTimeout: number) {
  const events: OpenCodeEvent[] = []
  return createRoot((dispose) => ({
    events,
    dispose,
    connection: createClientConnection(input.api, {
      idleTimeout,
      flushInterval: 0,
      onEvent: (event) => events.push(event),
    }),
  }))
}

async function until(check: () => boolean, timeout = 2_000) {
  const deadline = Date.now() + timeout
  while (!check()) {
    if (Date.now() > deadline) throw new Error("Timed out waiting for condition")
    await new Promise((resolve) => setTimeout(resolve, 5))
  }
}

test("a stream that goes silent past the idle timeout is replaced", async () => {
  const fake = server()
  const ctx = setup(fake, 60)
  try {
    await until(() => fake.streams.length === 1)
    fake.streams[0].write(`data: ${JSON.stringify(connected)}\n\n`)
    await until(() => ctx.connection.status() === "connected")

    await until(() => fake.streams.length === 2)
    expect(fake.streams[0].aborted).toBe(true)
    expect(ctx.connection.internal.history().map((item) => item.data)).toContainEqual({
      status: "disconnected",
      attempt: 1,
      error: "Event stream stalled",
    })

    fake.streams[1].write(`data: ${JSON.stringify({ ...connected, id: "evt_connected_2" })}\n\n`)
    await until(() => ctx.connection.status() === "connected" && ctx.events.length === 2)
    expect(ctx.connection.error()).toBeUndefined()
  } finally {
    ctx.dispose()
  }
})

test("keepalive comments hold a quiet stream open", async () => {
  const fake = server()
  const ctx = setup(fake, 60)
  try {
    await until(() => fake.streams.length === 1)
    fake.streams[0].write(`data: ${JSON.stringify(connected)}\n\n`)
    await until(() => ctx.connection.status() === "connected")

    const heartbeat = setInterval(() => fake.streams[0].write(": heartbeat\n\n"), 20)
    await new Promise((resolve) => setTimeout(resolve, 250))
    clearInterval(heartbeat)

    expect(fake.streams).toHaveLength(1)
    expect(fake.streams[0].aborted).toBe(false)
    expect(ctx.connection.status()).toBe("connected")
    expect(ctx.events).toHaveLength(1)
  } finally {
    ctx.dispose()
  }
})

test("a forced resync replaces the stream immediately and only while connected", async () => {
  const fake = server()
  const ctx = setup(fake, 10_000)
  try {
    ctx.connection.internal.resync("too early")
    await until(() => fake.streams.length === 1)
    expect(fake.streams[0].aborted).toBe(false)
    fake.streams[0].write(`data: ${JSON.stringify(connected)}\n\n`)
    await until(() => ctx.connection.status() === "connected")

    const started = Date.now()
    ctx.connection.internal.resync("Network connection restored")
    await until(() => fake.streams.length === 2)
    expect(Date.now() - started).toBeLessThan(500)
    expect(fake.streams[0].aborted).toBe(true)
    expect(ctx.connection.internal.history().map((item) => item.data)).toContainEqual({
      status: "disconnected",
      attempt: 1,
      error: "Network connection restored",
    })
    fake.streams[1].write(`data: ${JSON.stringify(connected)}\n\n`)
    await until(() => ctx.connection.status() === "connected")
  } finally {
    ctx.dispose()
  }
})

test.each([
  ["closes", (stream: ReturnType<typeof server>["streams"][number]) => stream.close(), "Event stream disconnected"],
  [
    "fails",
    (stream: ReturnType<typeof server>["streams"][number]) => stream.error(new Error("contract failure")),
    "Transport: contract failure",
  ],
])("a stream the server %s reconnects and reports the disconnect", async (_name, end, message) => {
  const fake = server()
  const ctx = setup(fake, 10_000)
  try {
    await until(() => fake.streams.length === 1)
    fake.streams[0].write(`data: ${JSON.stringify(connected)}\n\n`)
    await until(() => ctx.connection.status() === "connected")

    end(fake.streams[0])
    await until(() => ctx.connection.status() === "reconnecting")
    expect(ctx.connection.error()).toBe(message)
    await until(() => fake.streams.length === 2)
  } finally {
    ctx.dispose()
  }
})

test("a reconnect does not ask the volatile event stream to replay", async () => {
  const fake = server()
  const ctx = setup(fake, 10_000)
  try {
    await until(() => fake.streams.length === 1)
    fake.streams[0].write(`data: ${JSON.stringify(connected)}\n\n`)
    fake.streams[0].write(`id: timeline-event-7\ndata: ${JSON.stringify({ ...connected, id: "evt_2" })}\n\n`)
    await until(() => ctx.events.length === 2)

    fake.streams[0].error(new Error("retry with event id"))
    await until(() => fake.streams.length === 2)
    expect(fake.streams[1].headers.get("last-event-id")).toBeNull()
  } finally {
    ctx.dispose()
  }
})

describe("reconnect backoff", () => {
  beforeEach(() => jest.useFakeTimers())

  afterEach(() => {
    jest.clearAllTimers()
    jest.useRealTimers()
  })

  // Fake timers leave setImmediate real: one turn drains every pending microtask.
  const flush = () => new Promise<void>((resolve) => setImmediate(resolve))

  async function advance(ms: number) {
    jest.advanceTimersByTime(ms)
    await flush()
  }

  test("each failed attempt doubles the wait before the next, up to 30 seconds", async () => {
    const fake = server()
    const ctx = setup(fake, 60_000)
    try {
      await flush()
      expect(fake.streams).toHaveLength(1)
      for (const delay of [1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000]) {
        fake.streams.at(-1)?.close()
        await flush()
        const count = fake.streams.length
        await advance(delay - 1)
        expect(fake.streams).toHaveLength(count)
        await advance(1)
        expect(fake.streams).toHaveLength(count + 1)
      }
    } finally {
      ctx.dispose()
    }
  })

  test("the backoff starts over after a connection that held", async () => {
    const fake = server()
    const ctx = setup(fake, 60_000)
    try {
      await flush()
      fake.streams[0].close()
      await flush()
      await advance(1_000)
      fake.streams[1].close()
      await flush()
      await advance(2_000)
      expect(fake.streams).toHaveLength(3)

      fake.streams[2].write(`data: ${JSON.stringify(connected)}\n\n`)
      await flush()
      expect(ctx.connection.status()).toBe("connected")
      await advance(5_000)
      fake.streams[2].close()
      await flush()
      await advance(999)
      expect(fake.streams).toHaveLength(3)
      await advance(1)
      expect(fake.streams).toHaveLength(4)
    } finally {
      ctx.dispose()
    }
  })

  test("the connect deadline grows with each attempt that times out", async () => {
    const fake = server()
    const ctx = setup(fake, 60_000)
    try {
      await flush()
      for (const [index, deadline, delay] of [
        [0, 2_000, 1_000],
        [1, 4_000, 2_000],
        [2, 8_000, 4_000],
      ]) {
        await advance(deadline - 1)
        expect(fake.streams[index].aborted).toBe(false)
        await advance(1)
        expect(fake.streams[index].aborted).toBe(true)
        await advance(delay)
        expect(fake.streams).toHaveLength(index + 2)
      }
      expect(ctx.connection.internal.history().map((item) => item.data)).toContainEqual({
        status: "disconnected",
        attempt: 3,
        error: "Timed out connecting to server",
      })
    } finally {
      ctx.dispose()
    }
  })

  test("bytes that arrive before server.connected hold the attempt past the connect deadline", async () => {
    const fake = server()
    const ctx = setup(fake, 60_000)
    try {
      await flush()
      await advance(1_500)
      fake.streams[0].write(": padding\n\n")
      await flush()
      await advance(10_000)
      expect(fake.streams).toHaveLength(1)
      expect(fake.streams[0].aborted).toBe(false)

      fake.streams[0].write(`data: ${JSON.stringify(connected)}\n\n`)
      await flush()
      expect(ctx.connection.status()).toBe("connected")
    } finally {
      ctx.dispose()
    }
  })
})
