import { afterEach, beforeEach, describe, expect, jest, test } from "bun:test"
import { createRequestQueue } from "./request-queue"
import type { RequestStallSnapshot } from "./request-queue-machine"

function setup(input?: {
  limit?: number
  slowLimit?: number
  stallMs?: number
  headersTimeoutMs?: number
  setupHeadersTimeoutMs?: number
  prefix?: string
}) {
  const pending: Array<{ url: string; signal: AbortSignal; resolve: () => void }> = []
  const logs: Array<{ message: string; data: RequestStallSnapshot }> = []
  let clock = 0

  const queue = createRequestQueue({
    limit: input?.limit ?? 2,
    slowLimit: input?.slowLimit,
    stallMs: input?.stallMs,
    headersTimeoutMs: input?.headersTimeoutMs,
    setupHeadersTimeoutMs: input?.setupHeadersTimeoutMs,
    prefix: () => input?.prefix ?? "",
    now: () => clock,
    log: (message, data) => logs.push({ message, data }),
    fetch: Object.assign(
      (resource: RequestInfo | URL, init?: RequestInit) =>
        new Promise<Response>((resolve, reject) => {
          const request = new Request(resource, init)
          request.signal.addEventListener("abort", () => reject(request.signal.reason), { once: true })
          pending.push({ url: request.url, signal: request.signal, resolve: () => resolve(new Response("ok")) })
        }),
      { preconnect() {} },
    ),
  })

  // setImmediate stays real under fake timers, so a settle lets promise work finish without moving the clock.
  const settle = () => new Promise<void>((resolve) => setImmediate(resolve))

  return { queue, pending, logs, settle, tick: (ms: number) => (clock += ms) }
}

// The stall watcher and headers deadlines run on fake timers; `tick` moves the injected clock the queue reads.
beforeEach(() => {
  jest.useFakeTimers()
})

afterEach(() => {
  jest.useRealTimers()
})

