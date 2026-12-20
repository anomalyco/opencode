import { expect, test } from "bun:test"
import type { AgentInfo, ConfigEntry } from "@opencode/client"
import { existsSync } from "node:fs"
import path from "node:path"
import { createAppFixture } from "./fixture/app"
import { tmpdir } from "./fixture/fixture"
import { agent, model } from "./fixture/local"
import { directory, json } from "./fixture/tui-client"

const location = { directory, project: { id: "proj_test", directory, canonical: directory } }
const builtin = { ...agent("orchestrator"), name: "Orchestrator" }

function launch(state: string, input: { orchestrator?: AgentInfo; flag?: boolean; config?: ConfigEntry[] } = {}) {
  const answered = new Set<string>()
  const answer = (name: string, response: Response) => {
    answered.add(name)
    return response
  }
  return createAppFixture({
    state,
    fetch: (url) => {
      if (url.pathname === "/api/agent")
        return answer("agent", json({ location, data: [agent("build"), input.orchestrator ?? builtin] }))
      if (url.pathname === "/api/model")
        return answer(
          "model",
          json({
            location,
            data: [{ ...model("deepseek-v4.1-flash"), providerID: "opencode-go", cost: [{ input: 1, output: 2 }] }],
          }),
        )
      if (url.pathname === "/api/config") return answer("config", json(input.config ?? []))
      if (url.pathname === "/api/experimental/flag")
        return answer("flag", json({ location, data: { orchestrator: input.flag ?? true } }))
    },
  }).then((setup) => Object.assign(setup, { answered }))
}

/**
 * Polls state that a started renderer produces on its own clock. A wall-clock deadline rather than event-loop turns:
 * a loop of immediates can starve the renderer's timers.
 */
async function poll(setup: { captureCharFrame(): string }, check: () => boolean, timeout = 10_000) {
  const deadline = Date.now() + timeout
  while (!check()) {
    if (Date.now() > deadline) throw new Error(`timed out; last frame:\n${setup.captureCharFrame()}`)
    await Bun.sleep(10)
  }
}

const notice = (state: string) => path.join(state, "test", "tui", "orchestrator-intro.json")

/** Waits until the app has the agent, flag, config and models, then switches to Orchestrator, which needs the agent list. */
async function loaded(setup: Awaited<ReturnType<typeof launch>>) {
  await setup.ready
  await poll(setup, () => ["agent", "model", "config", "flag"].every((name) => setup.answered.has(name)))
  // The prompt names the agent and model once the agent list is in the store; keys sent earlier cycle nothing.
  await poll(setup, () => setup.captureCharFrame().includes("Build · deepseek-v4.1-flash"))
  // Build and Orchestrator are the only primary agents here.
  setup.mockInput.pressTab({ shift: true })
  await poll(setup, () => setup.captureCharFrame().includes("Orchestrator ·"))
  // A notice claim started by the same data writes its file within a few milliseconds; give it far longer.
  await Bun.sleep(200)
}

test("announces the default Orchestrator once", async () => {
  await using state = await tmpdir()
  {
    await using setup = await launch(state.path)
    await setup.ready
    await poll(setup, () => setup.captureCharFrame().includes("Orchestrator is available"))
    expect(setup.captureCharFrame()).toContain("/orchestrator to configure")
  }
  {
    await using setup = await launch(state.path)
    await loaded(setup)
    expect(setup.captureCharFrame()).not.toContain("Orchestrator is available")
  }
})

test.each([
  ["the user configured it", { config: [{ type: "document", info: { experimental: { orchestrator: true } } }] }],
  ["the agent comes from agents/orchestrator.md", { orchestrator: { ...builtin, system: "My own prompt" } }],
  ["the flag is off, as on a stable build", { flag: false }],
] satisfies [string, Parameters<typeof launch>[1]][])("stays quiet when %s", async (_, input) => {
  await using state = await tmpdir()
  await using setup = await launch(state.path, input)
  await loaded(setup)
  expect(setup.captureCharFrame()).not.toContain("Orchestrator is available")
  expect(existsSync(notice(state.path))).toBe(false)
})
