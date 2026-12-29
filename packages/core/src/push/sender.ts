export * as PushSender from "./sender.js"

import { Context, Effect, Layer, Option, Schema, Scope } from "effect"
import { FetchHttpClient, HttpClient, HttpClientRequest } from "effect/http"
import type { Push } from "@opencode/schema/push"
import type { PushDelivery, PushOutcome } from "@opencode/plugin/effect/push"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { httpClient } from "@opencode/util/effect/app-node-platform"
import { KV } from "../kv.js"
import { PushCrypto } from "./crypto.js"
import { PushList } from "./list.js"

export interface Notification {
  /** What a later `clear` names: the permission request, the form, the session for a finished turn, or a plugin's id. */
  readonly id: string
  readonly type: "turn" | "form" | "permission" | "plugin"
  /** The session to open: the top-level one, or the one a plugin named. And the folder it works in. */
  readonly sessionID: string
  readonly directory: string
  /** When the event happened, in ms since the epoch. */
  readonly time: number
  readonly title: string
  readonly body: string
  readonly data: Push.Data
  /** True when the notification needs the person. Phones at the `attention` level get only these. */
  readonly attention: boolean
  readonly onDelivery?: (event: PushDelivery) => Effect.Effect<unknown>
}

export interface Interface {
  /** Sends to every phone that wants it, in the background. */
  readonly send: (notification: Notification) => Effect.Effect<void>
  readonly skip: (notification: Notification, reason: "hook" | "cleared" | "no-devices") => Effect.Effect<void>
  /** Removes the notifications sent under these ids from the phones that got them, in the background. */
  readonly clear: (ids: ReadonlyArray<string>, time: number) => Effect.Effect<void>
  /** Removes every notification sent for this session, for when the session is deleted. */
  readonly clearSession: (sessionID: string, time: number) => Effect.Effect<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/PushSender") {}

const maxMessageBytes = 2600
const maxBodyChars = 200
const attempts = 3
// Which phones were sent a notification, so a clear goes only to them.
const Sent = Schema.Struct({ sessionID: Schema.String, devices: Schema.Array(Schema.String) })
const decodeSent = Schema.decodeUnknownOption(Sent)
const sentKey = (id: string) => `push:sent:${id}`
const sentPrefix = "push:sent:"

/**
 * Drops characters from the end of `text` until its JSON is at least `bytes` shorter, then adds "…". Undefined when
 * nothing is left.
 */
const shorten = (text: string, bytes: number) => {
  const chars = Array.from(text)
  let dropped = 0
  while (chars.length > 0 && dropped < bytes + 3) {
    dropped += Buffer.byteLength(JSON.stringify(chars.pop()), "utf8") - 2
  }
  if (chars.length === 0) return undefined
  return chars.join("") + "…"
}

type Over = (data: Push.Data) => number
/** One cut, applied while the message is still too big. */
type Step = (data: Push.Data, over: Over) => Push.Data

/** Keeps resources in order while they fit. The first that doesn't is shortened if that fits, and the rest are dropped. */
const cutResources: Step = (data, over) => {
  const all = data.resources
  if (!all) return data
  const cut = (kept: ReadonlyArray<string>): Push.Data => ({
    ...data,
    resources: kept,
    ...(kept.length < all.length && { resourceCount: all.length }),
    truncated: true,
  })
  const kept: string[] = []
  for (const item of all) {
    const bytes = over(cut([...kept, item]))
    if (bytes > 0) {
      const short = shorten(item, bytes)
      return cut(short === undefined ? kept : [...kept, short])
    }
    kept.push(item)
  }
  return cut(kept)
}

/** A cut to the form's field. `change` returns undefined when it has nothing to cut. */
const cutField =
  (change: (field: Push.Field, over: (field: Push.Field) => number) => Push.Field | undefined): Step =>
  (data, over) => {
    const [field] = data.fields ?? []
    const cut = (field: Push.Field): Push.Data => ({ ...data, fields: [field], truncated: true })
    const next = field && change(field, (field) => over(cut(field)))
    return next ? cut(next) : data
  }

// In the order of specs/v2/push.md: bulk goes before small facts.
const steps: ReadonlyArray<Step> = [
  (data) => (data.inlineReply ? { ...data, inlineReply: undefined, truncated: true } : data),
  (data) => (data.text === undefined ? data : { ...data, text: undefined, truncated: true }),
  (data, over) => {
    if (data.error?.message === undefined) return data
    const marked: Push.Data = { ...data, truncated: true }
    return { ...marked, error: { ...data.error, message: shorten(data.error.message, over(marked)) } }
  },
  cutResources,
  cutField((field) =>
    field.options?.some((option) => option.description !== undefined)
      ? { ...field, options: field.options.map((option) => ({ label: option.label, value: option.value })) }
      : undefined,
  ),
  cutField((field, over) =>
    field.description === undefined ? undefined : { ...field, description: shorten(field.description, over(field)) },
  ),
]

/**
 * The JSON the phone decrypts, cut so the box stays within the relay's limit. Anything cut or left out of `data` sets
 * `truncated: true`. Ids, the title and the body are never cut. The format is described in specs/v2/push.md.
 */
export const message = (notification: Notification) => {
  const chars = Array.from(notification.body)
  const body = chars.length > maxBodyChars ? chars.slice(0, maxBodyChars - 1).join("") + "…" : notification.body
  const make = (data: Push.Data, directory?: string) =>
    JSON.stringify({
      v: 1,
      type: notification.type,
      id: notification.id,
      time: notification.time,
      sessionID: notification.sessionID,
      directory,
      ...(notification.attention && { attention: true }),
      title: notification.title,
      body,
      data,
    })
  const initial = make(notification.data, notification.directory)
  if (Buffer.byteLength(initial, "utf8") <= maxMessageBytes) return initial
  const over: Over = (data) => Buffer.byteLength(make(data, notification.directory), "utf8") - maxMessageBytes
  let data = notification.data
  for (const step of steps) {
    const next = step(data, over)
    if (next === data) continue
    data = next
    const serialized = make(data, notification.directory)
    if (Buffer.byteLength(serialized, "utf8") <= maxMessageBytes) return serialized
  }
  return make({
    requestID: data.requestID,
    formID: data.formID,
    replySessionID: data.replySessionID,
    kind: data.kind,
    fieldCount: data.fieldCount,
    decisions: data.decisions,
    outcome: data.outcome,
    messageID: data.messageID,
    idleMessageID: data.idleMessageID,
    background: data.background,
    truncated: true,
  })
}

const level = (device: PushList.Stored, sessions: Record<string, Push.Bell>, sessionID: string) =>
  device.sessions[sessionID]?.level ?? sessions[sessionID]?.level ?? device.settings.default

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const list = yield* PushList.Service
    const kv = yield* KV.Service
    const http = yield* HttpClient.HttpClient
    const scope = yield* Scope.Scope

