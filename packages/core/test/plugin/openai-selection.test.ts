import path from "path"
import { expect } from "bun:test"
import { Context, Deferred, Effect, Fiber, Layer, Schema, Stream } from "effect"
import { TestClock } from "effect/testing"
import { Document, Info } from "@opencode/schema/config"
import { Config } from "@opencode/core/config"
import { Bus } from "@opencode/core/bus"
import { Credential } from "@opencode/core/credential"
import { Database } from "@opencode/core/database/database"
import { Integration } from "@opencode/core/integration"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { PluginInternal } from "@opencode/core/plugin/internal"
import { OpenAISelection } from "@opencode/core/plugin/provider/openai-selection"
import { Provider } from "@opencode/core/provider"
import { tmpdirScoped } from "../fixture/tmpdir"
import { advance, drain } from "../lib/clock"
import { it } from "../lib/effect"
import { waitUntil } from "../lib/eventually"
import { makePluginTestLayer } from "./fixture"

const integrationID = Integration.ID.make("openai")
const credential = (accountID: string) =>
  Credential.OAuth.make({
    type: "oauth",
    methodID: Integration.MethodID.make("chatgpt-browser"),
    access: "fake-access",
    refresh: "fake-refresh",
    expires: 4_000_000_000_000,
    metadata: { accountID },
  })

const fixture = Effect.fn(function* (
  storage: "file" | "memory" = "file",
  sample: "normal" | "block" | "fail" = "normal",
) {
  const tmp = yield* tmpdirScoped()
  const entered = yield* Deferred.make<void>()
  const release = yield* Deferred.make<void>()
  const paused = yield* Deferred.make<void>()
  const resume = yield* Deferred.make<void>()
  const failed = yield* Deferred.make<void>()
  const control = { sample, pause: false, fail: false, calls: 0 }
  const routes: (string | undefined)[] = []
  let selection: OpenAISelection.Interface
  const layer = makePluginTestLayer(undefined, undefined, [
    Database.node.replace(
      Database.configured({ path: storage === "memory" ? ":memory:" : path.join(tmp.path, "selection.db") }),
    ),
    Credential.node.replace(
      Credential.node.mapLayer((base) =>
        Layer.effect(
          Credential.Service,
          Effect.map(Credential.Service, (credentials) =>
            Credential.Service.of({
              ...credentials,
              list: (id, options) =>
                Effect.gen(function* () {
                  if (options?.selectedOnly && control.sample !== "normal") {
                    yield* Deferred.succeed(entered, undefined)
                    if (control.sample === "fail") return yield* Effect.die("synthetic sample failure")
                    yield* Deferred.await(release)
                  }
                  return yield* credentials.list(id, options)
                }),
            }),
          ),
        ).pipe(Layer.provide(base)),
      ),
    ),
    Provider.node.replace(
      Provider.node.mapLayer((base) =>
        Layer.effect(
          Provider.Service,
          Effect.map(Provider.Service, (provider) =>
            Provider.Service.of({
              ...provider,
              reload: (apply) => {
                if (!apply) return provider.reload()
                return Effect.gen(function* () {
                  control.calls++
                  if (control.pause) {
                    control.pause = false
                    yield* Deferred.succeed(paused, undefined)
                    yield* Deferred.await(resume)
                  }
                  if (control.fail) {
                    control.fail = false
                    apply() // Notification may fail after the new input has already been applied.
                    yield* Deferred.succeed(failed, undefined)
                    return yield* Effect.die("synthetic notification failure")
                  }
                  yield* provider.reload(() => {
                    apply()
                    routes.push(selection.current()?.account)
                  })
                })
              },
            }),
          ),
        ).pipe(Layer.provide(base)),
      ),
    ),
  ])
  const context = yield* Layer.build(Layer.fresh(layer))
  selection = Context.get(context, OpenAISelection.Service)
  return {
    context,
    selection,
    credentials: Context.get(context, Credential.Service),
    catalog: Context.get(context, Provider.Service),
    control,
    entered,
    release,
    paused,
    resume,
    failed,
    routes,
  }
})

it.effect("does not wait for a blocked first sample to build or read the catalog", () =>
  Effect.gen(function* () {
    const f = yield* fixture("file", "block")
    const refresh = yield* f.selection.refresh.pipe(Effect.forkScoped({ startImmediately: true }))
    yield* Deferred.await(f.entered)
    expect(f.selection.current()).toBeUndefined()
    yield* f.catalog.transform((editor) => editor.update(Provider.ID.openai, () => {}))
    expect(yield* f.catalog.get(Provider.ID.openai)).toBeDefined()
    yield* Deferred.succeed(f.release, undefined)
    yield* Fiber.join(refresh)
    yield* advance(() => f.selection.current() !== undefined)
    expect(f.selection.current()?.capped).toBe(false)
  }),
)

