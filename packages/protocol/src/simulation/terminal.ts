import { Schema } from "effect"
import { RpcGroup } from "effect/rpc"
import { type Handshake, JsonRpc, request } from "../simulation.js"

/**
 * The terminal surface: a frontend that draws cells (the OpenCode TUI). Coordinates and sizes in the core
 * protocol are cells. A `ui` endpoint whose handshake declares no surface is a terminal.
 */
export const Surface = "terminal" satisfies Handshake.Surface

export const Capabilities = [
  "ui.capture",
  /** The frontend records its terminal output; `ui.recording.finish` returns the timeline. */
  "ui.recording.finish",
  /** The recording timeline includes pointer events, in cells. */
  "ui.recording.pointer",
] as const satisfies ReadonlyArray<Handshake.Capability>
export type Capability = (typeof Capabilities)[number]

export const Color = Schema.Tuple([Schema.Number, Schema.Number, Schema.Number, Schema.Number])
export type Color = Schema.Schema.Type<typeof Color>

export const CapturedImage = Schema.Struct({
  x: Schema.Number,
  y: Schema.Number,
  width: Schema.Number,
  height: Schema.Number,
  pixelWidth: Schema.Number,
  pixelHeight: Schema.Number,
  rgba: Schema.String.check(Schema.isBase64()),
})
export interface CapturedImage extends Schema.Schema.Type<typeof CapturedImage> {}

/** `ui.capture`: the frontend's cells, with any images drawn over them. */
export const CapturedFrame = Schema.Struct({
  cols: Schema.Number,
  rows: Schema.Number,
  cursor: Schema.Tuple([Schema.Number, Schema.Number]),
  lines: Schema.Array(
    Schema.Struct({
      spans: Schema.Array(
        Schema.Struct({
          text: Schema.String,
          fg: Color,
          bg: Color,
          attributes: Schema.Number,
          width: Schema.Number,
        }),
      ),
    }),
  ),
  images: Schema.optionalKey(Schema.Array(CapturedImage)),
})
export interface CapturedFrame extends Schema.Schema.Type<typeof CapturedFrame> {}

/** `ui.recording.finish`: the path of the finished terminal output timeline. */
export const RecordingFinish = Schema.String
export type RecordingFinish = Schema.Schema.Type<typeof RecordingFinish>

export const Request = Schema.Struct({
  ...JsonRpc.RequestFields,
  method: Schema.Literals(["ui.capture", "ui.recording.finish"]),
})
export type Request = Schema.Schema.Type<typeof Request>

export const Rpcs = RpcGroup.make(
  request("ui.capture", { success: CapturedFrame }),
  request("ui.recording.finish", { success: RecordingFinish }),
)

export * as Terminal from "./terminal.js"