describe("createRequestQueue", () => {
  test("starts a free slot before the caller continues its synchronous work", async () => {
    const input = setup()
    const response = input.queue.fetch("http://server/api/session")
    expect(input.pending.map((item) => new URL(item.url).pathname)).toEqual(["/api/session"])
    expect(input.queue.inflight()).toBe(1)
    input.pending[0]!.resolve()
    await response
    expect(input.queue.inflight()).toBe(0)
  })

  test("releases a free slot without sending an already-aborted request", async () => {
    const input = setup()
    const controller = new AbortController()
    controller.abort()
    await expect(input.queue.fetch("http://server/api/session", { signal: controller.signal })).rejects.toBeInstanceOf(
      DOMException,
    )
    expect(input.pending).toHaveLength(0)
    expect(input.queue.inflight()).toBe(0)
  })

  test("caps concurrent requests and starts queued ones as slots free up", async () => {
    const input = setup()
    const responses = ["/api/a", "/api/b", "/api/c"].map((path) => input.queue.fetch(`http://server${path}`))
    await input.settle()
    expect(input.pending.map((item) => new URL(item.url).pathname)).toEqual(["/api/a", "/api/b"])
    expect(input.queue.queued()).toBe(1)
    input.pending[0]!.resolve()
    await input.settle()
    expect(input.pending.map((item) => new URL(item.url).pathname)).toEqual(["/api/a", "/api/b", "/api/c"])
    input.pending.forEach((item) => item.resolve())
    await Promise.all(responses)
    expect(input.queue.inflight()).toBe(0)
  })

  test("slow endpoints hold at most their share of slots so small reads go first", async () => {
    const input = setup({ limit: 4, slowLimit: 2 })

    const paths = [
      "/api/vcs?location[directory]=%2Fa",
      "/api/vcs/diff?location[directory]=%2Fa",
      "/api/worktree",
      "/api/session/ses_1",
      "/api/vcsx",
    ]

    const responses = paths.map((path) => input.queue.fetch(`http://server${path}`))
    await input.settle()
    const started = () => input.pending.map((item) => new URL(item.url).pathname)
    // Two slow requests fill the slow share; the worktree read waits while the fast reads jump ahead.
    expect(started()).toEqual(["/api/vcs", "/api/vcs/diff", "/api/session/ses_1", "/api/vcsx"])
    expect(input.queue.inflight()).toBe(4)
    expect(input.queue.queued()).toBe(1)
    // A fast request finishing does not free a slow slot.
    input.pending[2]!.resolve()
    await input.settle()
    expect(started()).toEqual(["/api/vcs", "/api/vcs/diff", "/api/session/ses_1", "/api/vcsx"])
    input.pending[0]!.resolve()
    await input.settle()
    expect(started()).toEqual(["/api/vcs", "/api/vcs/diff", "/api/session/ses_1", "/api/vcsx", "/api/worktree"])
    input.pending.forEach((item) => item.resolve())
    await Promise.all(responses)
    expect(input.queue.inflight()).toBe(0)
  })

  test("writes, then navigation reads, take the next free slot in order without promoting history or indexes", async () => {
    const input = setup({ limit: 1 })

    const requests: [string, string][] = [
      ["GET", "/api/a"],
      ["GET", "/api/b"],
      ["GET", "/api/session/ses_1/message?cursor=older&order=desc"],
      ["GET", "/api/session/ses_1/message?limit=25&before=msg_1"],
      ["GET", "/api/session/ses_1/message?type=user&order=desc"],
      ["GET", "/api/session/ses_1/message?order=asc"],
      ["GET", "/api/session/ses_1/message/msg_1"],
      ["GET", "/api/session?limit=1"],
      ["GET", "/api/session/ses_1/message?limit=40&order=desc"],
      ["POST", "/api/session/ses_1/message"],
      ["GET", "/api/session?limit=2"],
      ["GET", "/api/session/ses_2/message"],
      ["DELETE", "/api/session/ses_2"],
      ["GET", "/api/session/ses_1"],
    ]

    const responses = requests.map(([method, path]) => input.queue.fetch(`http://server${path}`, { method }))
    await input.settle()

    for (const _ of requests) {
      input.pending.at(-1)?.resolve()
      await input.settle()
    }

    expect(input.pending.map((item) => new URL(item.url).pathname + new URL(item.url).search)).toEqual([
      "/api/a",
      "/api/session/ses_1/message",
      "/api/session/ses_2",
      "/api/session?limit=1",
      "/api/session/ses_1/message?limit=40&order=desc",
      "/api/session?limit=2",
      "/api/session/ses_2/message",
      "/api/b",
      "/api/session/ses_1/message?cursor=older&order=desc",
      "/api/session/ses_1/message?limit=25&before=msg_1",
      "/api/session/ses_1/message?type=user&order=desc",
      "/api/session/ses_1/message?order=asc",
      "/api/session/ses_1/message/msg_1",
      "/api/session/ses_1",
    ])
    await Promise.all(responses)
  })

  test("never counts the event stream against the budget", async () => {
    const input = setup({ limit: 1 })
    void input.queue.fetch("http://server/api/session")
    void input.queue.fetch("http://server/api/event")
    await input.settle()
    expect(input.pending.map((item) => new URL(item.url).pathname).toSorted()).toEqual(["/api/event", "/api/session"])
    expect(input.queue.inflight()).toBe(1)
  })

  test("never counts the event stream of a server under a path prefix against the budget", async () => {
    const input = setup({ limit: 1, prefix: "/opencode" })
    void input.queue.fetch("http://server/opencode/api/session")
    void input.queue.fetch("http://server/opencode/api/event")
    await input.settle()
    expect(input.pending.map((item) => new URL(item.url).pathname).toSorted()).toEqual([
      "/opencode/api/event",
      "/opencode/api/session",
    ])
    expect(input.queue.inflight()).toBe(1)
  })

  test("a queued request leaves without being sent as soon as its caller aborts, while every slot stays stuck", async () => {
    const input = setup({ limit: 1, stallMs: 5 })
    const controller = new AbortController()
    void input.queue.fetch("http://server/api/stuck").catch(() => undefined)
    const aborted = input.queue.fetch("http://server/api/second", { signal: controller.signal })
    expect(input.queue.queued()).toBe(1)
    controller.abort()
    await expect(aborted).rejects.toBeInstanceOf(DOMException)
    expect(input.queue.queued()).toBe(0)
    input.tick(1_000)
    jest.advanceTimersByTime(20)
    await input.settle()
    expect(input.logs).toEqual([])
    expect(input.pending.map((item) => new URL(item.url).pathname)).toEqual(["/api/stuck"])
  })

  test("an already-aborted request never joins a full queue", async () => {
    const input = setup({ limit: 1 })
    void input.queue.fetch("http://server/api/stuck").catch(() => undefined)
    await expect(input.queue.fetch("http://server/api/next", { signal: AbortSignal.abort() })).rejects.toBeInstanceOf(
      DOMException,
    )
    expect(input.queue.queued()).toBe(0)
  })

  test("disposing cancels queued and in-flight requests and rejects later ones", async () => {
    const input = setup({ limit: 1 })
    const inflight = input.queue.fetch("http://server/api/a")
    const queued = input.queue.fetch("http://server/api/b")
    input.queue.dispose()
    const errors = await Promise.all([inflight, queued].map((request) => request.catch((cause: unknown) => cause)))
    expect(errors.map((error) => error instanceof DOMException && error.name)).toEqual(["AbortError", "AbortError"])
    expect(input.pending.map((item) => new URL(item.url).pathname)).toEqual(["/api/a"])
    expect(input.queue.inflight()).toBe(0)
    await expect(input.queue.fetch("http://server/api/c")).rejects.toBeInstanceOf(DOMException)
    expect(input.pending).toHaveLength(1)
  })

  test("a request the server never answers times out and frees its slot", async () => {
    const input = setup({ limit: 1, headersTimeoutMs: 10 })
    const dead = input.queue.fetch("http://server/api/dead")
    const next = input.queue.fetch("http://server/api/next")
    expect(input.queue.queued()).toBe(1)
    jest.advanceTimersByTime(9)
    await input.settle()
    expect(input.pending[0]!.signal.aborted).toBe(false)
    jest.advanceTimersByTime(1)
    const error = await dead.catch((cause: unknown) => cause)
    expect(error).toBeInstanceOf(DOMException)
    expect(error instanceof DOMException && error.name).toBe("TimeoutError")
    expect(input.pending.map((item) => new URL(item.url).pathname)).toEqual(["/api/dead", "/api/next"])
    input.pending[1]!.resolve()
    await expect(next).resolves.toBeInstanceOf(Response)
    expect(input.queue.inflight()).toBe(0)
  })

  test("worktree creation gets the setup deadline while other worktree requests keep the normal one", async () => {
    const input = setup({ limit: 4, slowLimit: 4, headersTimeoutMs: 10, setupHeadersTimeoutMs: 200 })
    const create = input.queue.fetch("http://server/api/worktree?location[directory]=%2Fa", { method: "POST" })

    const others = [
      input.queue.fetch("http://server/api/worktree?location[directory]=%2Fa"),
      input.queue.fetch("http://server/api/worktree/refresh?location[directory]=%2Fa", { method: "POST" }),
      input.queue.fetch("http://server/api/worktree?location[directory]=%2Fa", { method: "DELETE" }),
    ]

    jest.advanceTimersByTime(10)
    const errors = await Promise.all(others.map((request) => request.catch((cause: unknown) => cause)))
    expect(errors.map((error) => error instanceof DOMException && error.name)).toEqual([
      "TimeoutError",
      "TimeoutError",
      "TimeoutError",
    ])
    // Past the normal deadline, and up to its own, the create is still on the wire.
    jest.advanceTimersByTime(189)
    await input.settle()
    expect(input.pending[0]!.signal.aborted).toBe(false)
    input.pending[0]!.resolve()
    await expect(create).resolves.toBeInstanceOf(Response)
    expect(input.queue.inflight()).toBe(0)
  })

  test("caller aborts still reach the underlying request", async () => {
    const input = setup({ limit: 1 })
    const controller = new AbortController()
    const request = input.queue.fetch("http://server/api/slow", { signal: controller.signal })
    await input.settle()
    expect(input.pending[0]!.signal.aborted).toBe(false)
    controller.abort()
    expect(input.pending[0]!.signal.aborted).toBe(true)
    await expect(request).rejects.toBeInstanceOf(DOMException)
    expect(input.queue.inflight()).toBe(0)
  })

  test.each([{ native: true }, { native: false }])(
    "caller aborts still reach the response after its headers arrive (native composition: $native)",
    async (item) => {
      const original = Object.getOwnPropertyDescriptor(AbortSignal, "any")

      // Disable native composition without adding a test-only input to the queue.
      if (!item.native) Object.defineProperty(AbortSignal, "any", { value: undefined, configurable: true })

      try {
        const input = setup({ limit: 1 })
        const controller = new AbortController()
        const response = input.queue.fetch("http://server/api/slow-body", { signal: controller.signal })
        input.pending[0]!.resolve()
        await response
        expect(input.queue.inflight()).toBe(0)

        const reason = new DOMException("Cancelled response body", "AbortError")
        controller.abort(reason)
        expect(input.pending[0]!.signal.aborted).toBe(true)
        expect(input.pending[0]!.signal.reason).toBe(reason)
      } finally {
        if (!item.native) {
          // oxlint-disable-next-line no-restricted-globals -- restore the exact own/inherited API shape after simulation
          Reflect.deleteProperty(AbortSignal, "any")

          if (original) Object.defineProperty(AbortSignal, "any", original)
        }
      }
    },
  )

  test("a burst that drains promptly is not thrashing", async () => {
    const input = setup({ stallMs: 5 })
    const responses = Array.from({ length: 12 }, (_, index) => input.queue.fetch(`http://server/api/${index}`))
    await input.settle()
    expect(input.queue.queued()).toBe(10)

    // Drain two at a time before the stall threshold elapses.
    for (let round = 0; round < 6; round++) {
      input.pending.splice(0).forEach((item) => item.resolve())
      await input.settle()
    }

    await Promise.all(responses)
    jest.advanceTimersByTime(20)
    await input.settle()
    expect(input.logs).toEqual([])
  })

  test("logs what is in flight and queued once per burst after requests stall", async () => {
    const input = setup({ stallMs: 5 })
    input.queue.fetch("http://server/api/worktree?location[directory]=%2Fa").catch(() => undefined)
    input.tick(50)
    input.queue.fetch("http://server/api/worktree?location[directory]=%2Fb").catch(() => undefined)
    input.tick(50)
    input.queue.fetch("http://server/api/worktree?location[directory]=%2Fc").catch(() => undefined)
    input.tick(100)
    input.queue.fetch("http://server/api/info").catch(() => undefined)
    expect(input.logs).toEqual([])
    input.tick(2_000)
    jest.advanceTimersByTime(20)
    await input.settle()
    expect(input.logs).toEqual([
      {
        message: "server thrashing detected",
        data: {
          limit: 2,
          inflight: [
            { method: "GET", url: "http://server/api/worktree?location[directory]=%2Fa", ms: 2_200 },
            { method: "GET", url: "http://server/api/worktree?location[directory]=%2Fb", ms: 2_150 },
          ],
          queued: [
            { method: "GET", url: "http://server/api/worktree?location[directory]=%2Fc", ms: 2_100 },
            { method: "GET", url: "http://server/api/info", ms: 2_000 },
          ],
        },
      },
    ])
    // Still stalled within the rate limit: no repeat.
    input.tick(2_000)
    jest.advanceTimersByTime(20)
    await input.settle()
    expect(input.logs).toHaveLength(1)
    input.tick(10_000)
    jest.advanceTimersByTime(20)
    await input.settle()
    expect(input.logs).toHaveLength(2)
  })
})
