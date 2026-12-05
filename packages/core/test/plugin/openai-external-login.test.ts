import path from "path"
import { expect } from "bun:test"
import { Context, Effect, Layer, Schema, Stream } from "effect"
import { TestClock } from "effect/testing"
import { Document, Info } from "@opencode/schema/config"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { Credential } from "@opencode/core/credential"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Integration } from "@opencode/core/integration"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { PluginInternal } from "@opencode/core/plugin/internal"
import { OpenAIPlugin } from "@opencode/core/plugin/provider/openai"
import { OpenAIContextCapsPlugin } from "@opencode/core/plugin/provider/openai-context-caps"
import { Provider } from "@opencode/core/provider"
import { tmpdirScoped } from "../fixture/tmpdir"
import { drain } from "../lib/clock"
import { it } from "../lib/effect"
import { waitUntil } from "../lib/eventually"
import { makePluginTestLayer } from "./fixture"

const openai = Integration.ID.make("openai")
const modelID = Model.ID.make("gpt-5.6-sol")
const publicURL = "https://api.openai.com/v1"
const codexURL = "https://chatgpt.com/backend-api/codex"
const key = () => Credential.Key.make({ type: "key", key: "fake-key" })
const oauth = (accountID: string, orgID?: string) =>
  Credential.OAuth.make({
    type: "oauth",
    methodID: Integration.MethodID.make("chatgpt-browser"),
    access: "fake-access",
    refresh: "fake-refresh",
    expires: 4_000_000_000_000,
    metadata: { accountID, ...(orgID ? { orgID } : {}) },
  })
const graph = (file: string) =>
  makePluginTestLayer(undefined, undefined, [Database.node.replace(Database.configured({ path: file }))])
const writer = (file: string) =>
  AppNodeBuilder.build(Credential.node, [Database.node.replace(Database.configured({ path: file }))])

const boot = (policy = false) =>
  Effect.gen(function* () {
    const catalog = yield* Provider.Service
    yield* catalog.transform((editor) => {
      editor.update(Provider.ID.openai, (item) => {
        item.package = "@opencode/ai/providers/openai"
        item.settings = { ...item.settings, baseURL: publicURL }
      })
      editor.models.update(Provider.ID.openai, modelID, (model) => {
        model.limit = { context: 1_050_000, input: 922_000, output: 128_000 }
      })
    })
    const plugin = yield* Plugin.Service
    const host = yield* PluginHost.make(plugin, "test")
    yield* OpenAIPlugin.effect(host)
    yield* OpenAIContextCapsPlugin.effect(host)
    if (policy) {
      const document = new Document({
        type: "document",
        info: Schema.decodeUnknownSync(Info)({
          policies: [
            { action: "integration.use", effect: "deny", resource: "*" },
            { action: "integration.use", effect: "allow", resource: "openai#allowed" },
          ],
        }),
      })
      yield* PluginInternal.policy.effect(host).pipe(Effect.provide(Config.testLayer([document])))
    }
    return catalog
  })

const snapshot = Effect.gen(function* () {
  const catalog = yield* Provider.Service
  const models = yield* Model.Service
  const provider = yield* catalog.get(Provider.ID.openai)
  const model = yield* models.get(Provider.ID.openai, modelID)
  return {
    baseURL: provider?.settings?.baseURL,
    headers: ["originator", "chatgpt-account-id", "x-codex-beta-features"].map((name) =>
      Object.hasOwn(provider?.headers ?? {}, name),
    ),
    input: model?.limit.input,
  }
})

