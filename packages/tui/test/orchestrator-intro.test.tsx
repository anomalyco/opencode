import { expect, test } from "bun:test"
import { createAppFixture } from "./fixture/app"
import { tmpdir } from "./fixture/fixture"
import { agent, model } from "./fixture/local"
import { directory, json } from "./fixture/tui-client"
import { until } from "./fixture/turn"

const location = { directory, project: { id: "proj_test", directory, canonical: directory } }

function launch(state: string, config: unknown[] = []) {
  const requests = { agent: 0, config: 0 }
  return createAppFixture({
    state,
    fetch: (url) => {
      if (url.pathname === "/api/agent") {
        requests.agent++
        return json({
          location,
          data: [agent("build"), { ...agent("orchestrator"), name: "Orchestrator" }],
        })
      }
      if (url.pathname === "/api/model")
        return json({
          location,
          data: [{ ...model("deepseek-v4.1-flash"), providerID: "opencode-go", cost: [{ input: 1, output: 2 }] }],
        })
      if (url.pathname === "/api/config") {
        requests.config++
        return json(config)
      }
    },
  }).then((setup) => Object.assign(setup, { requests }))
}

test("announces the default Orchestrator once", async () => {
  await using state = await tmpdir()
  {
    await using setup = await launch(state.path)
    await setup.ready
    await setup.waitForFrame((frame) => frame.includes("Orchestrator is available"))
    expect(setup.captureCharFrame()).toContain("/orchestrator to configure")
  }
  {
    await using setup = await launch(state.path)
    await setup.ready
    await until(() => setup.requests.agent > 0 && setup.requests.config > 0)
    await setup.waitForVisualIdle({ quietFrames: 3 })
    expect(setup.captureCharFrame()).not.toContain("Orchestrator is available")
  }
})

test("stays quiet when the user configured the Orchestrator", async () => {
  await using state = await tmpdir()
  await using setup = await launch(state.path, [
    { type: "document", info: { agents: { orchestrator: { experimental: { subagent_model: "inherit" } } } } },
  ])
  await setup.ready
  await until(() => setup.requests.agent > 0 && setup.requests.config > 0)
  await setup.waitForVisualIdle({ quietFrames: 3 })
  expect(setup.captureCharFrame()).not.toContain("Orchestrator is available")
})