    // The relay delivers a silent box without an alert: it only wakes the app.
    const post = (url: string, box: string, silent: boolean) =>
      http
        .execute(HttpClientRequest.post(url).pipe(HttpClientRequest.bodyJsonUnsafe(silent ? { box, silent } : { box })))
        .pipe(
          Effect.flatMap((response) => response.text.pipe(Effect.ignore, Effect.as(response.status))),
          Effect.timeout("10 seconds"),
          Effect.provideService(FetchHttpClient.RequestInit, { redirect: "manual" }),
          Effect.provideService(HttpClient.TracerDisabledWhen, () => true),
          Effect.orElseSucceed(() => undefined),
        )

    const push = Effect.fn("PushSender.push")(function* (device: PushList.Stored, text: string, silent: boolean) {
      const box = PushCrypto.seal(device.secret, device.id, text)
      let status: number | undefined
      for (let attempt = 1; attempt <= attempts; attempt++) {
        status = yield* post(device.callbackURL, box, silent)
        if (status !== undefined && status < 500) {
          if (status >= 200 && status < 300)
            return { status: "accepted", attempts: attempt, httpStatus: status } as const
          if (status === 404 || status === 410) yield* list.removeGone(device.id, device.callbackURL)
          else yield* Effect.logWarning("relay rejected a push notification", { deviceID: device.id, status })
          return { status: "rejected", attempts: attempt, httpStatus: status } as const
        }
        if (attempt < attempts) yield* Effect.sleep("1 second")
      }
      yield* Effect.logWarning("gave up sending a push notification", { deviceID: device.id, attempts })
      return { status: "failed", attempts, httpStatus: status } as const
    })