for (const storage of ["file", "memory"] as const) {
  it.effect(`applies a local selected value change without a switched event (${storage})`, () =>
    Effect.gen(function* () {
      const f = yield* fixture(storage)
      const value = (orgID: string) =>
        Credential.OAuth.make({ ...credential("same-header"), metadata: { accountID: "same-header", orgID } })
      const saved = yield* f.credentials.create({ integrationID, value: value("allowed") })
      yield* f.selection.refresh
      yield* waitUntil(Effect.sync(() => f.selection.current()?.account === "allowed"))
      yield* f.catalog.transform((editor) => editor.update(Provider.ID.openai, () => {}))
      const host = yield* PluginHost.make(Context.get(f.context, Plugin.Service), "test").pipe(
        Effect.provide(f.context),
      )
      const policy = new Document({
        type: "document",
        info: Schema.decodeUnknownSync(Info)({
          policies: [{ action: "integration.use", effect: "deny", resource: "openai#denied" }],
        }),
      })
      yield* PluginInternal.policy.effect(host).pipe(
        Effect.provide(Config.testLayer([policy])),
        Effect.provide(f.context),
      )
      expect(yield* f.catalog.get(Provider.ID.openai)).toBeDefined()
      expect(f.selection.current()?.codex?.accountID).toBe("same-header")
      let switched = 0
      yield* Context.get(f.context, Bus.Service)
        .subscribe(Credential.Event.Switched)
        .pipe(
          Stream.runForEach(() => Effect.sync(() => switched++)),
          Effect.forkScoped({ startImmediately: true }),
        )
      yield* f.credentials.update(saved.id, { value: value("denied") })
      yield* waitUntil(
        f.catalog
          .get(Provider.ID.openai)
          .pipe(Effect.map((provider) => f.selection.current()?.account === "denied" && provider === undefined)),
      )
      expect(f.selection.current()?.codex?.accountID).toBe("same-header")
      expect(switched).toBe(0)
    }),
  )
}

it.effect("keeps independent account policy on failed sampling and recovers on success", () =>
  Effect.gen(function* () {
    const f = yield* fixture("file", "fail")
    yield* f.credentials.create({ integrationID, value: credential("synthetic-denied") })
    yield* f.selection.refresh
    expect(yield* Deferred.isDone(f.entered)).toBe(true)
    expect(f.selection.current()).toBeUndefined()
    yield* f.catalog.transform((editor) => editor.update(Provider.ID.openai, () => {}))
    const host = yield* PluginHost.make(Context.get(f.context, Plugin.Service), "test").pipe(Effect.provide(f.context))
    const policy = new Document({
      type: "document",
      info: Schema.decodeUnknownSync(Info)({
        policies: [{ action: "integration.use", effect: "deny", resource: "openai#synthetic-denied" }],
      }),
    })
    yield* PluginInternal.policy.effect(host).pipe(
      Effect.provide(Config.testLayer([policy])),
      Effect.provide(f.context),
    )
    expect(yield* f.catalog.get(Provider.ID.openai)).toBeUndefined()
    f.control.sample = "normal"
    yield* f.selection.refresh
    yield* advance(() => f.selection.current()?.account === "synthetic-denied")
    expect(yield* f.catalog.get(Provider.ID.openai)).toBeUndefined()
  }),
)

it.effect("coalesces paused notifications to the latest selection and retries failures", () =>
  Effect.gen(function* () {
    const f = yield* fixture()
    yield* f.selection.refresh
    f.routes.length = 0
    f.control.pause = true
    yield* f.credentials.create({ integrationID, value: credential("first") })
    yield* Deferred.await(f.paused)
    yield* f.credentials.create({ integrationID, value: credential("intermediate") })
    yield* drain
    yield* f.credentials.create({ integrationID, value: credential("latest") })
    yield* drain
    yield* Deferred.succeed(f.resume, undefined)
    yield* advance(() => f.selection.current()?.account === "latest")
    expect(f.routes).toEqual(["first", "latest"])

    f.control.fail = true
    const before = f.control.calls
    yield* f.credentials.create({ integrationID, value: credential("retry") })
    yield* Deferred.await(f.failed)
    yield* drain
    yield* TestClock.adjust("2 seconds")
    yield* advance(() => f.selection.current()?.account === "retry")
    expect(f.control.calls).toBeGreaterThanOrEqual(before + 2)
    expect(f.routes.at(-1)).toBe("retry")
  }),
)
