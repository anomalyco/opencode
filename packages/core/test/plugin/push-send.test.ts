import { beforeEach, expect } from "bun:test"
import { createDecipheriv, createECDH, hkdfSync } from "node:crypto"
import { Effect } from "effect"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { PluginPromise } from "@opencode/core/plugin/promise"
import { PushCrypto } from "@opencode/core/push/crypto"
import { PushList } from "@opencode/core/push/list"
import { Push } from "@opencode/schema/push"
import { Session } from "@opencode/schema/session"
import { LayerNodePlatform } from "@opencode/util/effect/app-node-platform"
import { testEffect } from "../lib/effect"
import { waitUntil } from "../lib/eventually"
import { makePluginTestLayer } from "./fixture"

let boxes: string[] = []

const relay = async (input: Request | string | URL, init?: RequestInit) => {
  const text = input instanceof Request ? await input.text() : String(init?.body)
  boxes.push(JSON.parse(text).box)
  return new Response('{"status":"accepted"}', { status: 202 })
}

const it = testEffect(
  makePluginTestLayer(undefined, undefined, [LayerNodePlatform.httpFetch.replace(LayerNodePlatform.fetchLayer(relay))]),
)

beforeEach(() => {
  boxes = []
})

const id = "00000000-0000-4000-8000-000000000001"

const phone = Effect.fn(function* () {
  const list = yield* PushList.Service
  const keys = createECDH("prime256v1")
  keys.generateKeys()
  const registered = yield* list.register(Push.DeviceID.make(id), {
    callbackURL: "https://relay.example.com/v2/notify/ok",
    expiresAt: Date.now() + 86_400_000,
    publicKey: keys.getPublicKey("base64"),
    platform: "android",
    name: "Pixel",
  })
  const shared = keys.computeSecret(Buffer.from(registered.publicKey, "base64"))
  return Buffer.from(hkdfSync("sha256", shared, Buffer.from(id, "utf8"), PushCrypto.context, 32))
})

const open = (key: Buffer, box: string) => {
  const bytes = Buffer.from(box, "base64")
  const decipher = createDecipheriv("aes-256-gcm", key, bytes.subarray(0, 12))
  decipher.setAAD(Buffer.from(`${PushCrypto.context}:${id}`, "utf8"))
  decipher.setAuthTag(bytes.subarray(bytes.length - 16))
  return JSON.parse(
    Buffer.concat([decipher.update(bytes.subarray(12, bytes.length - 16)), decipher.final()]).toString(),
  )
}

it.live("a plugin sends and clears its own notification", () =>
  Effect.gen(function* () {
    const context = yield* PluginHost.make(yield* Plugin.Service, "test")
    const session = yield* context.session.create({ title: "Fix the login bug" })
    const key = yield* phone()

    yield* context.experimental.push.send({
      id: "ci-1",
      sessionID: session.id,
      body: "3 tests failed",
      attention: true,
    })
    yield* waitUntil(Effect.sync(() => boxes.length === 1))
    const sent = open(key, boxes[0]!)
    expect(sent).toMatchObject({
      id: "ci-1",
      type: "plugin",
      sessionID: session.id,
      directory: session.location.directory,
      title: "Fix the login bug",
      body: "3 tests failed",
      attention: true,
    })
    expect(sent.data).toEqual({})

    yield* context.experimental.push.clear(["ci-1"])
    yield* waitUntil(Effect.sync(() => boxes.length === 2))
    expect(open(key, boxes[1]!)).toMatchObject({ type: "clear", ids: ["ci-1"] })
  }),
)

it.live("a plugin's notification runs through send hooks", () =>
  Effect.gen(function* () {
    const context = yield* PluginHost.make(yield* Plugin.Service, "test")
    const session = yield* context.session.create({ title: "Fix the login bug" })
    const key = yield* phone()
    const results: unknown[] = []
    yield* context.experimental.push.hook("delivery", (event) => Effect.sync(() => void results.push(event)))
    yield* context.experimental.push.hook("send", (event) =>
      Effect.sync(() => {
        if (event.id === "skip") event.skip = true
        event.title = `${event.type}: ${event.title}`
        event.attention = true
        event.data = { text: "3 tests failed" }
        // Read-only, so ignored.
        Object.assign(event, { id: "forged" })
      }),
    )

    yield* context.experimental.push.send({ id: "skip", sessionID: session.id, body: "Dropped" })
    yield* context.experimental.push.send({ id: "ci-1", sessionID: session.id, title: "CI", body: "Failed" })
    yield* waitUntil(Effect.sync(() => results.length === 2))
    expect(results).toContainEqual(
      expect.objectContaining({ id: "skip", deviceID: id, status: "skipped", reason: "hook" }),
    )
    expect(results).toContainEqual(
      expect.objectContaining({ id: "ci-1", deviceID: id, status: "accepted", httpStatus: 202 }),
    )
    expect(boxes).toHaveLength(1)
    expect(open(key, boxes[0]!)).toMatchObject({
      id: "ci-1",
      title: "plugin: CI",
      body: "Failed",
      attention: true,
      data: { text: "3 tests failed" },
    })
  }),
)

it.live("reports a skip without running send hooks when no phone is registered", () =>
  Effect.gen(function* () {
    const context = yield* PluginHost.make(yield* Plugin.Service, "test")
    const session = yield* context.session.create()
    const seen: string[] = []
    yield* context.experimental.push.hook("send", (event) => Effect.sync(() => void seen.push(event.id)))
    yield* context.experimental.push.hook("delivery", (event) => Effect.sync(() => void seen.push(event.status)))

    yield* context.experimental.push.send({ id: "ci-1", sessionID: session.id, body: "Failed" })
    yield* waitUntil(Effect.sync(() => seen.length > 0))
    expect(seen).toEqual(["skipped"])
  }),
)

it.live("a plugin's notification for an unknown session fails", () =>
  Effect.gen(function* () {
    const context = yield* PluginHost.make(yield* Plugin.Service, "test")
    const send = context.experimental.push.send({ id: "ci-1", sessionID: Session.ID.make("ses_missing"), body: "x" })
    expect(yield* Effect.flip(send)).toMatchObject({ _tag: "Session.NotFoundError" })
  }),
)

it.live("a Promise plugin sends with a plain session id", () =>
  Effect.gen(function* () {
    const context = yield* PluginHost.make(yield* Plugin.Service, "test")
    const key = yield* phone()
    const results: unknown[] = []
    yield* PluginPromise.fromPromise({
      id: "test.push-send",
      async setup(ctx) {
        const session = await ctx.session.create()
        await ctx.experimental.push.hook("delivery", (event) => {
          results.push(event)
        })
        await ctx.experimental.push.send({ id: "ci-1", sessionID: session.id, body: "Failed" })
      },
    }).effect(context)
    yield* waitUntil(Effect.sync(() => results.length === 1))
    expect(results[0]).toMatchObject({ id: "ci-1", type: "plugin", deviceID: id, status: "accepted" })
    expect(open(key, boxes[0]!)).toMatchObject({ id: "ci-1", type: "plugin", body: "Failed" })
  }),
)
