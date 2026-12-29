export * as Push from "./push.js"

import { Schema } from "effect"
import { ephemeral, inventory } from "./event.js"
import { NonNegativeInt, optional } from "./schema.js"

export const DeviceID = Schema.String.check(
  Schema.isPattern(/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/),
).pipe(
  Schema.brand("Push.DeviceID"),
  Schema.annotate({ identifier: "Push.DeviceID", description: "A lowercase canonical UUID chosen by the phone" }),
)
export type DeviceID = typeof DeviceID.Type

export const Time = NonNegativeInt.annotate({
  description: "Milliseconds since the Unix epoch",
})

export const Level = Schema.Literals(["all", "attention", "none"]).annotate({ identifier: "Push.Level" })
export type Level = typeof Level.Type

export interface Bell extends Schema.Schema.Type<typeof Bell> {}
export const Bell = Schema.Struct({
  level: Level,
  until: Time.pipe(optional),
}).annotate({ identifier: "Push.Bell" })

export interface Settings extends Schema.Schema.Type<typeof Settings> {}
export const Settings = Schema.Struct({
  paused: Schema.Boolean,
  until: Time.pipe(optional),
}).annotate({ identifier: "Push.Settings" })

export interface DeviceSettings extends Schema.Schema.Type<typeof DeviceSettings> {}
export const DeviceSettings = Schema.Struct({
  default: Level,
}).annotate({ identifier: "Push.DeviceSettings" })

export const Platform = Schema.Literals(["android", "ios"]).annotate({ identifier: "Push.Platform" })
export type Platform = typeof Platform.Type

export interface Register extends Schema.Schema.Type<typeof Register> {}
export const Register = Schema.Struct({
  callbackURL: Schema.String,
  expiresAt: Time,
  publicKey: Schema.String,
  platform: Platform,
  name: Schema.String,
  settings: DeviceSettings.pipe(optional),
}).annotate({ identifier: "Push.Register" })

export interface Registered extends Schema.Schema.Type<typeof Registered> {}
export const Registered = Schema.Struct({
  publicKey: Schema.String,
}).annotate({ identifier: "Push.Registered" })

export interface DevicePatch extends Schema.Schema.Type<typeof DevicePatch> {}
export const DevicePatch = Schema.Struct({
  paused: Schema.Boolean.pipe(optional),
  settings: DeviceSettings.pipe(optional),
}).annotate({ identifier: "Push.DevicePatch" })

export interface Device extends Schema.Schema.Type<typeof Device> {}
export const Device = Schema.Struct({
  id: DeviceID,
  name: Schema.String,
  platform: Platform,
  expiresAt: Time,
  settings: DeviceSettings,
  paused: Schema.Boolean,
  sessions: Schema.Record(Schema.String, Bell),
  time: Schema.Struct({
    created: Time,
    updated: Time,
  }),
}).annotate({ identifier: "Push.Device" })

export interface Info extends Schema.Schema.Type<typeof Info> {}
export const Info = Schema.Struct({
  settings: Settings,
  devices: Schema.Array(Device),
  sessions: Schema.Record(Schema.String, Bell),
}).annotate({ identifier: "Push.Info" })

/** A reply sends `value`, or `label` when there is no value. */
interface Choice {
  readonly label: string
  readonly value?: string
  readonly description?: string
}

/** One field of a form, under the form's own key names. */
export interface Field {
  readonly key: string
  readonly type: string
  readonly title?: string
  readonly description?: string
  /** True when a typed answer is accepted. */
  readonly custom?: true
  readonly options?: ReadonlyArray<Choice>
}

export interface Data {
  readonly requestID?: string
  readonly formID?: string
  /** The session that asked, which replies name; it may be a subagent's. */
  readonly replySessionID?: string
  readonly action?: string
  readonly resources?: ReadonlyArray<string>
  /** How many resources the request has, when some were left out. */
  readonly resourceCount?: number
  readonly save?: ReadonlyArray<string>
  readonly decisions?: ReadonlyArray<string>
  readonly message?: string
  readonly source?: { readonly type: "tool"; readonly messageID: string; readonly id: string }
  readonly kind?: string
  readonly fieldCount?: number
  /** A reply can be built from the message alone. Left out as soon as the message is too big. */
  readonly inlineReply?: true
  /** The form's first field. */
  readonly fields?: ReadonlyArray<Field>
  readonly outcome?: "succeeded" | "failed"
  readonly messageID?: string
  readonly idleMessageID?: string
  readonly text?: string
  readonly error?: {
    readonly type: string
    readonly message?: string
    readonly status?: number
    readonly retryAfterMs?: number
  }
  /** How many background jobs are still running under the session, by kind. */
  readonly background?: Readonly<Record<string, number>>
  /** Something in `data` was cut or left out; the full version can be read by id. */
  readonly truncated?: true
}

const Updated = ephemeral({ type: "experimental.push.updated", schema: {} })
export const Event = { Updated, Definitions: inventory(Updated) }
