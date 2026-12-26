import { expect } from "bun:test"
import { SdkPlugins } from "@opencode/core/plugin/sdk"
import { define } from "@opencode/plugin/effect/plugin"
import { Rpc } from "@opencode/schema/rpc"
import { Context, Deferred, Effect, Fiber, Layer, Option, Schema } from "effect"
import { HttpEffect, HttpRouter, HttpServer } from "effect/http"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { createEmbeddedRoutes } from "../src/routes"

const Cold = Rpc.define({
  id: "cold",
  methods: {
    ping: { input: Schema.String, output: Schema.String },
  },
  events: {},
})

const setupRoutes = Effect.fnUntraced(function* () {
  const directory = yield* tmpdirScoped()
  const context = yield* Layer.build(
    createEmbeddedRoutes({
      database: { path: ":memory:" },
      models: { fetch: false },
      config: { directory: directory.path, project: false, content: "{}" },
      fs: { filewatcher: false },
    }).pipe(Layer.provide(HttpServer.layerServices)),
  )
  const handler = Context.get(context, HttpRouter.HttpRouter)
    .asHttpEffect()
    .pipe(HttpEffect.toWebHandlerWith(context))
  const url = new URL("/api/rpc/cold/ping", "http://opencode.local")
  url.searchParams.set("location[directory]", directory.path)
  const sdk = Context.get(context, SdkPlugins.Service)
  return { directory, sdk, handler, url }
})

it.live("waits for a cold Location's plugins before dispatching RPC", () =>
  Effect.gen(function* () {
    const { sdk, handler, url } = yield* setupRoutes()
    const started = yield* Deferred.make<void>()
    const gate = yield* Deferred.make<void>()
    yield* sdk.register(
      define({
        id: "cold-rpc",
        effect: (ctx) =>
          Effect.gen(function* () {
            yield* Deferred.succeed(started, undefined)
            // Hold activation open: the RPC below must wait for this registration.
            yield* Deferred.await(gate)
            yield* ctx.rpc.register(Cold, { ping: () => Effect.succeed("pong") }).pipe(Effect.asVoid, Effect.orDie)
          }),
      }),
    )

    const request = () =>
      Effect.promise((signal) =>
        handler(
          new Request(url, {
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify({ input: "hello" }),
            signal,
          }),
        ),
      )

    const fiber = yield* Effect.forkChild(request())
    // Let activation proceed; the RPC can only answer 200 once the plugin has
    // registered its method. No wall-clock guess is needed for that contract.
    yield* Deferred.succeed(gate, undefined)

    const response = yield* Fiber.join(fiber)
    expect(response.status).toBe(200)
    expect(yield* Effect.promise(() => response.json())).toEqual({ output: "pong" })
  }),
  30_000,
)

it.live("aborting the RPC caller aborts its request but not the Location's activation", () =>
  Effect.gen(function* () {
    const { sdk, handler, url } = yield* setupRoutes()
    const started = yield* Deferred.make<void>()
    const registered = yield* Deferred.make<void>()
    const gate = yield* Deferred.make<void>()
    let setups = 0
    yield* sdk.register(
      define({
        id: "cold-rpc",
        effect: (ctx) =>
          Effect.gen(function* () {
            setups++
            yield* Deferred.succeed(started, undefined)
            yield* Deferred.await(gate)
            yield* ctx.rpc.register(Cold, { ping: () => Effect.succeed("pong") }).pipe(Effect.asVoid, Effect.orDie)
            yield* Deferred.succeed(registered, undefined)
          }),
      }),
    )

    let settleRequest: (aborted: boolean) => void = () => undefined
    const requestSettled = new Promise<boolean>((resolve) => (settleRequest = resolve))
    const request = () =>
      Effect.promise(async (signal) => {
        try {
          return await handler(
            new Request(url, {
              method: "POST",
              headers: { "content-type": "application/json" },
              body: JSON.stringify({ input: "hello" }),
              signal,
            }),
          )
        } finally {
          settleRequest(signal.aborted)
        }
      })

    const fiber = yield* Effect.forkChild(request())
    yield* Deferred.await(started).pipe(Effect.timeout("5 seconds"))
    yield* Fiber.interrupt(fiber)

    // The abort reaches the in-process HTTP request: its promise settles and its signal was aborted.
    const aborted = yield* Effect.promise(() => requestSettled).pipe(Effect.timeoutOption("5 seconds"))
    expect(Option.getOrThrow(aborted)).toBe(true)

    yield* Deferred.succeed(gate, undefined)
    // Activation belongs to the Location, not to the cancelled request.
    yield* Deferred.await(registered).pipe(Effect.timeout("5 seconds"))
    const response = yield* Effect.promise((signal) =>
      handler(
        new Request(url, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ input: "hello" }),
          signal,
        }),
      ),
    )
    expect(response.status).toBe(200)
    expect(setups).toBe(1)
  }),
  30_000,
)