    const getSent = Effect.fn("PushSender.getSent")(function* (id: string) {
      return Option.getOrUndefined(decodeSent(yield* kv.get(sentKey(id))))
    })

    const report = (notification: Notification, outcome: PushOutcome) => {
      const { id, type, sessionID, directory, time } = notification
      return notification.onDelivery?.({ id, type, sessionID, directory, time, ...outcome }) ?? Effect.void
    }

    const skip: Interface["skip"] = (notification, reason) =>
      Effect.gen(function* () {
        if (reason === "no-devices") return yield* report(notification, { status: "skipped", reason })
        const targets = yield* list.targets()
        if (!targets.devices.length) return yield* report(notification, { status: "skipped", reason: "no-devices" })
        yield* Effect.forEach(
          targets.devices,
          (device) => report(notification, { status: "skipped", reason, deviceID: device.id }),
          { concurrency: "unbounded", discard: true },
        )
      }).pipe(Effect.forkIn(scope), Effect.asVoid)

    const deliver = Effect.fn("PushSender.deliver")(function* (notification: Notification) {
      const targets = yield* list.targets()
      if (!targets.devices.length) return yield* report(notification, { status: "skipped", reason: "no-devices" })
      const devices: PushList.Stored[] = []
      for (const device of targets.devices) {
        const wanted = level(device, targets.sessions, notification.sessionID)
        const paused = targets.settings.paused || device.paused
        if (paused || wanted === "none" || (wanted === "attention" && !notification.attention)) {
          yield* report(notification, {
            status: "skipped",
            reason: paused ? "paused" : "bell",
            deviceID: device.id,
          }).pipe(Effect.forkIn(scope))
          continue
        }
        devices.push(device)
      }
      if (devices.length === 0) return
      const previous = yield* getSent(notification.id)
      // Recorded before pushing, so a clear that comes while the pushes are in flight still reaches these phones.
      yield* kv.set(sentKey(notification.id), {
        sessionID: notification.sessionID,
        devices: Array.from(new Set([...(previous?.devices ?? []), ...devices.map((device) => device.id)])),
      })
      const text = message(notification)
      yield* Effect.forEach(
        devices,
        (device) =>
          push(device, text, false).pipe(
            Effect.flatMap((result) => report(notification, { deviceID: device.id, ...result })),
            Effect.ignoreCause({ log: "Warn", message: "Failed to send a push notification" }),
          ),
        { concurrency: "unbounded", discard: true },
      )
    })

    const clear = Effect.fn("PushSender.clear")(function* (ids: ReadonlyArray<string>, time: number) {
      const cleared: (typeof Sent.Type & { id: string })[] = []
      for (const id of ids) {
        const sent = yield* getSent(id)
        yield* kv.remove(sentKey(id))
        if (sent) cleared.push({ id, ...sent })
      }
      if (cleared.length === 0) return
      const targets = yield* list.targets()
      yield* Effect.forEach(
        cleared.flatMap((item) =>
          targets.devices
            .filter((device) => item.devices.includes(device.id))
            .map((device) => push(device, JSON.stringify({ v: 1, type: "clear", ids: [item.id], time }), true)),
        ),
        Effect.ignoreCause({ log: "Warn", message: "Failed to clear a push notification" }),
        { concurrency: "unbounded", discard: true },
      )
    })

    const clearSession = Effect.fn("PushSender.clearSession")(function* (sessionID: string, time: number) {
      const ids = (yield* KV.scanAll(kv, sentPrefix, 1000)).flatMap((entry) => {
        const sent = decodeSent(entry.value)
        return Option.isSome(sent) && sent.value.sessionID === sessionID ? [entry.key.slice(sentPrefix.length)] : []
      })
      if (ids.length === 0) return
      yield* clear(ids, time)
    })

    return Service.of({
      send: (notification) => deliver(notification).pipe(Effect.forkIn(scope), Effect.asVoid),
      skip,
      clear: (ids, time) =>
        ids.length === 0 ? Effect.void : clear(ids, time).pipe(Effect.forkIn(scope), Effect.asVoid),
      clearSession: (sessionID, time) => clearSession(sessionID, time).pipe(Effect.forkIn(scope), Effect.asVoid),
    })
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [PushList.node, KV.node, httpClient] })
