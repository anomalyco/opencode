import { expect } from "bun:test"
import { fullGC, heapStats } from "bun:jsc"
import { Effect, Layer } from "effect"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { testEffect } from "../../core/test/lib/effect"
import { OpenCode } from "../src/effect"
import { OwnedFetch } from "../src/internal/fetch"

const it = testEffect(Layer.empty)

it.live("releases completed embedded requests while the host stays open", () =>
  Effect.gen(function* () {
    const directory = yield* tmpdirScoped()
    const client = yield* OpenCode.create({
      app: { version: "request-retention-test" },
      config: { directory: directory.path, project: false, content: "{}" },
      events: { persist: true },
      models: { fetch: false },
      fs: { filewatcher: false },
    })

    fullGC()
    const before = heapStats().objectTypeCounts.Request ?? 0
    for (let index = 0; index < 200; index++) {
      expect((yield* client.server.info()).version).toBe("request-retention-test")
    }

    // Completed response cleanup crosses an event-loop turn in the embedded transport.
    yield* Effect.promise(() => new Promise((resolve) => setImmediate(resolve)))
    fullGC()
    expect((heapStats().objectTypeCounts.Request ?? 0) - before).toBeLessThan(20)
  }),
)

it.live("releases failed embedded requests while the host and caller signal stay open", () =>
  Effect.promise(async () => {
    const caller = new AbortController()
    const requests: WeakRef<Request>[] = []
    const transport = OwnedFetch.make(
      async (request) => {
        requests.push(new WeakRef(request))
        request.signal.addEventListener("abort", () => void request.url)
        throw new Error("handler failed")
      },
      async () => {},
    )

    for (let index = 0; index < 120; index++) {
      expect(
        await transport
          .fetch(`http://opencode.local/${index}`, { signal: caller.signal })
          .catch((cause: unknown) => cause),
      ).toMatchObject({
        message: "handler failed",
      })
    }

    await new Promise((resolve) => setImmediate(resolve))
    fullGC()
    expect(caller.signal.aborted).toBe(false)
    expect(requests.filter((ref) => ref.deref() !== undefined).length).toBeLessThanOrEqual(3)
    await transport.close()
  }),
)

it.live("keeps caller abort and host shutdown wired to active requests", () =>
  Effect.promise(async () => {
    const seen: unknown[] = []
    let disposed = false
    const transport = OwnedFetch.make(
      async (request) => {
        await new Promise<void>((resolve) => {
          request.signal.addEventListener(
            "abort",
            () => {
              seen.push(request.signal.reason)
              resolve()
            },
            { once: true },
          )
        })
        return new Response("aborted")
      },
      async () => {
        disposed = true
      },
    )
    const controller = new AbortController()
    const first = transport.fetch("http://opencode.local/", { signal: controller.signal })
    controller.abort("caller")
    expect(await first.catch((error: unknown) => error)).toBe("caller")

    const second = transport.fetch("http://opencode.local/")
    const closed = transport.close()
    const failure = await second.catch((error: unknown) => error)
    expect(failure).toBeInstanceOf(Error)
    expect(failure).toMatchObject({ message: "OpenCode host is closed" })
    await closed
    expect(disposed).toBe(true)
    expect(seen).toEqual(["caller", failure])
  }),
)

it.live("cancels an open response body on host shutdown before disposing the handler", () =>
  Effect.promise(async () => {
    const cancelled = Promise.withResolvers<unknown>()
    let disposed = false
    const transport = OwnedFetch.make(
      async () =>
        new Response(
          new ReadableStream({
            cancel(reason) {
              cancelled.resolve(reason)
            },
          }),
        ),
      async () => {
        disposed = true
      },
    )

    const response = await transport.fetch("http://opencode.local/stream")
    const reading = response.body!.getReader().read()
    const closing = transport.close()
    const reason = await cancelled.promise

    expect(reason).toBeInstanceOf(Error)
    expect(reason).toMatchObject({ message: "OpenCode host is closed" })
    expect(await reading.catch((cause: unknown) => cause)).toBe(reason)
    await closing
    expect(disposed).toBe(true)
  }),
)

it.live("rejects and allows close() to resolve cleanly when handler throws synchronously", () =>
  Effect.promise(async () => {
    let disposed = false
    const transport = OwnedFetch.make(
      () => {
        throw new Error("sync boom")
      },
      async () => {
        disposed = true
      },
    )

    const failure = await transport.fetch("http://opencode.local/sync").catch((cause: unknown) => cause)
    expect(failure).toBeInstanceOf(Error)
    expect(failure).toMatchObject({ message: "sync boom" })

    await transport.close()
    expect(disposed).toBe(true)
  }),
)

it.live("cancels a late-resolving response body when aborted before headers settle", () =>
  Effect.promise(async () => {
    const headers = Promise.withResolvers<Response>()
    const cancelled = Promise.withResolvers<unknown>()
    const cancelDone = Promise.withResolvers<void>()
    let disposed = false
    const transport = OwnedFetch.make(
      () => headers.promise,
      async () => {
        disposed = true
      },
    )

    const controller = new AbortController()
    const fetching = transport.fetch("http://opencode.local/event", { signal: controller.signal })
    controller.abort("caller-abort")
    expect(await fetching.catch((cause: unknown) => cause)).toBe("caller-abort")

    const closing = transport.close()
    headers.resolve(
      new Response(
        new ReadableStream({
          cancel(reason) {
            cancelled.resolve(reason)
            return cancelDone.promise
          },
        }),
      ),
    )

    expect(await cancelled.promise).toBe("caller-abort")
    await Promise.resolve()
    expect(disposed).toBe(false)

    cancelDone.resolve()
    await closing
    expect(disposed).toBe(true)
  }),
)

it.live("settles close cleanly when late response body cancellation fails or body is locked", () =>
  Effect.promise(async () => {
    const failingHeaders = Promise.withResolvers<Response>()
    const lockedHeaders = Promise.withResolvers<Response>()
    const cancelFailed = Promise.withResolvers<unknown>()
    let disposed = false
    const responses = [failingHeaders.promise, lockedHeaders.promise]
    const transport = OwnedFetch.make(
      () => responses.shift()!,
      async () => {
        disposed = true
      },
    )

    const failingController = new AbortController()
    const failingFetch = transport.fetch("http://opencode.local/fail-cancel", { signal: failingController.signal })
    failingController.abort("cancel-error")
    expect(await failingFetch.catch((cause: unknown) => cause)).toBe("cancel-error")

    const lockedController = new AbortController()
    const lockedFetch = transport.fetch("http://opencode.local/locked", { signal: lockedController.signal })
    lockedController.abort("locked-stream")
    expect(await lockedFetch.catch((cause: unknown) => cause)).toBe("locked-stream")

    const closing = transport.close()

    failingHeaders.resolve(
      new Response(
        new ReadableStream({
          cancel(reason) {
            cancelFailed.resolve(reason)
            return Promise.reject(new Error("cancel boom"))
          },
        }),
      ),
    )

    const lockedResponse = new Response(new ReadableStream())
    lockedResponse.body!.getReader()
    lockedHeaders.resolve(lockedResponse)

    expect(await cancelFailed.promise).toBe("cancel-error")
    await closing
    expect(disposed).toBe(true)
  }),
)
