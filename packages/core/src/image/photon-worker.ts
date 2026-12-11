import { parentPort } from "node:worker_threads"
import type { Limits } from "../image.js"
import { PhotonNormalize } from "./photon-normalize.js"

export type Request =
  | { readonly _tag?: "Normalize"; readonly content: PhotonNormalize.Content; readonly limits: Readonly<Limits> }
  | {
      readonly _tag: "Thumb"
      readonly bytes: Uint8Array
      readonly options: Readonly<PhotonNormalize.ThumbOptions>
    }
export type Reply =
  | { readonly _tag: "Ready" }
  | { readonly _tag: "Done"; readonly result: PhotonNormalize.Result }
  | { readonly _tag: "ThumbDone"; readonly result: PhotonNormalize.ThumbResult }

const port = parentPort
if (port) {
  // A photon load failure throws out of the worker before Ready, so the server
  // falls back to resizing in-process. A throw while resizing (a wasm panic
  // leaves the instance unusable) is left uncaught so it kills the worker
  // instead of serving later requests from a poisoned heap.
  void PhotonNormalize.load()
    .then((photon) => {
      port.on("message", (request: Request) => {
        if (request._tag === "Thumb") {
          port.postMessage({
            _tag: "ThumbDone",
            result: PhotonNormalize.thumb(photon, request.bytes, request.options),
          } satisfies Reply)
          return
        }
        port.postMessage({
          _tag: "Done",
          result: PhotonNormalize.normalize(photon, request.content, request.limits),
        } satisfies Reply)
      })
      port.postMessage({ _tag: "Ready" } satisfies Reply)
    })
    // Exit even where an unhandled rejection is only a warning, so the server falls back to the main thread.
    .catch(() => process.exit(1))
}
