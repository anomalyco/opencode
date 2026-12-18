import { Effect, Schema } from "effect"
import { SimulationControlServer } from "../control-server"
import { SimulationProtocol, Terminal } from "../protocol"
import { SimulationActions, type Harness } from "./actions"
import { SimulationRenderer } from "./renderer"

/** The TUI serves the core frontend protocol and the terminal surface. */
const Request = Schema.Union([SimulationProtocol.Frontend.Request, Terminal.Request])
const decodeRequest = Schema.decodeUnknownEffect(Schema.fromJsonString(Request))
const capabilities = [...SimulationProtocol.Frontend.Capabilities, ...Terminal.Capabilities]

function handle(harness: Harness, request: typeof Request.Type, version: string) {
  switch (request.method) {
    case "simulation.handshake":
      return SimulationProtocol.Handshake.dispatch(
        {
          role: "ui",
          server: { name: "opencode", version },
          capabilities,
          surface: Terminal.Surface,
        },
        request.params,
      )
    case "ui.capture":
      return SimulationActions.capture(harness)
    case "ui.state":
      return Effect.sync(() => SimulationActions.state(harness))
    case "ui.snapshot":
      return Effect.sync(() => SimulationActions.snapshot(harness))
    case "ui.matches":
      return Effect.sync(() => SimulationActions.matches(harness, request.params.text))
    case "ui.recording.finish":
      return SimulationRenderer.finish(harness.renderer)
    case "ui.type":
      return SimulationActions.execute(harness, { type: "ui.type", text: request.params.text })
    case "ui.enter":
      return SimulationActions.execute(harness, { type: "ui.enter" })
    case "ui.press":
      return SimulationActions.execute(harness, {
        type: "ui.press",
        key: request.params.key,
        modifiers: request.params.modifiers,
      })
    case "ui.arrow":
      return SimulationActions.execute(harness, { type: "ui.arrow", direction: request.params.direction })
    case "ui.focus":
      return SimulationActions.execute(harness, { type: "ui.focus", target: request.params.target })
    case "ui.click":
      return SimulationActions.execute(harness, {
        type: "ui.click",
        target: request.params.target,
        x: request.params.x,
        y: request.params.y,
        semantic: request.params.semantic,
      })
    case "ui.mouse":
      return SimulationActions.execute(harness, { type: "ui.mouse", params: request.params })
    case "ui.resize":
      return SimulationActions.execute(harness, {
        type: "ui.resize",
        cols: request.params.cols,
        rows: request.params.rows,
      })
  }
}

export const start = Effect.fn("SimulationServer.start")(function* (
  harness: Harness,
  endpoint: string,
  version = "unknown",
) {
  return yield* SimulationControlServer.start({
    endpoint,
    label: "opencode drive ui websocket",
    data: () => ({ drive: true as const }),
    decode: decodeRequest,
    handle: (_socket, request) => handle(harness, request, version),
  })
})

export * as SimulationServer from "./server"
