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

it.live("waits for a cold Location's plugins before dispatching RPC", () =>
  Effect.gen(function* () {
    const directory = yield* tmpdirScoped()
    const context = yield* Layer.build(
      createEmbeddedRoutes({
        database: { path: ":memory:" },
        models: { fetch: false },
        config: { directory: directory.path, project: false, content: "{}" },
        fs: { filewatcher: false },
      }).pipe(Layer.provide(HttpServer.layerServices)),
    )

    const gate = yield* Deferred.make<void>()
    const sdk = Context.get(context, SdkPlugins.Service)
    yield* sdk.register(
      define({
        id: "cold-rpc",
        effect: (ctx) =>
          Effect.gen(function* () {
            // Hold activation open: the RPC below must wait for this registration.
            yield* Deferred.await(gate)
            yield* ctx.rpc.register(Cold, { ping: () => Effect.succeed("pong") }).pipe(Effect.asVoid, Effect.orDie)
          }),
      }),
    )

    const handler = Context.get(context, HttpRouter.HttpRouter)
      .asHttpEffect()
      .pipe(HttpEffect.toWebHandlerWith(context))
    const url = new URL("/api/rpc/cold/ping", "http://opencode.local")
    url.searchParams.set("location[directory]", directory.path)
    const request = () =>
      Effect.promise(() =>
        handler(
          new Request(url, {
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify({ input: "hello" }),
          }),
        ),
      )

    const fiber = yield* Effect.forkChild(request())
    yield* Effect.sleep("250 millis")
    // Still waiting for the plugin to finish activating, not answered with rpc.unavailable.
    const early = yield* Fiber.join(fiber).pipe(Effect.timeoutOption("150 millis"))
    expect(Option.isNone(early)).toBe(true)

    yield* Deferred.succeed(gate, undefined)
    const response = yield* Fiber.join(fiber)
    expect(response.status).toBe(200)
    expect(yield* Effect.promise(() => response.json())).toEqual({ output: "pong" })
  }),
)

it.live("a cancelled RPC caller does not cancel plugin activation", () =>
  Effect.gen(function* () {
    const directory = yield* tmpdirScoped()
    const context = yield* Layer.build(
      createEmbeddedRoutes({
        database: { path: ":memory:" },
        models: { fetch: false },
        config: { directory: directory.path, project: false, content: "{}" },
        fs: { filewatcher: false },
      }).pipe(Layer.provide(HttpServer.layerServices)),
    )

    const gate = yield* Deferred.make<void>()
    let setups = 0
    const sdk = Context.get(context, SdkPlugins.Service)
    yield* sdk.register(
      define({
        id: "cold-rpc",
        effect: (ctx) =>
          Effect.gen(function* () {
            setups++
            yield* Deferred.await(gate)
            yield* ctx.rpc.register(Cold, { ping: () => Effect.succeed("pong") }).pipe(Effect.asVoid, Effect.orDie)
          }),
      }),
    )

    const handler = Context.get(context, HttpRouter.HttpRouter)
      .asHttpEffect()
      .pipe(HttpEffect.toWebHandlerWith(context))
    const url = new URL("/api/rpc/cold/ping", "http://opencode.local")
    url.searchParams.set("location[directory]", directory.path)
    const request = () =>
      Effect.promise(() =>
        handler(
          new Request(url, {
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify({ input: "hello" }),
          }),
        ),
      )

    const fiber = yield* Effect.forkChild(request())
    yield* Effect.sleep("250 millis")
    yield* Fiber.interrupt(fiber)
    yield* Deferred.succeed(gate, undefined)
    yield* Effect.sleep("250 millis")

    const response = yield* request()
    expect(response.status).toBe(200)
    expect(setups).toBe(1)
  }),
)