it.effect("reconciles an externally selected Codex credential", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const file = path.join(tmp.path, "credentials.db")
    const warm = yield* Layer.build(Layer.fresh(graph(file)))
    const local = Context.get(warm, Credential.Service)
    const initial = yield* local.create({ integrationID: openai, value: key() })
    yield* boot().pipe(Effect.provide(warm))
    const bus = Context.get(warm, Bus.Service)
    const switches: string[] = []
    yield* bus.subscribe(Credential.Event.Switched).pipe(
      Stream.runForEach((event) => Effect.sync(() => switches.push(event.data.integrationID))),
      Effect.forkScoped({ startImmediately: true }),
    )
    yield* drain
    expect(yield* snapshot.pipe(Effect.provide(warm))).toEqual({
      baseURL: publicURL,
      headers: [false, false, false],
      input: 922_000,
    })
    const remote = Context.get(yield* Layer.build(Layer.fresh(writer(file))), Credential.Service)
    const selected = yield* remote.create({ integrationID: openai, value: oauth("allowed") })
    expect((yield* local.list(openai)).at(-1)?.id).toBe(selected.id)
    yield* TestClock.adjust("2 seconds")
    yield* drain
    const captured = yield* snapshot.pipe(Effect.provide(warm))
    expect(switches).toEqual([])
    const cold = yield* Layer.build(Layer.fresh(graph(file)))
    yield* boot().pipe(Effect.provide(cold))
    const control = yield* snapshot.pipe(Effect.provide(cold))
    expect(control).toEqual({ baseURL: codexURL, headers: [true, true, true], input: 272_000 })
    expect(captured).toEqual(control)

    yield* local.activate(initial.id)
    yield* waitUntil(
      snapshot.pipe(
        Effect.provide(warm),
        Effect.map((value) => value.baseURL === publicURL),
      ),
    )
    expect(yield* snapshot.pipe(Effect.provide(warm))).toEqual({
      baseURL: publicURL,
      headers: [false, false, false],
      input: 922_000,
    })
    expect(switches).toEqual(["openai"])
    yield* TestClock.adjust("2 seconds")
    yield* drain
    expect(switches).toEqual(["openai"])
  }),
)

it.effect("enforces account policy across external and local selection changes", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const file = path.join(tmp.path, "policy.db")
    const remote = Context.get(yield* Layer.build(Layer.fresh(writer(file))), Credential.Service)
    const allowed = yield* remote.create({ integrationID: openai, value: oauth("allowed") })
    // The policy cache still knows the allowed account when the outside writer selects this accountless key.
    const denied = yield* remote.create({ integrationID: openai, value: key(), activate: false })
    const warm = yield* Layer.build(Layer.fresh(graph(file)))
    const catalog = yield* boot(true).pipe(Effect.provide(warm))
    expect((yield* catalog.get(Provider.ID.openai))?.settings?.baseURL).toBe(codexURL)
    const bus = Context.get(warm, Bus.Service)
    const notifications: (string | undefined)[] = []
    yield* bus.subscribe(Provider.Event.Updated).pipe(
      Stream.runForEach(() =>
        catalog
          .get(Provider.ID.openai)
          .pipe(Effect.tap((provider) => Effect.sync(() => notifications.push(provider?.settings?.baseURL)))),
      ),
      Effect.provide(warm),
      Effect.forkScoped({ startImmediately: true }),
    )
    yield* drain
    yield* remote.update(allowed.id, { value: oauth("allowed", "denied") })
    yield* TestClock.adjust("2 seconds")
    yield* drain
    const sameID = yield* catalog.get(Provider.ID.openai)
    yield* remote.update(allowed.id, { value: oauth("allowed") })
    yield* TestClock.adjust("2 seconds")
    yield* drain
    expect((yield* catalog.get(Provider.ID.openai))?.settings?.baseURL).toBe(codexURL)
    notifications.length = 0
    yield* remote.activate(denied.id)
    yield* TestClock.adjust("2 seconds")
    yield* drain
    const captured = yield* catalog.get(Provider.ID.openai)
    const observed = [...notifications]
    const cold = yield* Layer.build(Layer.fresh(graph(file)))
    const coldCatalog = yield* boot(true).pipe(Effect.provide(cold))
    expect(yield* coldCatalog.get(Provider.ID.openai)).toBeUndefined()
    const local = Context.get(warm, Credential.Service)
    yield* local.activate(allowed.id)
    yield* waitUntil(
      catalog.get(Provider.ID.openai).pipe(Effect.map((provider) => provider?.settings?.baseURL === codexURL)),
    )
    yield* local.activate(denied.id)
    yield* waitUntil(catalog.get(Provider.ID.openai).pipe(Effect.map((provider) => provider === undefined)))
    expect(captured).toBeUndefined()
    expect(sameID).toBeUndefined()
    expect(observed.length).toBeGreaterThan(0)
    expect(observed).not.toContain(publicURL)
  }),
)
