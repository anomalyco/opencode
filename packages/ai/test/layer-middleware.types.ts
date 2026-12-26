import { Context, Layer } from "effect"
import { AI, WebSocket } from "../src/effect.js"

class Extra extends Context.Service<Extra, { readonly value: string }>()("test/Extra") {}
class Dep extends Context.Service<Dep, { readonly id: string }>()("test/Dep") {}

const defaultLayer: Layer.Layer<AI.Services> = AI.layerMiddleware((req, next) => next(req))

const withWebSocket = AI.layerMiddleware((req, next) => next(req), Layer.mergeAll(AI.layerFetch, WebSocket.layer()))
const checkWebSocket: Layer.Layer<AI.Services | WebSocket.Service> = withWebSocket

const withExtra = AI.layerMiddleware(
  (req, next) => next(req),
  Layer.mergeAll(AI.layerFetch, Layer.succeed(Extra, { value: "ok" })),
)
const checkExtra: Layer.Layer<AI.Services | Extra> = withExtra

declare const customBase: Layer.Layer<AI.Services | Extra, Error, Dep>
const withErrorAndReq: Layer.Layer<AI.Services | Extra, Error, Dep> = AI.layerMiddleware(
  (req, next) => next(req),
  customBase,
)

// @ts-expect-error base layer must provide AI.Services
AI.layerMiddleware((req, next) => next(req), Layer.succeed(Extra, { value: "ok" }))

export { defaultLayer, checkWebSocket, checkExtra, withErrorAndReq }
