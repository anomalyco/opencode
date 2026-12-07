import { Schema } from "effect"
import { RpcGroup } from "effect/rpc"
import { type Handshake, JsonRpc, request } from "../simulation.js"

/**
 * The image surface: a frontend that draws pixels (OpenCode in Rune). Coordinates and sizes in the core
 * protocol are logical points.
 */
export const Surface = "image" satisfies Handshake.Surface

export const Capabilities = ["ui.captureImage"] as const satisfies ReadonlyArray<Handshake.Capability>
export type Capability = (typeof Capabilities)[number]

/** `ui.captureImage`: the frontend's frame as it drew it, `width` by `height` device pixels. */
export const CapturedFrame = Schema.Struct({
  format: Schema.Literal("png"),
  width: Schema.Int.check(Schema.isGreaterThan(0)),
  height: Schema.Int.check(Schema.isGreaterThan(0)),
  /** Device pixels per logical point. */
  scale: Schema.Number.check(Schema.isGreaterThan(0)),
  data: Schema.String.check(Schema.isBase64()),
})
export interface CapturedFrame extends Schema.Schema.Type<typeof CapturedFrame> {}

export const Request = Schema.Struct({ ...JsonRpc.RequestFields, method: Schema.Literal("ui.captureImage") })
export type Request = Schema.Schema.Type<typeof Request>

export const Rpcs = RpcGroup.make(request("ui.captureImage", { success: CapturedFrame }))

export * as Image from "./image.js"
