import { expect, test } from "bun:test"
import { InputRenderable } from "@opentui/core"
import { ManualClock } from "@opentui/core/testing"
import { DialogLocalModel, DialogLocalModelPull } from "../../src/component/dialog-local-model"
import { model, renderLocal } from "../fixture/local"
import { directory, json } from "../fixture/tui-client"

const location = { directory }
const runtime = {
  providerID: "llmman",
  name: "llmman",
  available: true,
  search: true,
  cancel: "continues" as const,
}

test("searches, shows what fits, pulls a variant and selects the model", async () => {
  const state = { pulled: false }
  const pull = stream()
  const clock = new ManualClock()
  await using setup = await renderLocal({
    clock,
    config: { experimental: { local_models: true } },
    fetch: (url) => {
      if (url.pathname === "/api/experimental/local-model/runtime") return json({ location, data: [runtime] })
      if (url.pathname === "/api/experimental/local-model/search")
        return json({
          location,
          data: url.searchParams.get("query")
            ? [{ name: "docker.io/ai/smollm2", size: 270_000_000, fit: 2 }]
            : [{ name: "docker.io/ai/huge", size: 90_000_000_000, fit: 280 }],
        })
      if (url.pathname === "/api/experimental/local-model/variant")
        return json({
          location,
          data: [
            { name: "docker.io/ai/smollm2:q4", tag: "q4", size: 105_000_000, default: true, unsupported: false },
            { name: "docker.io/ai/smollm2:mlx", tag: "mlx", default: false, unsupported: true },
          ],
        })
      if (url.pathname === "/api/experimental/local-model/pull") return pull.response
      if (url.pathname === "/api/provider")
        return json({
          location,
          data: [{ id: "llmman", name: "llmman", activation: "enabled", package: "openai-compatible" }],
        })
      if (url.pathname === "/api/model")
        return json({
          location,
          data: state.pulled ? [{ ...model("docker.io/ai/smollm2:q4"), providerID: "llmman" }] : [],
        })
    },
  })
  setup.dialog.replace(() => <DialogLocalModel />)
  await renderUntil(setup, () => setup.captureCharFrame().includes("90.0 GB · 280% will not fit"))
  await renderUntil(setup, () => setup.renderer.currentFocusedRenderable instanceof InputRenderable)

  await setup.mockInput.typeText("smollm2")
  await setup.renderOnce()
  // The half-typed search offers no pull by name.
  expect(setup.captureCharFrame()).not.toContain("Pull smollm2")
  clock.advance(400)
  await renderUntil(setup, () => setup.captureCharFrame().includes("270 MB · 2%"))
  expect(setup.captureCharFrame()).toContain("Pull smollm2")
  setup.mockInput.pressEnter()

  await renderUntil(setup, () => setup.captureCharFrame().includes("105 MB"))
  expect(setup.captureCharFrame()).not.toContain("mlx")
  await renderUntil(setup, () => setup.renderer.currentFocusedRenderable instanceof InputRenderable)
  setup.mockInput.pressEnter()

  await renderUntil(setup, () => setup.captureCharFrame().includes("keeps downloading in the background"))
  pull.send({ type: "progress", status: "pulling", completed: 40_000_000, total: 100_000_000 })
  await renderUntil(setup, () => setup.captureCharFrame().includes("40% · 40 MB of 100 MB"))
  state.pulled = true
  pull.send({ type: "success", modelID: "docker.io/ai/smollm2:q4" })
  await renderUntil(setup, () => setup.dialog.stack.length === 0)
  expect(setup.local.model.current()).toEqual({ providerID: "llmman", modelID: "docker.io/ai/smollm2:q4" })
})

test("closing a pull stops the request", async () => {
  const pull = stream()
  const requests: Request[] = []
  await using setup = await renderLocal({
    fetch: (url, request) => {
      if (url.pathname !== "/api/experimental/local-model/pull") return
      requests.push(request)
      return pull.response
    },
  })
  setup.dialog.replace(() => <DialogLocalModelPull runtime={runtime} model="smollm2" />)
  await renderUntil(setup, () => requests.length === 1)
  setup.mockInput.pressEscape()
  await renderUntil(setup, () => requests[0].signal.aborted)
  expect(setup.dialog.stack).toHaveLength(0)
})

function stream() {
  const encoder = new TextEncoder()
  let controller!: ReadableStreamDefaultController<Uint8Array>
  const response = new Response(
    new ReadableStream<Uint8Array>({
      start(value) {
        controller = value
      },
    }),
    { headers: { "content-type": "text/event-stream" } },
  )
  return {
    response,
    send: (event: unknown) => controller.enqueue(encoder.encode(`data: ${JSON.stringify(event)}\n\n`)),
  }
}

// The renderer isn't started, so each check draws a frame while real timers and requests run.
async function renderUntil(setup: Awaited<ReturnType<typeof renderLocal>>, matches: () => boolean) {
  const deadline = Date.now() + 5_000
  while (true) {
    await setup.renderOnce()
    if (matches()) return
    if (Date.now() > deadline) throw new Error(`Timed out waiting for the frame:\n${setup.captureCharFrame()}`)
    await Bun.sleep(10)
  }
}
